use crate::indexer::{AssetMeta, AssetText, extract_asset_index};
use crate::ocr::{
    OcrEngine, PDF_NATIVE_TEXT_MIN_CHARS, STAGE_METADATA, STAGE_OCR, extract_text_from_asset,
    is_ocr_eligible_format,
};
use crate::palette::{PaletteColor, format_hex, parse_hex_color};
use crate::phash::hamming_distance;
use crate::search::{
    ColorFilter, DuplicateGroup, DuplicateKind, OrientationFilter, ParsedQuery, SmartFolder,
    SmartFolderRules, TagInfo, parse_search_query,
};
use crate::semantic::{STAGE_SEMANTIC_AUDIO, STAGE_SEMANTIC_TEXT, STAGE_SEMANTIC_VISUAL};
use crate::{
    Appearance, Asset, AssetState, AssetView, Catalog, Error, Format, read_asset, read_id,
};
use chrono::Utc;
use sqlx::sqlite::SqliteConnection;
use sqlx::{Connection, Row};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::UNIX_EPOCH;
use uuid::Uuid;

const METADATA_STAGE_ENGINE: &str = "phase1-v1";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub checked: usize,
    pub stale_metadata: usize,
    pub stale_ocr: usize,
    pub stale_semantic: usize,
}

pub(crate) fn file_fingerprint(path: &Path) -> Option<(i64, i64)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    Some((size, mtime_ms))
}

pub(crate) async fn write_stage_state(
    tx: &mut SqliteConnection,
    asset_id: Uuid,
    stage: &str,
    fingerprint: Option<(i64, i64)>,
    engine: &str,
    updated_at_unix_ms: i64,
) -> Result<(), Error> {
    let (file_size, file_mtime_ms) = fingerprint.unwrap_or((0, 0));
    sqlx::query(
        "INSERT INTO asset_stage_state
         (asset_id, stage, file_size, file_mtime_ms, engine, updated_at_unix_ms)
         VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT(asset_id, stage) DO UPDATE SET
           file_size = excluded.file_size,
           file_mtime_ms = excluded.file_mtime_ms,
           engine = excluded.engine,
           updated_at_unix_ms = excluded.updated_at_unix_ms",
    )
    .bind(asset_id.as_bytes().as_slice())
    .bind(stage)
    .bind(file_size)
    .bind(file_mtime_ms)
    .bind(engine)
    .bind(updated_at_unix_ms)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

impl Catalog {
    /// Extract and store Phase 1 metadata, OkLab palette, perceptual hash, and native text
    /// for one asset (works identically for Linked and Managed libraries).
    pub async fn index_asset(&mut self, id: Uuid) -> Result<AssetMeta, Error> {
        let row = sqlx::query("SELECT * FROM asset WHERE id = ?")
            .bind(id.as_bytes().as_slice())
            .fetch_optional(&mut self.db)
            .await?
            .ok_or(Error::InvalidRecord("asset ID"))?;
        let asset = read_asset(&row, self.managed_root.as_deref())?;
        let fingerprint = file_fingerprint(&asset.path);
        let mut extracted = extract_asset_index(&asset.path, asset.format);
        let now_ms = Utc::now().timestamp_millis();
        extracted.meta.indexed_at_unix_ms = now_ms;

        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        write_extracted_index(
            &mut tx,
            id,
            &extracted.meta,
            &extracted.colors,
            &extracted.native_text,
        )
        .await?;
        write_stage_state(
            &mut tx,
            id,
            STAGE_METADATA,
            fingerprint,
            METADATA_STAGE_ENGINE,
            now_ms,
        )
        .await?;
        sync_fts_asset(&mut tx, id).await?;
        tx.commit().await?;
        Ok(extracted.meta)
    }

    /// Index up to `limit` non-trashed assets that have not been indexed yet.
    /// Returns the number of assets indexed in this batch.
    pub async fn index_unindexed(&mut self, limit: usize) -> Result<usize, Error> {
        if limit == 0 {
            return Ok(0);
        }
        let rows = sqlx::query(
            "SELECT a.* FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_meta m ON m.asset_id = a.id
             WHERE COALESCE(s.trashed, 0) = 0 AND m.asset_id IS NULL
             ORDER BY a.imported_at_unix_ms DESC
             LIMIT ?",
        )
        .bind(limit as i64)
        .fetch_all(&mut self.db)
        .await?;

        let mut assets = Vec::with_capacity(rows.len());
        for row in &rows {
            assets.push(read_asset(row, self.managed_root.as_deref())?);
        }

        let mut indexed = 0usize;
        for asset in assets {
            let fingerprint = file_fingerprint(&asset.path);
            let mut extracted = extract_asset_index(&asset.path, asset.format);
            let now_ms = Utc::now().timestamp_millis();
            extracted.meta.indexed_at_unix_ms = now_ms;
            let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
            write_extracted_index(
                &mut tx,
                asset.id,
                &extracted.meta,
                &extracted.colors,
                &extracted.native_text,
            )
            .await?;
            write_stage_state(
                &mut tx,
                asset.id,
                STAGE_METADATA,
                fingerprint,
                METADATA_STAGE_ENGINE,
                now_ms,
            )
            .await?;
            sync_fts_asset(&mut tx, asset.id).await?;
            tx.commit().await?;
            indexed += 1;
        }
        Ok(indexed)
    }

    pub async fn unindexed_count(&mut self) -> Result<u64, Error> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_meta m ON m.asset_id = a.id
             WHERE COALESCE(s.trashed, 0) = 0 AND m.asset_id IS NULL",
        )
        .fetch_one(&mut self.db)
        .await?;
        Ok(count.max(0) as u64)
    }

    /// Clear extracted Phase 1 metadata and palettes so all assets can be re-indexed
    /// (preserves user notes, tags, comments, and any OCR text).
    pub async fn reset_index(&mut self) -> Result<(), Error> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM asset_color")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM asset_meta")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM asset_stage_state WHERE stage = ?")
            .bind(STAGE_METADATA)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE asset_text SET native_text = ''")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Lightweight `stat()`-only reconciliation pass across all non-trashed assets
    /// (identical on Linked and Managed libraries). Detects modified files via
    /// `(file_size, file_mtime_ms)` and invalidates stale extraction stages so
    /// metadata/palette/pHash, OCR, and future AI stages automatically re-run.
    pub async fn reconcile_library(&mut self) -> Result<ReconcileReport, Error> {
        let rows = sqlx::query(
            "SELECT a.*,
                    (m.asset_id IS NOT NULL) AS has_meta,
                    sm.file_size AS meta_size,
                    sm.file_mtime_ms AS meta_mtime,
                    so.file_size AS ocr_size,
                    so.file_mtime_ms AS ocr_mtime,
                    (so.asset_id IS NOT NULL) AS has_ocr_stage,
                    ssv.file_size AS sv_size,
                    ssv.file_mtime_ms AS sv_mtime,
                    (ssv.asset_id IS NOT NULL) AS has_sv_stage,
                    sst.file_size AS st_size,
                    sst.file_mtime_ms AS st_mtime,
                    (sst.asset_id IS NOT NULL) AS has_st_stage,
                    ssa.file_size AS sa_size,
                    ssa.file_mtime_ms AS sa_mtime,
                    (ssa.asset_id IS NOT NULL) AS has_sa_stage
             FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_meta m ON m.asset_id = a.id
             LEFT JOIN asset_stage_state sm ON sm.asset_id = a.id AND sm.stage = ?
             LEFT JOIN asset_stage_state so ON so.asset_id = a.id AND so.stage = ?
             LEFT JOIN asset_stage_state ssv ON ssv.asset_id = a.id AND ssv.stage = ?
             LEFT JOIN asset_stage_state sst ON sst.asset_id = a.id AND sst.stage = ?
             LEFT JOIN asset_stage_state ssa ON ssa.asset_id = a.id AND ssa.stage = ?
             WHERE COALESCE(s.trashed, 0) = 0",
        )
        .bind(STAGE_METADATA)
        .bind(STAGE_OCR)
        .bind(STAGE_SEMANTIC_VISUAL)
        .bind(STAGE_SEMANTIC_TEXT)
        .bind(STAGE_SEMANTIC_AUDIO)
        .fetch_all(&mut self.db)
        .await?;

        let mut report = ReconcileReport::default();
        let mut stale_metadata_ids: Vec<Uuid> = Vec::new();
        let mut stale_ocr_ids: Vec<Uuid> = Vec::new();
        let mut stale_semantic_visual_ids: Vec<Uuid> = Vec::new();
        let mut stale_semantic_text_ids: Vec<Uuid> = Vec::new();
        let mut stale_semantic_audio_ids: Vec<Uuid> = Vec::new();
        let mut backfill_meta: Vec<(Uuid, i64, i64)> = Vec::new();

        for row in &rows {
            let asset = read_asset(row, self.managed_root.as_deref())?;
            report.checked += 1;
            let Some((cur_size, cur_mtime)) = file_fingerprint(&asset.path) else {
                continue;
            };
            let has_meta: bool = row.try_get::<i64, _>("has_meta")? != 0;
            let meta_size: Option<i64> = row.try_get("meta_size")?;
            let meta_mtime: Option<i64> = row.try_get("meta_mtime")?;
            let has_ocr_stage: bool = row.try_get::<i64, _>("has_ocr_stage")? != 0;
            let ocr_size: Option<i64> = row.try_get("ocr_size")?;
            let ocr_mtime: Option<i64> = row.try_get("ocr_mtime")?;
            let has_sv_stage: bool = row.try_get::<i64, _>("has_sv_stage")? != 0;
            let sv_size: Option<i64> = row.try_get("sv_size")?;
            let sv_mtime: Option<i64> = row.try_get("sv_mtime")?;
            let has_st_stage: bool = row.try_get::<i64, _>("has_st_stage")? != 0;
            let st_size: Option<i64> = row.try_get("st_size")?;
            let st_mtime: Option<i64> = row.try_get("st_mtime")?;
            let has_sa_stage: bool = row.try_get::<i64, _>("has_sa_stage")? != 0;
            let sa_size: Option<i64> = row.try_get("sa_size")?;
            let sa_mtime: Option<i64> = row.try_get("sa_mtime")?;

            match (meta_size, meta_mtime) {
                (Some(rec_size), Some(rec_mtime)) => {
                    if rec_size != cur_size || rec_mtime != cur_mtime {
                        stale_metadata_ids.push(asset.id);
                    }
                }
                _ if has_meta => {
                    // Upgraded from schema v20: record current fingerprint without forced re-index.
                    backfill_meta.push((asset.id, cur_size, cur_mtime));
                }
                _ => {}
            }

            if has_ocr_stage && (ocr_size != Some(cur_size) || ocr_mtime != Some(cur_mtime)) {
                stale_ocr_ids.push(asset.id);
            }
            if has_sv_stage && (sv_size != Some(cur_size) || sv_mtime != Some(cur_mtime)) {
                stale_semantic_visual_ids.push(asset.id);
            }
            if has_st_stage && (st_size != Some(cur_size) || st_mtime != Some(cur_mtime)) {
                stale_semantic_text_ids.push(asset.id);
            }
            if has_sa_stage && (sa_size != Some(cur_size) || sa_mtime != Some(cur_mtime)) {
                stale_semantic_audio_ids.push(asset.id);
            }
        }

        if stale_metadata_ids.is_empty()
            && stale_ocr_ids.is_empty()
            && stale_semantic_visual_ids.is_empty()
            && stale_semantic_text_ids.is_empty()
            && stale_semantic_audio_ids.is_empty()
            && backfill_meta.is_empty()
        {
            return Ok(report);
        }

        let now_ms = Utc::now().timestamp_millis();
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        for (id, size, mtime) in backfill_meta {
            write_stage_state(
                &mut tx,
                id,
                STAGE_METADATA,
                Some((size, mtime)),
                METADATA_STAGE_ENGINE,
                now_ms,
            )
            .await?;
        }
        for id in &stale_metadata_ids {
            sqlx::query("DELETE FROM asset_color WHERE asset_id = ?")
                .bind(id.as_bytes().as_slice())
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM asset_meta WHERE asset_id = ?")
                .bind(id.as_bytes().as_slice())
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
                .bind(id.as_bytes().as_slice())
                .bind(STAGE_METADATA)
                .execute(&mut *tx)
                .await?;
        }
        for id in &stale_ocr_ids {
            sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
                .bind(id.as_bytes().as_slice())
                .bind(STAGE_OCR)
                .execute(&mut *tx)
                .await?;
        }
        for id in &stale_semantic_visual_ids {
            sqlx::query("DELETE FROM asset_embedding WHERE asset_id = ? AND modality = 'visual'")
                .bind(id.as_bytes().as_slice())
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
                .bind(id.as_bytes().as_slice())
                .bind(STAGE_SEMANTIC_VISUAL)
                .execute(&mut *tx)
                .await?;
        }
        for id in &stale_semantic_text_ids {
            sqlx::query("DELETE FROM asset_embedding WHERE asset_id = ? AND modality = 'text'")
                .bind(id.as_bytes().as_slice())
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
                .bind(id.as_bytes().as_slice())
                .bind(STAGE_SEMANTIC_TEXT)
                .execute(&mut *tx)
                .await?;
        }
        for id in &stale_semantic_audio_ids {
            sqlx::query("DELETE FROM asset_embedding WHERE asset_id = ? AND modality = 'audio'")
                .bind(id.as_bytes().as_slice())
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
                .bind(id.as_bytes().as_slice())
                .bind(STAGE_SEMANTIC_AUDIO)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;

        let mut stale_sem_unique: HashSet<Uuid> = HashSet::new();
        stale_sem_unique.extend(stale_semantic_visual_ids);
        stale_sem_unique.extend(stale_semantic_text_ids);
        stale_sem_unique.extend(stale_semantic_audio_ids);
        report.stale_metadata = stale_metadata_ids.len();
        report.stale_ocr = stale_ocr_ids.len();
        report.stale_semantic = stale_sem_unique.len();
        Ok(report)
    }

    /// Count non-trashed, OCR-eligible assets (raster images + scanned/text-less PDFs)
    /// that do not have a completed OCR stage yet.
    pub async fn ocr_pending_count(&mut self) -> Result<u64, Error> {
        let rows = sqlx::query(
            "SELECT a.format, COALESCE(t.native_text, '') AS native_text
             FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_text t ON t.asset_id = a.id
             LEFT JOIN asset_stage_state so ON so.asset_id = a.id AND so.stage = ?
             WHERE COALESCE(s.trashed, 0) = 0 AND so.asset_id IS NULL",
        )
        .bind(STAGE_OCR)
        .fetch_all(&mut self.db)
        .await?;

        let mut count = 0u64;
        for row in &rows {
            let format_str: String = row.try_get("format")?;
            let Some(format) = Format::from_id(&format_str) else {
                continue;
            };
            if !is_ocr_eligible_format(format) {
                continue;
            }
            if format == Format::Pdf {
                let native_text: String = row.try_get("native_text")?;
                if native_text.chars().filter(|c| !c.is_whitespace()).count()
                    >= PDF_NATIVE_TEXT_MIN_CHARS
                {
                    continue;
                }
            }
            count += 1;
        }
        Ok(count)
    }

    /// Run OCR on a single asset on-demand (works identically for Linked and Managed).
    /// When `force_pdf_with_native_text` is true, PDFs are OCR'd even if they already
    /// have native text.
    pub async fn ocr_asset(
        &mut self,
        id: Uuid,
        engine: &dyn OcrEngine,
        max_pdf_pages: usize,
        force_pdf_with_native_text: bool,
    ) -> Result<String, Error> {
        let row = sqlx::query(
            "SELECT a.*, COALESCE(t.native_text, '') AS native_text
             FROM asset a
             LEFT JOIN asset_text t ON t.asset_id = a.id
             WHERE a.id = ?",
        )
        .bind(id.as_bytes().as_slice())
        .fetch_optional(&mut self.db)
        .await?
        .ok_or(Error::InvalidRecord("asset ID"))?;
        let asset = read_asset(&row, self.managed_root.as_deref())?;
        let native_text: String = row.try_get("native_text")?;
        let fingerprint = file_fingerprint(&asset.path);
        let effective_native = if force_pdf_with_native_text {
            ""
        } else {
            native_text.as_str()
        };

        let extracted = extract_text_from_asset(
            engine,
            &asset.path,
            asset.format,
            effective_native,
            max_pdf_pages,
        )
        .map_err(|err| Error::Io(std::io::Error::other(err.to_string())))?;

        let text = extracted.unwrap_or_default();
        let now_ms = Utc::now().timestamp_millis();
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "INSERT INTO asset_text (asset_id, ocr_text) VALUES (?, ?)
             ON CONFLICT(asset_id) DO UPDATE SET ocr_text = excluded.ocr_text",
        )
        .bind(id.as_bytes().as_slice())
        .bind(text.trim())
        .execute(&mut *tx)
        .await?;
        write_stage_state(
            &mut tx,
            id,
            STAGE_OCR,
            fingerprint,
            engine.engine_id(),
            now_ms,
        )
        .await?;
        sync_fts_asset(&mut tx, id).await?;
        tx.commit().await?;
        Ok(text.trim().to_owned())
    }

    /// Run OCR on up to `limit` pending OCR-eligible non-trashed assets.
    /// Returns the number of assets processed in this batch.
    pub async fn ocr_unindexed(
        &mut self,
        engine: &dyn OcrEngine,
        limit: usize,
        max_pdf_pages: usize,
    ) -> Result<usize, Error> {
        if limit == 0 {
            return Ok(0);
        }
        let rows = sqlx::query(
            "SELECT a.*, COALESCE(t.native_text, '') AS native_text
             FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_text t ON t.asset_id = a.id
             LEFT JOIN asset_stage_state so ON so.asset_id = a.id AND so.stage = ?
             WHERE COALESCE(s.trashed, 0) = 0 AND so.asset_id IS NULL
             ORDER BY a.imported_at_unix_ms DESC",
        )
        .bind(STAGE_OCR)
        .fetch_all(&mut self.db)
        .await?;

        let mut candidates = Vec::new();
        for row in &rows {
            let asset = read_asset(row, self.managed_root.as_deref())?;
            if !is_ocr_eligible_format(asset.format) {
                continue;
            }
            let native_text: String = row.try_get("native_text")?;
            if asset.format == Format::Pdf
                && native_text.chars().filter(|c| !c.is_whitespace()).count()
                    >= PDF_NATIVE_TEXT_MIN_CHARS
            {
                continue;
            }
            candidates.push((asset, native_text));
            if candidates.len() >= limit {
                break;
            }
        }

        let mut processed = 0usize;
        for (asset, native_text) in candidates {
            let fingerprint = file_fingerprint(&asset.path);
            let extracted = match extract_text_from_asset(
                engine,
                &asset.path,
                asset.format,
                &native_text,
                max_pdf_pages,
            ) {
                Ok(text) => text.unwrap_or_default(),
                Err(_) => String::new(),
            };
            let now_ms = Utc::now().timestamp_millis();
            let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query(
                "INSERT INTO asset_text (asset_id, ocr_text) VALUES (?, ?)
                 ON CONFLICT(asset_id) DO UPDATE SET ocr_text = excluded.ocr_text",
            )
            .bind(asset.id.as_bytes().as_slice())
            .bind(extracted.trim())
            .execute(&mut *tx)
            .await?;
            write_stage_state(
                &mut tx,
                asset.id,
                STAGE_OCR,
                fingerprint,
                engine.engine_id(),
                now_ms,
            )
            .await?;
            sync_fts_asset(&mut tx, asset.id).await?;
            tx.commit().await?;
            processed += 1;
        }
        Ok(processed)
    }

    /// Clear extracted OCR text and OCR stage markers so OCR can run fresh on all assets.
    pub async fn reset_ocr(&mut self) -> Result<(), Error> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM asset_stage_state WHERE stage = ?")
            .bind(STAGE_OCR)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE asset_text SET ocr_text = ''")
            .execute(&mut *tx)
            .await?;
        rebuild_fts_in_tx(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Return the engine identifier that last ran OCR on `id`, if any.
    pub async fn asset_ocr_engine(&mut self, id: Uuid) -> Result<Option<String>, Error> {
        let engine: Option<String> = sqlx::query_scalar(
            "SELECT engine FROM asset_stage_state WHERE asset_id = ? AND stage = ?",
        )
        .bind(id.as_bytes().as_slice())
        .bind(STAGE_OCR)
        .fetch_optional(&mut self.db)
        .await?;
        Ok(engine)
    }

    pub async fn asset_meta(&mut self, id: Uuid) -> Result<Option<AssetMeta>, Error> {
        let row = sqlx::query("SELECT * FROM asset_meta WHERE asset_id = ?")
            .bind(id.as_bytes().as_slice())
            .fetch_optional(&mut self.db)
            .await?;
        row.as_ref().map(read_asset_meta).transpose()
    }

    pub async fn asset_colors(&mut self, id: Uuid) -> Result<Vec<PaletteColor>, Error> {
        let rows = sqlx::query(
            "SELECT oklab_l, oklab_a, oklab_b, rgb_hex, weight
             FROM asset_color WHERE asset_id = ? ORDER BY rank ASC",
        )
        .bind(id.as_bytes().as_slice())
        .fetch_all(&mut self.db)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let hex: String = row.try_get("rgb_hex")?;
            let rgb = parse_hex_color(&hex).unwrap_or([0, 0, 0]);
            out.push(PaletteColor {
                rgb,
                hex,
                oklab: [
                    row.try_get::<f64, _>("oklab_l")? as f32,
                    row.try_get::<f64, _>("oklab_a")? as f32,
                    row.try_get::<f64, _>("oklab_b")? as f32,
                ],
                weight: row.try_get::<f64, _>("weight")? as f32,
            });
        }
        Ok(out)
    }

    pub async fn asset_text(&mut self, id: Uuid) -> Result<AssetText, Error> {
        let row = sqlx::query("SELECT native_text, ocr_text FROM asset_text WHERE asset_id = ?")
            .bind(id.as_bytes().as_slice())
            .fetch_optional(&mut self.db)
            .await?;
        match row {
            Some(row) => Ok(AssetText {
                native_text: row.try_get("native_text")?,
                ocr_text: row.try_get("ocr_text")?,
            }),
            None => Ok(AssetText::default()),
        }
    }

    /// Store OCR text for an asset and update the FTS5 index (also used by Phase 2).
    pub async fn set_asset_ocr_text(&mut self, id: Uuid, ocr_text: &str) -> Result<(), Error> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "INSERT INTO asset_text (asset_id, ocr_text) VALUES (?, ?)
             ON CONFLICT(asset_id) DO UPDATE SET ocr_text = excluded.ocr_text",
        )
        .bind(id.as_bytes().as_slice())
        .bind(ocr_text.trim())
        .execute(&mut *tx)
        .await?;
        sync_fts_asset(&mut tx, id).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn rebuild_fts_index(&mut self) -> Result<(), Error> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        rebuild_fts_in_tx(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Set optional color and parent tag (simple hierarchy) on an existing library tag.
    pub async fn set_tag_metadata(
        &mut self,
        name: &str,
        color: Option<&str>,
        parent: Option<&str>,
    ) -> Result<(), Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::EmptyTagName);
        }
        let parent = parent.map(str::trim).filter(|p| !p.is_empty());
        let color = color.map(str::trim).filter(|c| !c.is_empty());

        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM library_tag WHERE name = ?)")
                .bind(name)
                .fetch_one(&mut *tx)
                .await?;
        if !exists {
            return Err(Error::UnknownTag);
        }
        if let Some(p) = parent {
            if p == name {
                return Err(Error::InvalidRecord("tag parent cycle"));
            }
            let parent_exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM library_tag WHERE name = ?)")
                    .bind(p)
                    .fetch_one(&mut *tx)
                    .await?;
            if !parent_exists {
                return Err(Error::UnknownTag);
            }
            // Prevent cycles: walk ancestors of `p` to ensure `name` is not among them.
            let creates_cycle: bool = sqlx::query_scalar(
                "WITH RECURSIVE ancestors(t) AS (
                     SELECT parent FROM library_tag WHERE name = ? AND parent IS NOT NULL
                     UNION
                     SELECT lt.parent FROM library_tag lt JOIN ancestors a ON lt.name = a.t
                     WHERE lt.parent IS NOT NULL
                 )
                 SELECT EXISTS (SELECT 1 FROM ancestors WHERE t = ?)",
            )
            .bind(p)
            .bind(name)
            .fetch_one(&mut *tx)
            .await?;
            if creates_cycle {
                return Err(Error::InvalidRecord("tag parent cycle"));
            }
        }
        sqlx::query("UPDATE library_tag SET color = ?, parent = ? WHERE name = ?")
            .bind(color)
            .bind(parent)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        rebuild_fts_in_tx(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn update_tag(
        &mut self,
        old_name: &str,
        new_name: &str,
        color: Option<&str>,
        parent: Option<&str>,
        aliases: &[String],
    ) -> Result<(), Error> {
        let old_name = old_name.trim();
        let new_name = new_name.trim();
        if old_name.is_empty() || new_name.is_empty() {
            return Err(Error::EmptyTagName);
        }
        let color = color.map(str::trim).filter(|s| !s.is_empty());
        let parent = parent.map(str::trim).filter(|s| !s.is_empty());
        let parent = if parent == Some(old_name) {
            Some(new_name)
        } else {
            parent
        };
        if parent == Some(new_name) {
            return Err(Error::InvalidRecord("tag cannot be its own parent"));
        }

        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM library_tag WHERE name = ?)")
                .bind(old_name)
                .fetch_one(&mut *tx)
                .await?;
        if !exists {
            return Err(Error::UnknownTag);
        }

        if new_name != old_name {
            let taken: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM library_tag WHERE name = ?)")
                    .bind(new_name)
                    .fetch_one(&mut *tx)
                    .await?;
            if taken {
                return Err(Error::TagExists);
            }
            sqlx::query("INSERT INTO library_tag (name, color, parent) VALUES (?, NULL, NULL)")
                .bind(new_name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE asset_tag SET tag = ? WHERE tag = ?")
                .bind(new_name)
                .bind(old_name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE library_tag SET parent = ? WHERE parent = ?")
                .bind(new_name)
                .bind(old_name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE tag_alias SET tag = ? WHERE tag = ?")
                .bind(new_name)
                .bind(old_name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM library_tag WHERE name = ?")
                .bind(old_name)
                .execute(&mut *tx)
                .await?;
        }

        if let Some(p) = parent {
            let parent_exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM library_tag WHERE name = ?)")
                    .bind(p)
                    .fetch_one(&mut *tx)
                    .await?;
            if !parent_exists {
                return Err(Error::UnknownTag);
            }
            let creates_cycle: bool = sqlx::query_scalar(
                "WITH RECURSIVE anc(n) AS (
                    SELECT parent FROM library_tag WHERE name = ?
                    UNION ALL
                    SELECT t.parent FROM library_tag t JOIN anc a ON t.name = a.n WHERE t.parent IS NOT NULL
                )
                SELECT EXISTS (SELECT 1 FROM anc WHERE n = ?)",
            )
            .bind(p)
            .bind(new_name)
            .fetch_one(&mut *tx)
            .await?;
            if creates_cycle {
                return Err(Error::InvalidRecord("tag parent cycle"));
            }
        }

        sqlx::query("UPDATE library_tag SET color = ?, parent = ? WHERE name = ?")
            .bind(color)
            .bind(parent)
            .bind(new_name)
            .execute(&mut *tx)
            .await?;

        sqlx::query("DELETE FROM tag_alias WHERE tag = ?")
            .bind(new_name)
            .execute(&mut *tx)
            .await?;
        let mut seen = HashSet::new();
        for alias in aliases {
            let trimmed = alias.trim();
            if trimmed.is_empty() || !seen.insert(trimmed.to_ascii_lowercase()) {
                continue;
            }
            let res = sqlx::query(
                "INSERT INTO tag_alias (alias, tag) VALUES (?, ?) ON CONFLICT DO NOTHING",
            )
            .bind(trimmed)
            .bind(new_name)
            .execute(&mut *tx)
            .await?;
            if res.rows_affected() == 0 {
                return Err(Error::TagExists);
            }
        }

        rebuild_fts_in_tx(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn add_tag_alias(&mut self, tag: &str, alias: &str) -> Result<(), Error> {
        let tag = tag.trim();
        let alias = alias.trim();
        if tag.is_empty() || alias.is_empty() {
            return Err(Error::EmptyTagName);
        }
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM library_tag WHERE name = ?)")
                .bind(tag)
                .fetch_one(&mut *tx)
                .await?;
        if !exists {
            return Err(Error::UnknownTag);
        }
        let res =
            sqlx::query("INSERT INTO tag_alias (alias, tag) VALUES (?, ?) ON CONFLICT DO NOTHING")
                .bind(alias)
                .bind(tag)
                .execute(&mut *tx)
                .await?;
        if res.rows_affected() == 0 {
            return Err(Error::TagExists);
        }
        sync_fts_for_tag(&mut tx, tag).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn remove_tag_alias(&mut self, alias: &str) -> Result<(), Error> {
        let alias = alias.trim();
        if alias.is_empty() {
            return Err(Error::EmptyTagName);
        }
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let tag: Option<String> = sqlx::query_scalar("SELECT tag FROM tag_alias WHERE alias = ?")
            .bind(alias)
            .fetch_optional(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM tag_alias WHERE alias = ?")
            .bind(alias)
            .execute(&mut *tx)
            .await?;
        if let Some(tag) = tag {
            sync_fts_for_tag(&mut tx, &tag).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn tags_info(&mut self) -> Result<Vec<TagInfo>, Error> {
        let rows = sqlx::query(
            "SELECT lt.name, lt.color, lt.parent,
                    (SELECT COUNT(*) FROM asset_tag at
                     LEFT JOIN asset_state s ON s.asset_id = at.asset_id
                     WHERE at.tag = lt.name AND COALESCE(s.trashed, 0) = 0) AS cnt
             FROM library_tag lt ORDER BY lt.name",
        )
        .fetch_all(&mut self.db)
        .await?;
        let alias_rows = sqlx::query("SELECT tag, alias FROM tag_alias ORDER BY alias")
            .fetch_all(&mut self.db)
            .await?;
        let mut aliases_by_tag: HashMap<String, Vec<String>> = HashMap::new();
        for row in alias_rows {
            let tag: String = row.try_get("tag")?;
            let alias: String = row.try_get("alias")?;
            aliases_by_tag.entry(tag).or_default().push(alias);
        }
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let name: String = row.try_get("name")?;
            out.push(TagInfo {
                aliases: aliases_by_tag.remove(&name).unwrap_or_default(),
                name,
                color: row.try_get("color")?,
                parent: row.try_get("parent")?,
                count: row.try_get::<i64, _>("cnt")?.max(0) as u64,
            });
        }
        Ok(out)
    }

    pub async fn smart_folders(&mut self) -> Result<Vec<SmartFolder>, Error> {
        let rows =
            sqlx::query("SELECT id, name, icon, color, rules_json FROM smart_folder ORDER BY name")
                .fetch_all(&mut self.db)
                .await?;
        rows.iter().map(read_smart_folder).collect()
    }

    pub async fn create_smart_folder(
        &mut self,
        name: &str,
        appearance: Appearance,
        rules: &SmartFolderRules,
    ) -> Result<SmartFolder, Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::EmptyCategoryName);
        }
        let id = Uuid::new_v4();
        let rules_json =
            serde_json::to_string(rules).map_err(|_| Error::InvalidRecord("smart folder rules"))?;
        let icon = if appearance.icon.trim().is_empty() {
            "sparkles".to_owned()
        } else {
            appearance.icon.trim().to_owned()
        };
        let color = appearance
            .color
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned);
        let res = sqlx::query(
            "INSERT INTO smart_folder (id, name, icon, color, rules_json) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(name) DO NOTHING",
        )
        .bind(id.as_bytes().as_slice())
        .bind(name)
        .bind(&icon)
        .bind(&color)
        .bind(&rules_json)
        .execute(&mut self.db)
        .await?;
        if res.rows_affected() == 0 {
            return Err(Error::CategoryNameExists);
        }
        Ok(SmartFolder {
            id,
            name: name.to_owned(),
            appearance: Appearance { icon, color },
            rules: rules.clone(),
        })
    }

    pub async fn update_smart_folder(
        &mut self,
        id: Uuid,
        name: &str,
        appearance: Appearance,
        rules: &SmartFolderRules,
    ) -> Result<(), Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::EmptyCategoryName);
        }
        let rules_json =
            serde_json::to_string(rules).map_err(|_| Error::InvalidRecord("smart folder rules"))?;
        let icon = if appearance.icon.trim().is_empty() {
            "sparkles".to_owned()
        } else {
            appearance.icon.trim().to_owned()
        };
        let color = appearance
            .color
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_owned);
        let res = sqlx::query(
            "UPDATE smart_folder SET name = ?, icon = ?, color = ?, rules_json = ? WHERE id = ?",
        )
        .bind(name)
        .bind(&icon)
        .bind(&color)
        .bind(&rules_json)
        .bind(id.as_bytes().as_slice())
        .execute(&mut self.db)
        .await?;
        if res.rows_affected() == 0 {
            return Err(Error::CategoryMissing);
        }
        Ok(())
    }

    pub async fn delete_smart_folder(&mut self, id: Uuid) -> Result<(), Error> {
        sqlx::query("DELETE FROM smart_folder WHERE id = ?")
            .bind(id.as_bytes().as_slice())
            .execute(&mut self.db)
            .await?;
        Ok(())
    }

    /// Search assets using structured `SmartFolderRules` (including multi-color OkLab,
    /// FTS5 text, tag hierarchy/aliases, orientation, transparency, rating, etc.).
    pub async fn find_by_rules(
        &mut self,
        rules: &SmartFolderRules,
    ) -> Result<Vec<(Asset, AssetState)>, Error> {
        let mut snapshot = self.db.begin().await?;
        crate::managed::ensure_kind(&mut snapshot, self.library.kind).await?;
        let rows = query_assets_with_rules(
            &mut snapshot,
            self.managed_root.as_deref(),
            AssetView::All,
            "",
            None,
            false,
            Some(rules),
        )
        .await?;
        snapshot.commit().await?;
        Ok(rows)
    }

    /// Convenience search for assets matching one or more perceptual OkLab colors.
    pub async fn find_by_colors(
        &mut self,
        colors: &[ColorFilter],
    ) -> Result<Vec<(Asset, AssetState)>, Error> {
        let rules = SmartFolderRules {
            colors: colors.to_vec(),
            ..SmartFolderRules::default()
        };
        self.find_by_rules(&rules).await
    }

    /// Find exact (SHA-256) and visual perceptual (dHash Hamming distance <= `max_hamming`)
    /// duplicate groups among non-trashed assets.
    pub async fn find_duplicates(
        &mut self,
        max_hamming: u32,
    ) -> Result<Vec<DuplicateGroup>, Error> {
        let rows = sqlx::query(
            "SELECT a.*, m.phash FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_meta m ON m.asset_id = a.id
             WHERE COALESCE(s.trashed, 0) = 0
             ORDER BY a.imported_at_unix_ms ASC, a.display_name ASC",
        )
        .fetch_all(&mut self.db)
        .await?;

        let mut items: Vec<(Asset, Option<u64>)> = Vec::with_capacity(rows.len());
        for row in &rows {
            let asset = read_asset(row, self.managed_root.as_deref())?;
            let phash = row.try_get::<Option<i64>, _>("phash")?.map(|v| v as u64);
            items.push((asset, phash));
        }

        let mut groups = Vec::new();
        let mut by_sha: BTreeMap<[u8; 32], Vec<usize>> = BTreeMap::new();
        for (idx, (asset, _)) in items.iter().enumerate() {
            by_sha.entry(asset.sha256_at_import).or_default().push(idx);
        }

        let mut exact_members: HashSet<usize> = HashSet::new();
        for indices in by_sha.values() {
            if indices.len() >= 2 {
                for &idx in indices {
                    exact_members.insert(idx);
                }
                groups.push(DuplicateGroup {
                    kind: DuplicateKind::ExactSha256,
                    assets: indices.iter().map(|&i| items[i].0.clone()).collect(),
                });
            }
        }

        // Visual perceptual duplicates via connected components of Hamming distance <= max_hamming.
        let hashed: Vec<(usize, u64)> = items
            .iter()
            .enumerate()
            .filter_map(|(idx, (_, ph))| ph.map(|h| (idx, h)))
            .collect();

        let n = hashed.len();
        let mut visited = vec![false; n];
        for i in 0..n {
            if visited[i] {
                continue;
            }
            let mut stack = vec![i];
            visited[i] = true;
            let mut component = Vec::new();
            let mut max_dist = 0u32;
            while let Some(cur) = stack.pop() {
                component.push(hashed[cur].0);
                let h_cur = hashed[cur].1;
                for j in 0..n {
                    if !visited[j] {
                        let d = hamming_distance(h_cur, hashed[j].1);
                        if d <= max_hamming {
                            visited[j] = true;
                            if d > max_dist {
                                max_dist = d;
                            }
                            stack.push(j);
                        }
                    }
                }
            }
            if component.len() >= 2 {
                // Skip if all members already belong to the exact same SHA-256 group.
                let first_sha = items[component[0]].0.sha256_at_import;
                if component.iter().all(|&idx| {
                    items[idx].0.sha256_at_import == first_sha && exact_members.contains(&idx)
                }) {
                    continue;
                }
                component.sort_unstable();
                groups.push(DuplicateGroup {
                    kind: DuplicateKind::VisualPerceptual {
                        max_distance: max_dist,
                    },
                    assets: component
                        .into_iter()
                        .map(|idx| items[idx].0.clone())
                        .collect(),
                });
            }
        }

        Ok(groups)
    }

    /// Merge tags, categories, notes, source_url, favorite, highest rating, and point comments
    /// from `duplicate_ids` onto `keep_id`. Optionally moves duplicates to Trash.
    pub async fn merge_duplicates(
        &mut self,
        keep_id: Uuid,
        duplicate_ids: &[Uuid],
        trash_duplicates: bool,
    ) -> Result<(), Error> {
        let dups: Vec<Uuid> = duplicate_ids
            .iter()
            .copied()
            .filter(|&id| id != keep_id)
            .collect();
        if dups.is_empty() {
            return Ok(());
        }

        let keep_bytes = keep_id.as_bytes().as_slice();
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;

        let keep_exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM asset WHERE id = ?)")
                .bind(keep_bytes)
                .fetch_one(&mut *tx)
                .await?;
        if !keep_exists {
            return Err(Error::InvalidRecord("keep asset ID"));
        }

        let (mut best_rating, mut merged_notes, mut merged_url): (u8, String, String) =
            match sqlx::query(
                "SELECT rating, notes, source_url FROM asset_details WHERE asset_id = ?",
            )
            .bind(keep_bytes)
            .fetch_optional(&mut *tx)
            .await?
            {
                Some(row) => (
                    row.try_get("rating")?,
                    row.try_get("notes")?,
                    row.try_get("source_url")?,
                ),
                None => (0, String::new(), String::new()),
            };

        let mut is_fav: bool = sqlx::query_scalar(
            "SELECT COALESCE((SELECT favorite FROM asset_state WHERE asset_id = ?), 0)",
        )
        .bind(keep_bytes)
        .fetch_one(&mut *tx)
        .await?;

        for dup_id in &dups {
            let dup_bytes = dup_id.as_bytes().as_slice();
            // Merge tags
            sqlx::query(
                "INSERT INTO asset_tag (asset_id, tag)
                 SELECT ?, tag FROM asset_tag WHERE asset_id = ?
                 ON CONFLICT DO NOTHING",
            )
            .bind(keep_bytes)
            .bind(dup_bytes)
            .execute(&mut *tx)
            .await?;

            // Merge categories
            sqlx::query(
                "INSERT INTO folder_asset (folder_id, asset_id)
                 SELECT folder_id, ? FROM folder_asset WHERE asset_id = ?
                 ON CONFLICT DO NOTHING",
            )
            .bind(keep_bytes)
            .bind(dup_bytes)
            .execute(&mut *tx)
            .await?;

            // Merge point comments
            sqlx::query(
                "INSERT INTO asset_comment (asset_id, x, y, body)
                 SELECT ?, x, y, body FROM asset_comment WHERE asset_id = ?",
            )
            .bind(keep_bytes)
            .bind(dup_bytes)
            .execute(&mut *tx)
            .await?;

            // Merge details
            if let Some(row) = sqlx::query(
                "SELECT rating, notes, source_url FROM asset_details WHERE asset_id = ?",
            )
            .bind(dup_bytes)
            .fetch_optional(&mut *tx)
            .await?
            {
                let r: u8 = row.try_get("rating")?;
                let n: String = row.try_get("notes")?;
                let u: String = row.try_get("source_url")?;
                best_rating = best_rating.max(r);
                let n_trim = n.trim();
                if !n_trim.is_empty() && !merged_notes.contains(n_trim) {
                    if !merged_notes.trim().is_empty() {
                        merged_notes.push('\n');
                    }
                    merged_notes.push_str(n_trim);
                }
                if merged_url.trim().is_empty() && !u.trim().is_empty() {
                    merged_url = u.trim().to_owned();
                }
            }

            let dup_fav: bool = sqlx::query_scalar(
                "SELECT COALESCE((SELECT favorite FROM asset_state WHERE asset_id = ?), 0)",
            )
            .bind(dup_bytes)
            .fetch_one(&mut *tx)
            .await?;
            is_fav |= dup_fav;

            if trash_duplicates {
                sqlx::query(
                    "INSERT INTO asset_state (asset_id, trashed) VALUES (?, 1)
                     ON CONFLICT(asset_id) DO UPDATE SET trashed = 1",
                )
                .bind(dup_bytes)
                .execute(&mut *tx)
                .await?;
            }
        }

        sqlx::query(
            "INSERT INTO asset_details (asset_id, rating, notes, source_url) VALUES (?, ?, ?, ?)
             ON CONFLICT(asset_id) DO UPDATE SET
                 rating = excluded.rating,
                 notes = excluded.notes,
                 source_url = excluded.source_url",
        )
        .bind(keep_bytes)
        .bind(best_rating)
        .bind(&merged_notes)
        .bind(&merged_url)
        .execute(&mut *tx)
        .await?;

        if is_fav {
            sqlx::query(
                "INSERT INTO asset_state (asset_id, favorite) VALUES (?, 1)
                 ON CONFLICT(asset_id) DO UPDATE SET favorite = 1",
            )
            .bind(keep_bytes)
            .execute(&mut *tx)
            .await?;
        }

        sync_fts_asset(&mut tx, keep_id).await?;
        tx.commit().await?;
        Ok(())
    }
}

pub(crate) async fn write_extracted_index(
    db: &mut SqliteConnection,
    id: Uuid,
    meta: &AssetMeta,
    colors: &[PaletteColor],
    native_text: &str,
) -> Result<(), Error> {
    let id_bytes = id.as_bytes().as_slice();
    sqlx::query(
        "INSERT INTO asset_meta (
             asset_id, width, height, has_alpha, is_animated, is_hdr, color_space,
             captured_at, camera_make, camera_model, lens_model, artist, copyright,
             exif_title, exif_caption, exif_keywords, font_family, font_subfamily,
             avg_luma, avg_cct, phash, indexed_at_unix_ms
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(asset_id) DO UPDATE SET
             width = excluded.width,
             height = excluded.height,
             has_alpha = excluded.has_alpha,
             is_animated = excluded.is_animated,
             is_hdr = excluded.is_hdr,
             color_space = excluded.color_space,
             captured_at = excluded.captured_at,
             camera_make = excluded.camera_make,
             camera_model = excluded.camera_model,
             lens_model = excluded.lens_model,
             artist = excluded.artist,
             copyright = excluded.copyright,
             exif_title = excluded.exif_title,
             exif_caption = excluded.exif_caption,
             exif_keywords = excluded.exif_keywords,
             font_family = excluded.font_family,
             font_subfamily = excluded.font_subfamily,
             avg_luma = excluded.avg_luma,
             avg_cct = excluded.avg_cct,
             phash = excluded.phash,
             indexed_at_unix_ms = excluded.indexed_at_unix_ms",
    )
    .bind(id_bytes)
    .bind(meta.width.map(i64::from))
    .bind(meta.height.map(i64::from))
    .bind(i64::from(meta.has_alpha))
    .bind(i64::from(meta.is_animated))
    .bind(i64::from(meta.is_hdr))
    .bind(&meta.color_space)
    .bind(&meta.captured_at)
    .bind(&meta.camera_make)
    .bind(&meta.camera_model)
    .bind(&meta.lens_model)
    .bind(&meta.artist)
    .bind(&meta.copyright)
    .bind(&meta.exif_title)
    .bind(&meta.exif_caption)
    .bind(&meta.exif_keywords)
    .bind(&meta.font_family)
    .bind(&meta.font_subfamily)
    .bind(meta.avg_luma.map(f64::from))
    .bind(meta.avg_cct.map(f64::from))
    .bind(meta.phash.map(|h| h as i64))
    .bind(meta.indexed_at_unix_ms)
    .execute(&mut *db)
    .await?;

    sqlx::query("DELETE FROM asset_color WHERE asset_id = ?")
        .bind(id_bytes)
        .execute(&mut *db)
        .await?;
    for (rank, color) in colors.iter().enumerate() {
        let hex = if color.hex.len() == 7 {
            color.hex.clone()
        } else {
            format_hex(color.rgb)
        };
        let lab = color.oklab;
        let weight = f64::from(color.weight.clamp(1e-6, 1.0));
        sqlx::query(
            "INSERT INTO asset_color (asset_id, rank, oklab_l, oklab_a, oklab_b, rgb_hex, weight)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id_bytes)
        .bind(rank as i64)
        .bind(f64::from(lab[0]))
        .bind(f64::from(lab[1]))
        .bind(f64::from(lab[2]))
        .bind(&hex)
        .bind(weight)
        .execute(&mut *db)
        .await?;
    }

    sqlx::query(
        "INSERT INTO asset_text (asset_id, native_text) VALUES (?, ?)
         ON CONFLICT(asset_id) DO UPDATE SET native_text = excluded.native_text",
    )
    .bind(id_bytes)
    .bind(native_text)
    .execute(&mut *db)
    .await?;

    Ok(())
}

pub(crate) async fn sync_fts_asset(db: &mut SqliteConnection, id: Uuid) -> Result<(), Error> {
    sync_fts_asset_inner(db, id, true).await
}

async fn sync_fts_asset_inner(
    db: &mut SqliteConnection,
    id: Uuid,
    invalidate_semantic_text: bool,
) -> Result<(), Error> {
    let id_hex = id.simple().to_string();
    let id_bytes = id.as_bytes().as_slice();
    if invalidate_semantic_text {
        // Updating OCR, native text, notes, tags, or display name invalidates ONLY the text
        // semantic stage so visual embeddings remain intact.
        sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
            .bind(id_bytes)
            .bind(STAGE_SEMANTIC_TEXT)
            .execute(&mut *db)
            .await?;
    }
    sqlx::query("DELETE FROM asset_fts WHERE asset_id = ?")
        .bind(&id_hex)
        .execute(&mut *db)
        .await?;

    let Some(display_name): Option<String> =
        sqlx::query_scalar("SELECT display_name FROM asset WHERE id = ?")
            .bind(id_bytes)
            .fetch_optional(&mut *db)
            .await?
    else {
        return Ok(());
    };

    // Gather direct tags, their ancestor tags, and aliases for all of them.
    let tag_terms: Vec<String> = sqlx::query_scalar(
        "WITH RECURSIVE direct_and_ancestors(t) AS (
             SELECT tag FROM asset_tag WHERE asset_id = ?
             UNION
             SELECT lt.parent FROM library_tag lt
             JOIN direct_and_ancestors da ON lt.name = da.t
             WHERE lt.parent IS NOT NULL
         )
         SELECT t FROM direct_and_ancestors
         UNION
         SELECT ta.alias FROM tag_alias ta
         JOIN direct_and_ancestors da ON ta.tag = da.t",
    )
    .bind(id_bytes)
    .fetch_all(&mut *db)
    .await?;
    let tags_text = tag_terms.join(" ");

    let (notes, source_url): (String, String) =
        match sqlx::query("SELECT notes, source_url FROM asset_details WHERE asset_id = ?")
            .bind(id_bytes)
            .fetch_optional(&mut *db)
            .await?
        {
            Some(row) => (row.try_get("notes")?, row.try_get("source_url")?),
            None => (String::new(), String::new()),
        };

    let comment_bodies: Vec<String> =
        sqlx::query_scalar("SELECT body FROM asset_comment WHERE asset_id = ?")
            .bind(id_bytes)
            .fetch_all(&mut *db)
            .await?;
    let comments_text = comment_bodies.join(" ");

    let metadata_text = match sqlx::query("SELECT * FROM asset_meta WHERE asset_id = ?")
        .bind(id_bytes)
        .fetch_optional(&mut *db)
        .await?
    {
        Some(row) => read_asset_meta(&row)?.searchable_metadata_text(),
        None => String::new(),
    };

    let (native_text, ocr_text): (String, String) =
        match sqlx::query("SELECT native_text, ocr_text FROM asset_text WHERE asset_id = ?")
            .bind(id_bytes)
            .fetch_optional(&mut *db)
            .await?
        {
            Some(row) => (row.try_get("native_text")?, row.try_get("ocr_text")?),
            None => (String::new(), String::new()),
        };

    sqlx::query(
        "INSERT INTO asset_fts (
             asset_id, display_name, tags, notes, source_url, comments,
             metadata_text, native_text, ocr_text
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id_hex)
    .bind(&display_name)
    .bind(&tags_text)
    .bind(&notes)
    .bind(&source_url)
    .bind(&comments_text)
    .bind(&metadata_text)
    .bind(&native_text)
    .bind(&ocr_text)
    .execute(&mut *db)
    .await?;

    Ok(())
}

pub(crate) async fn delete_fts_asset(db: &mut SqliteConnection, id: Uuid) -> Result<(), Error> {
    let id_hex = id.simple().to_string();
    sqlx::query("DELETE FROM asset_fts WHERE asset_id = ?")
        .bind(&id_hex)
        .execute(&mut *db)
        .await?;
    Ok(())
}

pub(crate) async fn ensure_v20_columns(db: &mut SqliteConnection) -> Result<(), Error> {
    let columns = [
        (
            "asset_details",
            "source_url",
            "ALTER TABLE asset_details ADD COLUMN source_url TEXT NOT NULL DEFAULT ''",
        ),
        (
            "library_tag",
            "color",
            "ALTER TABLE library_tag ADD COLUMN color TEXT",
        ),
        (
            "library_tag",
            "parent",
            "ALTER TABLE library_tag ADD COLUMN parent TEXT REFERENCES library_tag(name) ON DELETE SET NULL",
        ),
    ];
    for (table, column, alter_sql) in columns {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pragma_table_info(?) WHERE name = ?)")
                .bind(table)
                .bind(column)
                .fetch_one(&mut *db)
                .await?;
        if !exists {
            sqlx::raw_sql(alter_sql).execute(&mut *db).await?;
        }
    }
    Ok(())
}

pub(crate) async fn rebuild_fts_in_tx(db: &mut SqliteConnection) -> Result<(), Error> {
    sqlx::query("DELETE FROM asset_fts")
        .execute(&mut *db)
        .await?;
    let rows = sqlx::query("SELECT id FROM asset")
        .fetch_all(&mut *db)
        .await?;
    for row in rows {
        let id = read_id(&row)?;
        sync_fts_asset_inner(db, id, false).await?;
    }
    Ok(())
}

async fn sync_fts_for_tag(db: &mut SqliteConnection, tag: &str) -> Result<(), Error> {
    let rows = sqlx::query(
        "WITH RECURSIVE descendants(t) AS (
             SELECT ?
             UNION
             SELECT lt.name FROM library_tag lt JOIN descendants d ON lt.parent = d.t
         )
         SELECT DISTINCT asset_id AS id FROM asset_tag WHERE tag IN (SELECT t FROM descendants)",
    )
    .bind(tag)
    .fetch_all(&mut *db)
    .await?;
    for row in rows {
        let id = read_id(&row)?;
        sync_fts_asset_inner(db, id, false).await?;
    }
    Ok(())
}

/// Core unified search evaluator used by `Catalog::read_filtered` and `Catalog::find_by_rules`.
pub(crate) async fn query_assets_with_rules(
    db: &mut SqliteConnection,
    managed_root: Option<&Path>,
    view: AssetView,
    needle: &str,
    tag: Option<&str>,
    include_subcategories: bool,
    explicit_rules: Option<&SmartFolderRules>,
) -> Result<Vec<(Asset, AssetState)>, Error> {
    // Load SmartFolder rules if view is AssetView::SmartFolder(id).
    let loaded_rules = if let AssetView::SmartFolder(sf_id) = view {
        let row =
            sqlx::query("SELECT id, name, icon, color, rules_json FROM smart_folder WHERE id = ?")
                .bind(sf_id.as_bytes().as_slice())
                .fetch_optional(&mut *db)
                .await?;
        match row {
            Some(row) => Some(read_smart_folder(&row)?.rules),
            None => return Ok(Vec::new()),
        }
    } else {
        None
    };
    let merged_rules;
    let rules = match (explicit_rules, loaded_rules.as_ref()) {
        (Some(explicit), Some(loaded)) => {
            let mut combined = loaded.clone();
            if !explicit.query.trim().is_empty() {
                if combined.query.trim().is_empty() {
                    combined.query = explicit.query.clone();
                } else {
                    combined.query = format!("{} {}", combined.query, explicit.query);
                }
            }
            combined
                .include_tags
                .extend(explicit.include_tags.iter().cloned());
            combined
                .exclude_tags
                .extend(explicit.exclude_tags.iter().cloned());
            combined.formats.extend(explicit.formats.iter().cloned());
            combined.colors.extend(explicit.colors.iter().cloned());
            if let Some(min_rating) = explicit.min_rating {
                combined.min_rating = Some(
                    combined
                        .min_rating
                        .map_or(min_rating, |r| r.max(min_rating)),
                );
            }
            combined.favorite_only |= explicit.favorite_only;
            combined.untagged_only |= explicit.untagged_only;
            if explicit.has_alpha.is_some() {
                combined.has_alpha = explicit.has_alpha;
            }
            if explicit.is_animated.is_some() {
                combined.is_animated = explicit.is_animated;
            }
            if explicit.is_hdr.is_some() {
                combined.is_hdr = explicit.is_hdr;
            }
            if explicit.has_text.is_some() {
                combined.has_text = explicit.has_text;
            }
            if explicit.orientation.is_some() {
                combined.orientation = explicit.orientation;
            }
            if let Some(w) = explicit.min_width {
                combined.min_width = Some(combined.min_width.map_or(w, |cur| cur.max(w)));
            }
            if let Some(h) = explicit.min_height {
                combined.min_height = Some(combined.min_height.map_or(h, |cur| cur.max(h)));
            }
            if !explicit.source_url_contains.trim().is_empty() {
                combined.source_url_contains = explicit.source_url_contains.clone();
            }
            merged_rules = combined;
            Some(&merged_rules)
        }
        (Some(explicit), None) => Some(explicit),
        (None, Some(loaded)) => Some(loaded),
        (None, None) => None,
    };

    let parsed = parse_search_query(needle);
    let rules_parsed = rules
        .map(|r| parse_search_query(&r.query))
        .unwrap_or_default();

    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT asset.*, COALESCE(asset_state.favorite, 0) AS favorite,
                COALESCE(asset_state.trashed, 0) AS trashed
         FROM asset
         LEFT JOIN asset_state ON asset_state.asset_id = asset.id
         LEFT JOIN asset_details ON asset_details.asset_id = asset.id
         LEFT JOIN asset_meta ON asset_meta.asset_id = asset.id
         WHERE COALESCE(asset_state.trashed, 0) = ",
    );
    query.push_bind(view == AssetView::Trash);

    // Apply parsed user needle query (FTS5 + substring fallback for exact compatibility).
    apply_parsed_query(&mut query, &parsed, needle);

    // Apply view constraints
    match &view {
        AssetView::Recent => {
            let cutoff = Utc::now() - chrono::Duration::days(30);
            query
                .push(" AND asset.imported_at_unix_ms >= ")
                .push_bind(cutoff.timestamp_millis());
        }
        AssetView::Favorites => {
            query.push(" AND COALESCE(asset_state.favorite, 0) = 1");
        }
        AssetView::Untagged => {
            query.push(
                " AND NOT EXISTS (SELECT 1 FROM asset_tag WHERE asset_tag.asset_id = asset.id)",
            );
        }
        AssetView::Category(id) => {
            query.push(
                " AND EXISTS (SELECT 1 FROM folder_asset WHERE folder_asset.asset_id = asset.id AND ",
            );
            if include_subcategories {
                query
                    .push("folder_id IN (WITH RECURSIVE descendants(id) AS (SELECT ")
                    .push_bind(id.as_bytes().to_vec())
                    .push(" UNION SELECT folder.id FROM folder JOIN descendants ON folder.parent_id = descendants.id) SELECT id FROM descendants))");
            } else {
                query
                    .push("folder_id = ")
                    .push_bind(id.as_bytes().to_vec())
                    .push(")");
            }
        }
        AssetView::Tag(tag_name) => {
            push_tag_hierarchy_filter(&mut query, tag_name, true);
        }
        AssetView::SmartFolder(_) | AssetView::All | AssetView::Random | AssetView::Trash => {}
    }

    if let Some(tag_name) = tag {
        push_tag_hierarchy_filter(&mut query, tag_name, true);
    }

    // Apply SmartFolder / explicit rules
    if let Some(r) = rules {
        if !r.query.trim().is_empty() {
            apply_parsed_query(&mut query, &rules_parsed, &r.query);
        }
        for t in &r.include_tags {
            push_tag_hierarchy_filter(&mut query, t, true);
        }
        for t in &r.exclude_tags {
            push_tag_hierarchy_filter(&mut query, t, false);
        }
        if !r.formats.is_empty() {
            query.push(" AND LOWER(asset.format) IN (");
            let mut sep = query.separated(", ");
            for f in &r.formats {
                sep.push_bind(f.trim().to_ascii_lowercase());
            }
            query.push(")");
        }
        for cf in &r.colors {
            push_color_filter(&mut query, cf);
        }
        if let Some(min_rating) = r.min_rating {
            query
                .push(" AND COALESCE(asset_details.rating, 0) >= ")
                .push_bind(i64::from(min_rating));
        }
        if r.favorite_only {
            query.push(" AND COALESCE(asset_state.favorite, 0) = 1");
        }
        if r.untagged_only {
            query.push(
                " AND NOT EXISTS (SELECT 1 FROM asset_tag WHERE asset_tag.asset_id = asset.id)",
            );
        }
        if let Some(has_alpha) = r.has_alpha {
            query
                .push(" AND COALESCE(asset_meta.has_alpha, 0) = ")
                .push_bind(i64::from(has_alpha));
        }
        if let Some(is_animated) = r.is_animated {
            query
                .push(" AND COALESCE(asset_meta.is_animated, 0) = ")
                .push_bind(i64::from(is_animated));
        }
        if let Some(is_hdr) = r.is_hdr {
            query
                .push(" AND COALESCE(asset_meta.is_hdr, 0) = ")
                .push_bind(i64::from(is_hdr));
        }
        if let Some(has_text) = r.has_text {
            push_has_text_filter(&mut query, has_text);
        }
        if let Some(orient) = r.orientation {
            push_orientation_filter(&mut query, orient);
        }
        if let Some(min_w) = r.min_width {
            query
                .push(" AND asset_meta.width >= ")
                .push_bind(i64::from(min_w));
        }
        if let Some(min_h) = r.min_height {
            query
                .push(" AND asset_meta.height >= ")
                .push_bind(i64::from(min_h));
        }
        let url_needle = r.source_url_contains.trim();
        if !url_needle.is_empty() {
            query
                .push(" AND instr(LOWER(COALESCE(asset_details.source_url, '')), LOWER(")
                .push_bind(url_needle.to_owned())
                .push(")) > 0");
        }
    }

    if view == AssetView::Recent {
        query.push(" ORDER BY asset.imported_at_unix_ms DESC, asset.display_name, asset.path");
    } else {
        query.push(" ORDER BY asset.display_name, asset.path");
    }

    let rows = query.build().fetch_all(&mut *db).await?;
    rows.iter()
        .map(|row| {
            Ok((
                read_asset(row, managed_root)?,
                AssetState {
                    favorite: row.try_get("favorite")?,
                    trashed: row.try_get("trashed")?,
                },
            ))
        })
        .collect()
}

fn apply_parsed_query(
    query: &mut sqlx::QueryBuilder<sqlx::Sqlite>,
    parsed: &ParsedQuery,
    raw_needle: &str,
) {
    if parsed.is_empty() && raw_needle.trim().is_empty() {
        return;
    }

    if let Some(fts_expr) = parsed.fts_match_expr() {
        query.push(" AND (EXISTS (SELECT 1 FROM asset_fts WHERE asset_fts.asset_id = LOWER(HEX(asset.id)) AND asset_fts MATCH ");
        query.push_bind(fts_expr);
        query.push(")");
        // Substring fallback on display_name/tag when user types a mid-word substring (e.g. "cat" in "my_cat.png").
        if parsed.include_terms.len() == 1 && !parsed.has_structured_filters() {
            let term = parsed.include_terms[0].clone();
            query
                .push(" OR instr(LOWER(asset.display_name), LOWER(")
                .push_bind(term.clone())
                .push(")) > 0 OR EXISTS (SELECT 1 FROM asset_tag WHERE asset_tag.asset_id = asset.id AND instr(LOWER(asset_tag.tag), LOWER(")
                .push_bind(term)
                .push(")) > 0)");
        }
        query.push(")");
    } else if !raw_needle.trim().is_empty() && !parsed.has_structured_filters() {
        // Pure punctuation / non-FTS fallback (case-sensitive literal match)
        let term = raw_needle.trim().to_owned();
        query
            .push(" AND (instr(asset.display_name, ")
            .push_bind(term.clone())
            .push(") > 0 OR EXISTS (SELECT 1 FROM asset_tag WHERE asset_tag.asset_id = asset.id AND instr(asset_tag.tag, ")
            .push_bind(term)
            .push(") > 0))");
    }

    if let Some(exclude_expr) = parsed.fts_exclude_expr() {
        query
            .push(" AND NOT EXISTS (SELECT 1 FROM asset_fts WHERE asset_fts.asset_id = LOWER(HEX(asset.id)) AND asset_fts MATCH ")
            .push_bind(exclude_expr)
            .push(")");
    }

    for t in &parsed.include_tags {
        push_tag_hierarchy_filter(query, t, true);
    }
    for t in &parsed.exclude_tags {
        push_tag_hierarchy_filter(query, t, false);
    }
    if !parsed.formats.is_empty() {
        query.push(" AND LOWER(asset.format) IN (");
        let mut sep = query.separated(", ");
        for f in &parsed.formats {
            sep.push_bind(f.clone());
        }
        query.push(")");
    }
    for cf in &parsed.colors {
        push_color_filter(query, cf);
    }
    if parsed.untagged_only {
        query.push(" AND NOT EXISTS (SELECT 1 FROM asset_tag WHERE asset_tag.asset_id = asset.id)");
    }
    if let Some(has_alpha) = parsed.has_alpha {
        query
            .push(" AND COALESCE(asset_meta.has_alpha, 0) = ")
            .push_bind(i64::from(has_alpha));
    }
    if let Some(is_animated) = parsed.is_animated {
        query
            .push(" AND COALESCE(asset_meta.is_animated, 0) = ")
            .push_bind(i64::from(is_animated));
    }
    if let Some(is_hdr) = parsed.is_hdr {
        query
            .push(" AND COALESCE(asset_meta.is_hdr, 0) = ")
            .push_bind(i64::from(is_hdr));
    }
    if let Some(has_text) = parsed.has_text {
        push_has_text_filter(query, has_text);
    }
    if let Some(min_rating) = parsed.min_rating {
        query
            .push(" AND COALESCE(asset_details.rating, 0) >= ")
            .push_bind(i64::from(min_rating));
    }
    if let Some(orient) = parsed.orientation {
        push_orientation_filter(query, orient);
    }
}

fn push_has_text_filter(query: &mut sqlx::QueryBuilder<sqlx::Sqlite>, has_text: bool) {
    if has_text {
        query.push(
            " AND EXISTS (SELECT 1 FROM asset_text t
                          WHERE t.asset_id = asset.id
                            AND (length(trim(t.native_text)) > 0 OR length(trim(t.ocr_text)) > 0))",
        );
    } else {
        query.push(
            " AND NOT EXISTS (SELECT 1 FROM asset_text t
                              WHERE t.asset_id = asset.id
                                AND (length(trim(t.native_text)) > 0 OR length(trim(t.ocr_text)) > 0))",
        );
    }
}

/// Match an asset having (or not having) `tag_or_alias` or any descendant tag in the hierarchy.
fn push_tag_hierarchy_filter(
    query: &mut sqlx::QueryBuilder<sqlx::Sqlite>,
    tag_or_alias: &str,
    include: bool,
) {
    let trimmed = tag_or_alias.trim().to_owned();
    if include {
        query.push(" AND EXISTS (");
    } else {
        query.push(" AND NOT EXISTS (");
    }
    query
        .push(
            "SELECT 1 FROM asset_tag WHERE asset_tag.asset_id = asset.id AND asset_tag.tag IN (
                WITH RECURSIVE resolved(t) AS (
                    SELECT name FROM library_tag WHERE LOWER(name) = LOWER(",
        )
        .push_bind(trimmed.clone())
        .push(") UNION SELECT tag FROM tag_alias WHERE LOWER(alias) = LOWER(")
        .push_bind(trimmed)
        .push(
            ") UNION SELECT lt.name FROM library_tag lt JOIN resolved r ON lt.parent = r.t
                ) SELECT t FROM resolved))",
        );
}

fn push_color_filter(query: &mut sqlx::QueryBuilder<sqlx::Sqlite>, filter: &ColorFilter) {
    let Some(lab) = filter.oklab() else {
        return;
    };
    let max_dist_sq = f64::from(filter.tolerance) * f64::from(filter.tolerance);
    let l = f64::from(lab[0]);
    let a = f64::from(lab[1]);
    let b = f64::from(lab[2]);
    query
        .push(" AND EXISTS (SELECT 1 FROM asset_color c WHERE c.asset_id = asset.id AND ((c.oklab_l - ")
        .push_bind(l)
        .push(")*(c.oklab_l - ")
        .push_bind(l)
        .push(") + (c.oklab_a - ")
        .push_bind(a)
        .push(")*(c.oklab_a - ")
        .push_bind(a)
        .push(") + (c.oklab_b - ")
        .push_bind(b)
        .push(")*(c.oklab_b - ")
        .push_bind(b)
        .push(")) <= ")
        .push_bind(max_dist_sq)
        .push(")");
}

fn push_orientation_filter(
    query: &mut sqlx::QueryBuilder<sqlx::Sqlite>,
    orient: OrientationFilter,
) {
    match orient {
        OrientationFilter::Landscape => {
            query.push(" AND asset_meta.width IS NOT NULL AND asset_meta.height IS NOT NULL AND asset_meta.width > asset_meta.height");
        }
        OrientationFilter::Portrait => {
            query.push(" AND asset_meta.width IS NOT NULL AND asset_meta.height IS NOT NULL AND asset_meta.height > asset_meta.width");
        }
        OrientationFilter::Square => {
            query.push(" AND asset_meta.width IS NOT NULL AND asset_meta.height IS NOT NULL AND asset_meta.width = asset_meta.height");
        }
    }
}

pub(crate) fn read_asset_meta(row: &sqlx::sqlite::SqliteRow) -> Result<AssetMeta, Error> {
    Ok(AssetMeta {
        width: row.try_get::<Option<i64>, _>("width")?.map(|v| v as u32),
        height: row.try_get::<Option<i64>, _>("height")?.map(|v| v as u32),
        has_alpha: row.try_get::<i64, _>("has_alpha")? != 0,
        is_animated: row.try_get::<i64, _>("is_animated")? != 0,
        is_hdr: row.try_get::<i64, _>("is_hdr")? != 0,
        color_space: row.try_get("color_space")?,
        captured_at: row.try_get("captured_at")?,
        camera_make: row.try_get("camera_make")?,
        camera_model: row.try_get("camera_model")?,
        lens_model: row.try_get("lens_model")?,
        artist: row.try_get("artist")?,
        copyright: row.try_get("copyright")?,
        exif_title: row.try_get("exif_title")?,
        exif_caption: row.try_get("exif_caption")?,
        exif_keywords: row.try_get("exif_keywords")?,
        font_family: row.try_get("font_family")?,
        font_subfamily: row.try_get("font_subfamily")?,
        avg_luma: row.try_get::<Option<f64>, _>("avg_luma")?.map(|v| v as f32),
        avg_cct: row.try_get::<Option<f64>, _>("avg_cct")?.map(|v| v as f32),
        phash: row.try_get::<Option<i64>, _>("phash")?.map(|v| v as u64),
        indexed_at_unix_ms: row.try_get("indexed_at_unix_ms")?,
    })
}

pub(crate) fn read_smart_folder(row: &sqlx::sqlite::SqliteRow) -> Result<SmartFolder, Error> {
    let id = read_id(row)?;
    let rules_json: String = row.try_get("rules_json")?;
    let rules: SmartFolderRules = serde_json::from_str(&rules_json)
        .map_err(|_| Error::InvalidRecord("smart folder rules"))?;
    Ok(SmartFolder {
        id,
        name: row.try_get("name")?,
        appearance: Appearance {
            icon: row.try_get("icon")?,
            color: row.try_get("color")?,
        },
        rules,
    })
}
