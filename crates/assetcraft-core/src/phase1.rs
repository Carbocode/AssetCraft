use crate::indexer::{AssetMeta, AssetText, extract_asset_index};
use crate::local_file;
use crate::ocr::{
    OcrEngine, PDF_NATIVE_TEXT_MIN_CHARS, STAGE_METADATA, STAGE_OCR, extract_text_from_asset,
    is_ocr_eligible_format,
};
use crate::palette::{PaletteColor, format_hex, parse_hex_color};
use crate::phash::{compute_luma_grid_rgba, hamming_distance, is_low_info_dhash, luma_grids_match};
use crate::provenance::{
    AssetLicense, AssetProvenance, C2paStatus, LicenseUpdate, sanitize_license_id,
};
use crate::search::{
    ColorFilter, DuplicateGroup, DuplicateKind, OrientationFilter, ParsedQuery, SmartFolder,
    SmartFolderRules, TagInfo, parse_search_query,
};
use crate::semantic::{STAGE_SEMANTIC_AUDIO, STAGE_SEMANTIC_TEXT, STAGE_SEMANTIC_VISUAL};
use crate::{
    Appearance, Asset, AssetState, AssetView, Catalog, Error, Format, read_asset, read_id,
};
use chrono::Utc;
use sha2::{Digest, Sha256};
use sqlx::sqlite::SqliteConnection;
use sqlx::{Connection, Row};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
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

/// Outcome of an OCR batch. Skipped assets retain their pending stage for a later retry.
#[derive(Debug, Default)]
pub struct OcrBatchReport {
    pub processed: usize,
    pub skipped: usize,
    pub first_skip: Option<String>,
}

impl OcrBatchReport {
    fn record_skip(&mut self, asset: &Asset, reason: impl std::fmt::Display) {
        self.skipped += 1;
        self.first_skip
            .get_or_insert_with(|| format!("{}: {reason}", asset.display_name));
    }

    /// Preserves the count-only OCR API's error when every attempted asset was skipped.
    pub fn processed_or_error(&self) -> Result<usize, Error> {
        if self.processed == 0
            && let Some(message) = &self.first_skip
        {
            return Err(Error::Io(std::io::Error::other(message.clone())));
        }
        Ok(self.processed)
    }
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
    sqlx::query(
        "INSERT INTO asset_stage_revision (asset_id, stage, revision) VALUES (?, ?, 1)
         ON CONFLICT(asset_id, stage) DO UPDATE SET
           revision = asset_stage_revision.revision + 1",
    )
    .bind(asset_id.as_bytes().as_slice())
    .bind(stage)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Persist forced OCR refresh intent without touching the engine recorded by the last
/// successful OCR stage. Existing entries keep their older fingerprint so reconcile can still
/// detect a changed original.
pub(crate) async fn write_ocr_refresh(
    tx: &mut SqliteConnection,
    asset_id: Uuid,
    fingerprint: Option<(i64, i64)>,
) -> Result<(), Error> {
    let (file_size, file_mtime_ms) = fingerprint.unwrap_or((0, 0));
    sqlx::query(
        "INSERT INTO asset_ocr_refresh (asset_id, file_size, file_mtime_ms) VALUES (?, ?, ?)
         ON CONFLICT(asset_id) DO NOTHING",
    )
    .bind(asset_id.as_bytes().as_slice())
    .bind(file_size)
    .bind(file_mtime_ms)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// Record OCR refresh intent for every eligible asset inside an existing transaction.
/// Existing stage fingerprints are copied without touching engine provenance, and assets that
/// never ran OCR (such as native-text PDFs) receive their current fingerprint.
async fn ensure_ocr_refresh(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    managed_root: Option<&Path>,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO asset_ocr_refresh (asset_id, file_size, file_mtime_ms)
         SELECT ss.asset_id, ss.file_size, ss.file_mtime_ms
         FROM asset_stage_state ss
         LEFT JOIN asset_state s ON s.asset_id = ss.asset_id
         WHERE ss.stage = ? AND COALESCE(s.trashed, 0) = 0
         ON CONFLICT(asset_id) DO NOTHING",
    )
    .bind(STAGE_OCR)
    .execute(&mut **tx)
    .await?;
    let rows = sqlx::query(
        "SELECT a.*,
                (so.asset_id IS NOT NULL) AS has_stage,
                (ro.asset_id IS NOT NULL) AS has_refresh,
                COALESCE(s.trashed, 0) AS trashed
         FROM asset a
         LEFT JOIN asset_state s ON s.asset_id = a.id
         LEFT JOIN asset_stage_state so ON so.asset_id = a.id AND so.stage = ?
         LEFT JOIN asset_ocr_refresh ro ON ro.asset_id = a.id",
    )
    .bind(STAGE_OCR)
    .fetch_all(&mut **tx)
    .await?;
    for row in &rows {
        let asset = read_asset(row, managed_root)?;
        if !is_ocr_eligible_format(asset.format) {
            continue;
        }
        // Advance the revision even for trashed assets and even when the stage row is later
        // deleted, so an extraction started before this reset/force request can never publish
        // its older result after trash/restore.
        sqlx::query(
            "INSERT INTO asset_stage_revision (asset_id, stage, revision) VALUES (?, ?, 1)
             ON CONFLICT(asset_id, stage) DO UPDATE SET
               revision = asset_stage_revision.revision + 1",
        )
        .bind(asset.id.as_bytes().as_slice())
        .bind(STAGE_OCR)
        .execute(&mut **tx)
        .await?;
        let has_stage = row.try_get::<i64, _>("has_stage")? != 0;
        let has_refresh = row.try_get::<i64, _>("has_refresh")? != 0;
        let trashed = row.try_get::<i64, _>("trashed")? != 0;
        if !trashed && !has_stage && !has_refresh {
            write_ocr_refresh(tx, asset.id, file_fingerprint(&asset.path)).await?;
        }
    }
    Ok(())
}

/// Read the monotonic revision of an OCR stage inside the write transaction. A change from the
/// revision observed before extraction means another run committed a result meanwhile.
async fn ocr_stage_revision(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    id: Uuid,
) -> Result<Option<i64>, Error> {
    sqlx::query_scalar("SELECT revision FROM asset_stage_revision WHERE asset_id = ? AND stage = ?")
        .bind(id.as_bytes().as_slice())
        .bind(STAGE_OCR)
        .fetch_optional(&mut **tx)
        .await
        .map_err(Error::from)
}

/// Stat the asset's *current* path from inside the reconciliation write transaction so a
/// concurrent relink cannot make the recheck compare against a path the row no longer uses.
async fn reloaded_file_fingerprint(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    id: Uuid,
    managed_root: Option<&Path>,
) -> Result<Option<(i64, i64)>, Error> {
    let row = sqlx::query("SELECT * FROM asset WHERE id = ?")
        .bind(id.as_bytes().as_slice())
        .fetch_optional(&mut **tx)
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let asset = read_asset(&row, managed_root)?;
    Ok(file_fingerprint(&asset.path))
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
        let mut extracted = extract_asset_index(&asset.path, asset.format)?;
        let now_ms = Utc::now().timestamp_millis();
        extracted.meta.indexed_at_unix_ms = now_ms;
        extracted.provenance.extracted_at_unix_ms = now_ms;

        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        write_extracted_index(
            &mut tx,
            id,
            &extracted.meta,
            &extracted.colors,
            &extracted.native_text,
            &extracted.provenance,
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
        let mut skipped = HashSet::new();
        self.index_unindexed_skipping(limit, &mut skipped).await
    }

    /// Index up to `limit` pending non-trashed assets, paging past unavailable/unreadable files
    /// and recording them in `skip_ids` so the current run advances to older readable assets
    /// while leaving failed originals pending for a future run.
    pub async fn index_unindexed_skipping(
        &mut self,
        limit: usize,
        skip_ids: &mut HashSet<Uuid>,
    ) -> Result<usize, Error> {
        if limit == 0 {
            return Ok(0);
        }
        let page_size = limit.clamp(16, 128) as i64;
        let mut cursor: Option<(i64, Vec<u8>)> = None;
        let mut indexed = 0usize;

        while indexed < limit {
            let rows = if let Some((cur_ts, ref cur_id)) = cursor {
                sqlx::query(
                    "SELECT a.* FROM asset a
                     LEFT JOIN asset_state s ON s.asset_id = a.id
                     LEFT JOIN asset_meta m ON m.asset_id = a.id
                     LEFT JOIN asset_provenance p ON p.asset_id = a.id
                     WHERE COALESCE(s.trashed, 0) = 0
                       AND (m.asset_id IS NULL OR p.asset_id IS NULL)
                       AND (a.imported_at_unix_ms < ? OR (a.imported_at_unix_ms = ? AND a.id < ?))
                     ORDER BY a.imported_at_unix_ms DESC, a.id DESC
                     LIMIT ?",
                )
                .bind(cur_ts)
                .bind(cur_ts)
                .bind(cur_id.as_slice())
                .bind(page_size)
                .fetch_all(&mut self.db)
                .await?
            } else {
                sqlx::query(
                    "SELECT a.* FROM asset a
                     LEFT JOIN asset_state s ON s.asset_id = a.id
                     LEFT JOIN asset_meta m ON m.asset_id = a.id
                     LEFT JOIN asset_provenance p ON p.asset_id = a.id
                     WHERE COALESCE(s.trashed, 0) = 0
                       AND (m.asset_id IS NULL OR p.asset_id IS NULL)
                     ORDER BY a.imported_at_unix_ms DESC, a.id DESC
                     LIMIT ?",
                )
                .bind(page_size)
                .fetch_all(&mut self.db)
                .await?
            };
            if rows.is_empty() {
                break;
            }
            let fetched = rows.len() as i64;
            let mut assets = Vec::with_capacity(rows.len());
            for row in &rows {
                assets.push(read_asset(row, self.managed_root.as_deref())?);
            }
            if let Some(last) = assets.last() {
                cursor = Some((last.imported_at_unix_ms, last.id.as_bytes().to_vec()));
            }

            for asset in assets {
                if indexed >= limit {
                    break;
                }
                if skip_ids.contains(&asset.id) {
                    continue;
                }
                let fingerprint = file_fingerprint(&asset.path);
                let Ok(mut extracted) = extract_asset_index(&asset.path, asset.format) else {
                    // Preserve any previous state and defer temporarily unreadable files for this run.
                    skip_ids.insert(asset.id);
                    continue;
                };
                let now_ms = Utc::now().timestamp_millis();
                extracted.meta.indexed_at_unix_ms = now_ms;
                extracted.provenance.extracted_at_unix_ms = now_ms;
                let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
                write_extracted_index(
                    &mut tx,
                    asset.id,
                    &extracted.meta,
                    &extracted.colors,
                    &extracted.native_text,
                    &extracted.provenance,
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

            if fetched < page_size {
                break;
            }
        }
        Ok(indexed)
    }

    pub async fn unindexed_count(&mut self) -> Result<u64, Error> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_meta m ON m.asset_id = a.id
             LEFT JOIN asset_provenance p ON p.asset_id = a.id
             WHERE COALESCE(s.trashed, 0) = 0
               AND (m.asset_id IS NULL OR p.asset_id IS NULL)",
        )
        .fetch_one(&mut self.db)
        .await?;
        Ok(count.max(0) as u64)
    }

    /// Clear extracted Phase 1 metadata, palettes, and provenance so all assets can be re-indexed
    /// (preserves user notes, tags, comments, licenses, OCR text, and visual/audio semantic stages).
    pub async fn reset_index(&mut self) -> Result<(), Error> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM asset_color")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM asset_meta")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM asset_provenance")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM asset_stage_state WHERE stage = ?")
            .bind(STAGE_METADATA)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE asset_text SET native_text = ''")
            .execute(&mut *tx)
            .await?;
        // Native text was cleared; invalidate semantic text stage & text embeddings while
        // keeping visual and audio stages/embeddings intact.
        sqlx::query("DELETE FROM asset_stage_state WHERE stage = ?")
            .bind(STAGE_SEMANTIC_TEXT)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM asset_embedding WHERE modality = 'text'")
            .execute(&mut *tx)
            .await?;
        rebuild_fts_in_tx(&mut tx).await?;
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
                    oro.file_size AS ocr_refresh_size,
                    oro.file_mtime_ms AS ocr_refresh_mtime,
                    (oro.asset_id IS NOT NULL) AS has_ocr_refresh,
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
             LEFT JOIN asset_ocr_refresh oro ON oro.asset_id = a.id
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
            let has_ocr_refresh: bool = row.try_get::<i64, _>("has_ocr_refresh")? != 0;
            let ocr_refresh_size: Option<i64> = row.try_get("ocr_refresh_size")?;
            let ocr_refresh_mtime: Option<i64> = row.try_get("ocr_refresh_mtime")?;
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

            let ocr_recorded = if has_ocr_stage {
                Some((ocr_size, ocr_mtime))
            } else if has_ocr_refresh {
                Some((ocr_refresh_size, ocr_refresh_mtime))
            } else {
                None
            };
            if let Some((Some(size), Some(mtime))) = ocr_recorded
                && (size != cur_size || mtime != cur_mtime)
            {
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
        let managed_root = self.managed_root.clone();
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        for (id, size, mtime) in backfill_meta {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM asset_stage_state WHERE asset_id = ? AND stage = ?)",
            )
            .bind(id.as_bytes().as_slice())
            .bind(STAGE_METADATA)
            .fetch_one(&mut *tx)
            .await?;
            if !exists {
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
        }

        let mut invalidated_metadata = 0usize;
        let mut invalidated_ocr = 0usize;
        let mut stale_sem_unique: HashSet<Uuid> = HashSet::new();
        let mut fts_refresh_ids: HashSet<Uuid> = HashSet::new();

        for id in stale_metadata_ids {
            let Some((fresh_size, fresh_mtime)) =
                reloaded_file_fingerprint(&mut tx, id, managed_root.as_deref()).await?
            else {
                continue;
            };
            let stored: Option<(i64, i64)> = sqlx::query_as(
                "SELECT file_size, file_mtime_ms FROM asset_stage_state WHERE asset_id = ? AND stage = ?",
            )
            .bind(id.as_bytes().as_slice())
            .bind(STAGE_METADATA)
            .fetch_optional(&mut *tx)
            .await?;
            // Compare the reloaded stage against a fresh on-disk stat under the write lock so
            // a concurrent update+index of a newer version C is never wiped.
            if let Some((sz, mt)) = stored
                && (sz != fresh_size || mt != fresh_mtime)
            {
                sqlx::query("DELETE FROM asset_color WHERE asset_id = ?")
                    .bind(id.as_bytes().as_slice())
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM asset_meta WHERE asset_id = ?")
                    .bind(id.as_bytes().as_slice())
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM asset_provenance WHERE asset_id = ?")
                    .bind(id.as_bytes().as_slice())
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("UPDATE asset_text SET native_text = '' WHERE asset_id = ?")
                    .bind(id.as_bytes().as_slice())
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
                    .bind(id.as_bytes().as_slice())
                    .bind(STAGE_METADATA)
                    .execute(&mut *tx)
                    .await?;
                invalidated_metadata += 1;
                fts_refresh_ids.insert(id);
            }
        }
        for id in stale_ocr_ids {
            let Some((fresh_size, fresh_mtime)) =
                reloaded_file_fingerprint(&mut tx, id, managed_root.as_deref()).await?
            else {
                continue;
            };
            let stored_stage: Option<(i64, i64)> = sqlx::query_as(
                "SELECT file_size, file_mtime_ms FROM asset_stage_state WHERE asset_id = ? AND stage = ?",
            )
            .bind(id.as_bytes().as_slice())
            .bind(STAGE_OCR)
            .fetch_optional(&mut *tx)
            .await?;
            let stored_refresh: Option<(i64, i64)> = sqlx::query_as(
                "SELECT file_size, file_mtime_ms FROM asset_ocr_refresh WHERE asset_id = ?",
            )
            .bind(id.as_bytes().as_slice())
            .fetch_optional(&mut *tx)
            .await?;
            let had_refresh = stored_refresh.is_some();
            let stale = stored_stage
                .into_iter()
                .chain(stored_refresh)
                .any(|(sz, mt)| sz != fresh_size || mt != fresh_mtime);
            if stale {
                sqlx::query("UPDATE asset_text SET ocr_text = '' WHERE asset_id = ?")
                    .bind(id.as_bytes().as_slice())
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
                    .bind(id.as_bytes().as_slice())
                    .bind(STAGE_OCR)
                    .execute(&mut *tx)
                    .await?;
                if had_refresh {
                    // Invalidation clears stale output, not the user's forced-refresh intent:
                    // keep the pending marker and re-baseline it on the current file so a
                    // normal follow-up still reaches native-text PDFs.
                    sqlx::query(
                        "INSERT INTO asset_ocr_refresh (asset_id, file_size, file_mtime_ms)
                         VALUES (?, ?, ?)
                         ON CONFLICT(asset_id) DO UPDATE SET
                           file_size = excluded.file_size,
                           file_mtime_ms = excluded.file_mtime_ms",
                    )
                    .bind(id.as_bytes().as_slice())
                    .bind(fresh_size)
                    .bind(fresh_mtime)
                    .execute(&mut *tx)
                    .await?;
                }
                // Text vectors may already encode the OCR text being cleared, and their stage
                // fingerprint can match the new file. Invalidate them together so search cannot
                // keep serving a vector derived from obsolete OCR.
                let has_semantic_text: i64 = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM asset_stage_state WHERE asset_id = ? AND stage = ?)",
                )
                .bind(id.as_bytes().as_slice())
                .bind(STAGE_SEMANTIC_TEXT)
                .fetch_one(&mut *tx)
                .await?;
                if has_semantic_text != 0 {
                    sqlx::query(
                        "DELETE FROM asset_embedding WHERE asset_id = ? AND modality = 'text'",
                    )
                    .bind(id.as_bytes().as_slice())
                    .execute(&mut *tx)
                    .await?;
                    sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
                        .bind(id.as_bytes().as_slice())
                        .bind(STAGE_SEMANTIC_TEXT)
                        .execute(&mut *tx)
                        .await?;
                    stale_sem_unique.insert(id);
                }
                invalidated_ocr += 1;
                fts_refresh_ids.insert(id);
            }
        }
        for id in stale_semantic_visual_ids {
            let Some((fresh_size, fresh_mtime)) =
                reloaded_file_fingerprint(&mut tx, id, managed_root.as_deref()).await?
            else {
                continue;
            };
            let stored: Option<(i64, i64)> = sqlx::query_as(
                "SELECT file_size, file_mtime_ms FROM asset_stage_state WHERE asset_id = ? AND stage = ?",
            )
            .bind(id.as_bytes().as_slice())
            .bind(STAGE_SEMANTIC_VISUAL)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((sz, mt)) = stored
                && (sz != fresh_size || mt != fresh_mtime)
            {
                sqlx::query(
                    "DELETE FROM asset_embedding WHERE asset_id = ? AND modality = 'visual'",
                )
                .bind(id.as_bytes().as_slice())
                .execute(&mut *tx)
                .await?;
                sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
                    .bind(id.as_bytes().as_slice())
                    .bind(STAGE_SEMANTIC_VISUAL)
                    .execute(&mut *tx)
                    .await?;
                stale_sem_unique.insert(id);
            }
        }
        for id in stale_semantic_text_ids {
            let Some((fresh_size, fresh_mtime)) =
                reloaded_file_fingerprint(&mut tx, id, managed_root.as_deref()).await?
            else {
                continue;
            };
            let stored: Option<(i64, i64)> = sqlx::query_as(
                "SELECT file_size, file_mtime_ms FROM asset_stage_state WHERE asset_id = ? AND stage = ?",
            )
            .bind(id.as_bytes().as_slice())
            .bind(STAGE_SEMANTIC_TEXT)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((sz, mt)) = stored
                && (sz != fresh_size || mt != fresh_mtime)
            {
                sqlx::query("DELETE FROM asset_embedding WHERE asset_id = ? AND modality = 'text'")
                    .bind(id.as_bytes().as_slice())
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
                    .bind(id.as_bytes().as_slice())
                    .bind(STAGE_SEMANTIC_TEXT)
                    .execute(&mut *tx)
                    .await?;
                stale_sem_unique.insert(id);
            }
        }
        for id in stale_semantic_audio_ids {
            let Some((fresh_size, fresh_mtime)) =
                reloaded_file_fingerprint(&mut tx, id, managed_root.as_deref()).await?
            else {
                continue;
            };
            let stored: Option<(i64, i64)> = sqlx::query_as(
                "SELECT file_size, file_mtime_ms FROM asset_stage_state WHERE asset_id = ? AND stage = ?",
            )
            .bind(id.as_bytes().as_slice())
            .bind(STAGE_SEMANTIC_AUDIO)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((sz, mt)) = stored
                && (sz != fresh_size || mt != fresh_mtime)
            {
                sqlx::query(
                    "DELETE FROM asset_embedding WHERE asset_id = ? AND modality = 'audio'",
                )
                .bind(id.as_bytes().as_slice())
                .execute(&mut *tx)
                .await?;
                sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
                    .bind(id.as_bytes().as_slice())
                    .bind(STAGE_SEMANTIC_AUDIO)
                    .execute(&mut *tx)
                    .await?;
                stale_sem_unique.insert(id);
            }
        }
        for id in fts_refresh_ids {
            sync_fts_asset_inner(&mut tx, id, true, true).await?;
        }
        tx.commit().await?;

        report.stale_metadata = invalidated_metadata;
        report.stale_ocr = invalidated_ocr;
        report.stale_semantic = stale_sem_unique.len();
        Ok(report)
    }

    /// Count non-trashed, OCR-eligible assets (raster images + scanned/text-less PDFs)
    /// that do not have a completed OCR stage yet.
    pub async fn ocr_pending_count(&mut self) -> Result<u64, Error> {
        let rows = sqlx::query(
            "SELECT a.format, COALESCE(t.native_text, '') AS native_text,
                    (ro.asset_id IS NOT NULL) AS forced_refresh
             FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_text t ON t.asset_id = a.id
             LEFT JOIN asset_stage_state so ON so.asset_id = a.id AND so.stage = ?
             LEFT JOIN asset_ocr_refresh ro ON ro.asset_id = a.id
             WHERE COALESCE(s.trashed, 0) = 0
               AND (so.asset_id IS NULL OR ro.asset_id IS NOT NULL)",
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
            let forced_refresh = row.try_get::<i64, _>("forced_refresh")? != 0;
            if format == Format::Pdf && !forced_refresh {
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
            "SELECT a.*, COALESCE(t.native_text, '') AS native_text,
                    COALESCE(t.ocr_text, '') AS ocr_text,
                    (ro.asset_id IS NOT NULL) AS forced_refresh,
                    ro.file_size AS refresh_size,
                    ro.file_mtime_ms AS refresh_mtime
             FROM asset a
             LEFT JOIN asset_text t ON t.asset_id = a.id
             LEFT JOIN asset_ocr_refresh ro ON ro.asset_id = a.id
             WHERE a.id = ?",
        )
        .bind(id.as_bytes().as_slice())
        .fetch_optional(&mut self.db)
        .await?
        .ok_or(Error::InvalidRecord("asset ID"))?;
        let asset = read_asset(&row, self.managed_root.as_deref())?;
        let native_text: String = row.try_get("native_text")?;
        let existing_ocr: String = row.try_get("ocr_text")?;
        let forced_refresh = row.try_get::<i64, _>("forced_refresh")? != 0;
        // Remember which refresh request this call observed so the acknowledgment below can
        // never consume a newer marker committed by another catalog handle.
        let observed_refresh: Option<(i64, i64)> = row
            .try_get::<Option<i64>, _>("refresh_size")?
            .zip(row.try_get::<Option<i64>, _>("refresh_mtime")?);
        let fingerprint = file_fingerprint(&asset.path);
        let force_ocr = force_pdf_with_native_text || forced_refresh;
        let effective_native = if force_ocr { "" } else { native_text.as_str() };
        // A pending forced refresh must actually run OCR, including for native-text PDFs.
        if asset.format == Format::Pdf
            && max_pdf_pages == 0
            && effective_native
                .chars()
                .filter(|c| !c.is_whitespace())
                .count()
                < PDF_NATIVE_TEXT_MIN_CHARS
        {
            return Err(Error::InvalidRecord("PDF OCR page limit"));
        }

        let observed_revision: Option<i64> = sqlx::query_scalar(
            "SELECT revision FROM asset_stage_revision WHERE asset_id = ? AND stage = ?",
        )
        .bind(id.as_bytes().as_slice())
        .bind(STAGE_OCR)
        .fetch_optional(&mut self.db)
        .await?;
        let extracted = extract_text_from_asset(
            engine,
            &asset.path,
            asset.format,
            effective_native,
            max_pdf_pages,
        )
        .map_err(|err| Error::Io(std::io::Error::other(err.to_string())))?;

        let Some(text) = extracted else {
            // Extraction deliberately skipped (for example a native-text PDF without a pending
            // forced refresh). Never overwrite previously extracted OCR text or complete a
            // stage for work that did not run.
            return Ok(existing_ocr.trim().to_owned());
        };
        let now_ms = Utc::now().timestamp_millis();
        let managed_root = self.managed_root.clone();
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        // Never publish text extracted from an older file version after reconcile cleared it.
        if reloaded_file_fingerprint(&mut tx, id, managed_root.as_deref()).await? != fingerprint {
            tx.rollback().await?;
            return Err(Error::Io(std::io::Error::other(
                "OCR input changed while reading; retry",
            )));
        }
        if ocr_stage_revision(&mut tx, id).await? != observed_revision {
            // A concurrent run committed during extraction; keep its result.
            tx.rollback().await?;
            return Ok(self.asset_text(id).await?.ocr_text.trim().to_owned());
        }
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
        if let Some((refresh_size, refresh_mtime)) = observed_refresh {
            sqlx::query(
                "DELETE FROM asset_ocr_refresh
                 WHERE asset_id = ? AND file_size = ? AND file_mtime_ms = ?",
            )
            .bind(id.as_bytes().as_slice())
            .bind(refresh_size)
            .bind(refresh_mtime)
            .execute(&mut *tx)
            .await?;
        }
        sync_fts_asset(&mut tx, id).await?;
        tx.commit().await?;
        Ok(text.trim().to_owned())
    }

    /// Mark all OCR stages as pending without deleting existing `ocr_text` so bounded
    /// forced OCR refreshes remain resumable with `ocr_pending_count()` and normal follow-ups
    /// while preserving previously extracted text until replacement succeeds. The stage row is
    /// retained (with a forced-refresh sentinel and its last successful fingerprint) so
    /// reconcile can still invalidate text when the original changes, and native-text PDFs stay
    /// eligible until the forced refresh actually reaches them.
    pub async fn mark_ocr_stale(&mut self) -> Result<(), Error> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        ensure_ocr_refresh(&mut tx, self.managed_root.as_deref()).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Run OCR on up to `limit` pending OCR-eligible non-trashed assets.
    /// Returns the number of assets processed in this batch.
    pub async fn ocr_unindexed(
        &mut self,
        engine: &dyn OcrEngine,
        limit: usize,
        max_pdf_pages: usize,
    ) -> Result<usize, Error> {
        self.ocr_batch(engine, limit, max_pdf_pages, false).await
    }

    /// Run OCR on up to `limit` pending OCR-eligible non-trashed assets, paging past unreadable
    /// candidates recorded in `skip_ids`.
    pub async fn ocr_unindexed_skipping(
        &mut self,
        engine: &dyn OcrEngine,
        limit: usize,
        max_pdf_pages: usize,
        skip_ids: &mut HashSet<Uuid>,
    ) -> Result<usize, Error> {
        self.ocr_unindexed_report(engine, limit, max_pdf_pages, skip_ids)
            .await?
            .processed_or_error()
    }

    /// Report successes and unreadable assets separately while retaining skips across batches.
    pub async fn ocr_unindexed_report(
        &mut self,
        engine: &dyn OcrEngine,
        limit: usize,
        max_pdf_pages: usize,
        skip_ids: &mut HashSet<Uuid>,
    ) -> Result<OcrBatchReport, Error> {
        self.ocr_batch_skipping(engine, limit, max_pdf_pages, false, skip_ids)
            .await
    }

    /// Run OCR on up to `limit` OCR-eligible non-trashed assets.
    /// When `force` is `true`, marks OCR stages stale (preserving existing `ocr_text` until
    /// replacement succeeds) so bounded runs can be resumed cleanly without `--force`.
    pub async fn ocr_batch(
        &mut self,
        engine: &dyn OcrEngine,
        limit: usize,
        max_pdf_pages: usize,
        force: bool,
    ) -> Result<usize, Error> {
        self.ocr_batch_report(engine, limit, max_pdf_pages, force)
            .await?
            .processed_or_error()
    }

    /// Run a batch with the same refresh policy as `ocr_batch`, including skip diagnostics.
    pub async fn ocr_batch_report(
        &mut self,
        engine: &dyn OcrEngine,
        limit: usize,
        max_pdf_pages: usize,
        force: bool,
    ) -> Result<OcrBatchReport, Error> {
        let mut skipped = HashSet::new();
        self.ocr_batch_skipping(engine, limit, max_pdf_pages, force, &mut skipped)
            .await
    }

    async fn ocr_batch_skipping(
        &mut self,
        engine: &dyn OcrEngine,
        limit: usize,
        max_pdf_pages: usize,
        force: bool,
        skip_ids: &mut HashSet<Uuid>,
    ) -> Result<OcrBatchReport, Error> {
        if limit == 0 {
            return Ok(OcrBatchReport::default());
        }
        if force {
            self.mark_ocr_stale().await?;
        }
        let ocr_formats: Vec<&'static str> = Format::ALL
            .iter()
            .copied()
            .filter(|&fmt| is_ocr_eligible_format(fmt))
            .map(Format::as_str)
            .collect();
        if ocr_formats.is_empty() {
            return Ok(OcrBatchReport::default());
        }

        let page_size = limit.clamp(16, 64) as i64;
        let managed_root = self.managed_root.clone();
        let mut cursor: Option<(i64, Vec<u8>)> = None;
        let mut report = OcrBatchReport::default();

        while report.processed < limit {
            let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
                "SELECT a.*,
                        SUBSTR(COALESCE(t.native_text, ''), 1, 256) AS native_text_prefix,
                        (ro.asset_id IS NOT NULL) AS forced_refresh,
                        ro.file_size AS refresh_size,
                        ro.file_mtime_ms AS refresh_mtime,
                        sr.revision AS ocr_revision
                 FROM asset a
                 LEFT JOIN asset_state s ON s.asset_id = a.id
                 LEFT JOIN asset_text t ON t.asset_id = a.id
                 LEFT JOIN asset_stage_state so ON so.asset_id = a.id AND so.stage = ",
            );
            qb.push_bind(STAGE_OCR);
            qb.push(" LEFT JOIN asset_stage_revision sr ON sr.asset_id = a.id AND sr.stage = ");
            qb.push_bind(STAGE_OCR);
            qb.push(
                " LEFT JOIN asset_ocr_refresh ro ON ro.asset_id = a.id
                  WHERE COALESCE(s.trashed, 0) = 0
                    AND (so.asset_id IS NULL OR ro.asset_id IS NOT NULL)
                    AND LOWER(a.format) IN (",
            );
            {
                let mut sep = qb.separated(", ");
                for fmt in &ocr_formats {
                    sep.push_bind(*fmt);
                }
            }
            qb.push(")");
            if let Some((cur_ts, ref cur_id)) = cursor {
                qb.push(" AND (a.imported_at_unix_ms < ")
                    .push_bind(cur_ts)
                    .push(" OR (a.imported_at_unix_ms = ")
                    .push_bind(cur_ts)
                    .push(" AND a.id < ")
                    .push_bind(cur_id.as_slice())
                    .push("))");
            }
            qb.push(" ORDER BY a.imported_at_unix_ms DESC, a.id DESC LIMIT ")
                .push_bind(page_size);

            let rows = qb.build().fetch_all(&mut self.db).await?;
            if rows.is_empty() {
                break;
            }
            let fetched = rows.len() as i64;
            let mut page_candidates = Vec::with_capacity(rows.len());
            for row in &rows {
                let asset = read_asset(row, self.managed_root.as_deref())?;
                let native_prefix: String = row.try_get("native_text_prefix")?;
                let forced_refresh: bool = row.try_get::<i64, _>("forced_refresh")? != 0;
                let refresh_fp: Option<(i64, i64)> = row
                    .try_get::<Option<i64>, _>("refresh_size")?
                    .zip(row.try_get::<Option<i64>, _>("refresh_mtime")?);
                let observed_revision: Option<i64> = row.try_get("ocr_revision")?;
                page_candidates.push((
                    asset,
                    native_prefix,
                    forced_refresh,
                    refresh_fp,
                    observed_revision,
                ));
            }
            if let Some((last, _, _, _, _)) = page_candidates.last() {
                cursor = Some((last.imported_at_unix_ms, last.id.as_bytes().to_vec()));
            }

            for (asset, native_prefix, forced_refresh, refresh_fp, observed_revision) in
                page_candidates
            {
                if report.processed >= limit {
                    break;
                }
                if skip_ids.contains(&asset.id) {
                    continue;
                }

                // Forced refreshes (and the normal follow-up that resumes them) must reach
                // native-text PDFs too, so they pass empty native text to force scanned OCR.
                let mut native_for_extraction = String::new();
                if !force && !forced_refresh {
                    if asset.format == Format::Pdf {
                        let prefix_chars =
                            native_prefix.chars().filter(|c| !c.is_whitespace()).count();
                        if prefix_chars >= PDF_NATIVE_TEXT_MIN_CHARS {
                            continue;
                        }
                        // The bounded prefix can undercount when whitespace dominates. Only
                        // this one ambiguous candidate pays for loading its full native text.
                        let full_native: Option<String> = sqlx::query_scalar(
                            "SELECT native_text FROM asset_text WHERE asset_id = ?",
                        )
                        .bind(asset.id.as_bytes().as_slice())
                        .fetch_optional(&mut self.db)
                        .await?;
                        let full_native = full_native.unwrap_or_default();
                        if full_native.chars().filter(|c| !c.is_whitespace()).count()
                            >= PDF_NATIVE_TEXT_MIN_CHARS
                        {
                            continue;
                        }
                        native_for_extraction = full_native;
                    } else {
                        native_for_extraction = native_prefix;
                    }
                }

                if asset.format == Format::Pdf && max_pdf_pages == 0 {
                    // Never report a PDF as processed (or drop its refresh marker) when no page
                    // was actually inspected.
                    skip_ids.insert(asset.id);
                    report.record_skip(&asset, "PDF OCR page limit must be at least 1");
                    continue;
                }

                let fingerprint = file_fingerprint(&asset.path);
                let extracted = match extract_text_from_asset(
                    engine,
                    &asset.path,
                    asset.format,
                    native_for_extraction.as_str(),
                    max_pdf_pages,
                ) {
                    Ok(text) => text.unwrap_or_default(),
                    Err(err) => {
                        // Keep the stage/refresh intent pending so the asset stays retryable in
                        // a later run, but defer it for the rest of this run so older readable
                        // assets proceed.
                        skip_ids.insert(asset.id);
                        report.record_skip(&asset, err);
                        continue;
                    }
                };
                let now_ms = Utc::now().timestamp_millis();
                let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
                if reloaded_file_fingerprint(&mut tx, asset.id, managed_root.as_deref()).await?
                    != fingerprint
                {
                    tx.rollback().await?;
                    skip_ids.insert(asset.id);
                    report.record_skip(&asset, "OCR input changed while reading");
                    continue;
                }
                if ocr_stage_revision(&mut tx, asset.id).await? != observed_revision {
                    // A concurrent run committed during extraction; keep its result.
                    tx.rollback().await?;
                    skip_ids.insert(asset.id);
                    continue;
                }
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
                if let Some((refresh_size, refresh_mtime)) = refresh_fp {
                    // Acknowledge only the request observed before extraction; a marker written
                    // concurrently by another catalog handle stays pending.
                    sqlx::query(
                        "DELETE FROM asset_ocr_refresh
                         WHERE asset_id = ? AND file_size = ? AND file_mtime_ms = ?",
                    )
                    .bind(asset.id.as_bytes().as_slice())
                    .bind(refresh_size)
                    .bind(refresh_mtime)
                    .execute(&mut *tx)
                    .await?;
                }
                sync_fts_asset(&mut tx, asset.id).await?;
                tx.commit().await?;
                report.processed += 1;
            }

            if fetched < page_size {
                break;
            }
        }
        Ok(report)
    }

    /// Clear extracted OCR text and OCR stage markers so OCR can run fresh on all assets
    /// (also invalidates semantic text stages/embeddings while keeping visual and audio intact).
    pub async fn reset_ocr(&mut self) -> Result<(), Error> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        // Record refresh intent for every eligible asset (and preserve requests already created
        // by bounded CLI/MCP runs) in the same transaction that clears output, so no other
        // handle can consume a marker in between.
        ensure_ocr_refresh(&mut tx, self.managed_root.as_deref()).await?;
        sqlx::query("DELETE FROM asset_stage_state WHERE stage = ?")
            .bind(STAGE_OCR)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE asset_text SET ocr_text = ''")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM asset_stage_state WHERE stage = ?")
            .bind(STAGE_SEMANTIC_TEXT)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM asset_embedding WHERE modality = 'text'")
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

    pub async fn asset_provenance(&mut self, id: Uuid) -> Result<Option<AssetProvenance>, Error> {
        let row = sqlx::query("SELECT * FROM asset_provenance WHERE asset_id = ?")
            .bind(id.as_bytes().as_slice())
            .fetch_optional(&mut self.db)
            .await?;
        row.as_ref().map(read_asset_provenance).transpose()
    }

    pub async fn asset_license(&mut self, id: Uuid) -> Result<AssetLicense, Error> {
        let row = sqlx::query("SELECT * FROM asset_license WHERE asset_id = ?")
            .bind(id.as_bytes().as_slice())
            .fetch_optional(&mut self.db)
            .await?;
        match row {
            Some(row) => read_asset_license(&row),
            None => Ok(AssetLicense::default()),
        }
    }

    /// Replace an asset's license & rights metadata and update FTS5.
    pub async fn set_asset_license(
        &mut self,
        id: Uuid,
        license: &AssetLicense,
    ) -> Result<AssetLicense, Error> {
        let mut normalized = AssetLicense {
            license_id: sanitize_license_id(&license.license_id),
            license_url: license.license_url.trim().to_owned(),
            author_credit: license.author_credit.trim().to_owned(),
            rights_notes: license.rights_notes.trim().to_owned(),
            commercial_use: license.commercial_use,
            updated_at_unix_ms: Utc::now().timestamp_millis(),
        };
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM asset WHERE id = ?)")
            .bind(id.as_bytes().as_slice())
            .fetch_one(&mut *tx)
            .await?;
        if !exists {
            return Err(Error::InvalidRecord("asset ID"));
        }
        if normalized.is_empty() {
            sqlx::query("DELETE FROM asset_license WHERE asset_id = ?")
                .bind(id.as_bytes().as_slice())
                .execute(&mut *tx)
                .await?;
            normalized.updated_at_unix_ms = 0;
        } else {
            write_asset_license(&mut tx, id, &normalized).await?;
        }
        sync_fts_asset(&mut tx, id).await?;
        tx.commit().await?;
        Ok(normalized)
    }

    /// Partially update an asset's license & rights metadata and update FTS5.
    pub async fn update_asset_license(
        &mut self,
        id: Uuid,
        update: &LicenseUpdate,
    ) -> Result<AssetLicense, Error> {
        let mut results = self.update_assets_license(&[id], update).await?;
        results
            .pop()
            .map(|(_, lic)| lic)
            .ok_or(Error::InvalidRecord("asset ID"))
    }

    /// Bulk-apply a partial license update across one or more assets in a single transaction.
    pub async fn update_assets_license(
        &mut self,
        ids: &[Uuid],
        update: &LicenseUpdate,
    ) -> Result<Vec<(Uuid, AssetLicense)>, Error> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let now_ms = Utc::now().timestamp_millis();
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let mut updated = Vec::with_capacity(ids.len());
        let mut seen = HashSet::with_capacity(ids.len());

        for &id in ids {
            if !seen.insert(id) {
                continue;
            }
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM asset WHERE id = ?)")
                    .bind(id.as_bytes().as_slice())
                    .fetch_one(&mut *tx)
                    .await?;
            if !exists {
                return Err(Error::InvalidRecord("asset ID"));
            }
            let existing = sqlx::query("SELECT * FROM asset_license WHERE asset_id = ?")
                .bind(id.as_bytes().as_slice())
                .fetch_optional(&mut *tx)
                .await?
                .as_ref()
                .map(read_asset_license)
                .transpose()?
                .unwrap_or_default();

            let mut next = existing;
            update.apply_to(&mut next);
            if next.is_empty() {
                sqlx::query("DELETE FROM asset_license WHERE asset_id = ?")
                    .bind(id.as_bytes().as_slice())
                    .execute(&mut *tx)
                    .await?;
                next.updated_at_unix_ms = 0;
            } else {
                next.updated_at_unix_ms = now_ms;
                write_asset_license(&mut tx, id, &next).await?;
            }
            sync_fts_asset(&mut tx, id).await?;
            updated.push((id, next));
        }
        tx.commit().await?;
        Ok(updated)
    }

    /// List distinct non-empty license IDs currently used by non-trashed assets.
    pub async fn distinct_licenses(&mut self) -> Result<Vec<String>, Error> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT l.license_id
             FROM asset_license l
             LEFT JOIN asset_state s ON s.asset_id = l.asset_id
             WHERE COALESCE(s.trashed, 0) = 0 AND length(trim(l.license_id)) > 0
             ORDER BY LOWER(l.license_id), l.license_id",
        )
        .fetch_all(&mut self.db)
        .await?;
        Ok(rows)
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

    /// Create a new tag together with its optional color, parent, and aliases atomically.
    pub async fn create_tag_with_config(
        &mut self,
        name: &str,
        color: Option<&str>,
        parent: Option<&str>,
        aliases: &[String],
    ) -> Result<(), Error> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::EmptyTagName);
        }
        let color = color.map(str::trim).filter(|s| !s.is_empty());
        let parent = parent.map(str::trim).filter(|s| !s.is_empty());
        if parent == Some(name) {
            return Err(Error::InvalidRecord("tag cannot be its own parent"));
        }

        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let taken: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM library_tag WHERE name = ?)")
                .bind(name)
                .fetch_one(&mut *tx)
                .await?;
        if taken {
            return Err(Error::TagExists);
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
        }
        sqlx::query("INSERT INTO library_tag (name, color, parent) VALUES (?, ?, ?)")
            .bind(name)
            .bind(color)
            .bind(parent)
            .execute(&mut *tx)
            .await?;

        let mut seen = HashSet::new();
        for alias in aliases {
            let trimmed = alias.trim();
            if trimmed.is_empty() || !seen.insert(trimmed.to_ascii_lowercase()) {
                continue;
            }
            let conflict: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM tag_alias WHERE LOWER(alias) = LOWER(?))",
            )
            .bind(trimmed)
            .fetch_one(&mut *tx)
            .await?;
            if conflict {
                return Err(Error::TagExists);
            }
            sqlx::query("INSERT INTO tag_alias (alias, tag) VALUES (?, ?)")
                .bind(trimmed)
                .bind(name)
                .execute(&mut *tx)
                .await?;
        }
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
            // Renaming a tag changes the direct tag text embedded in semantic text vectors;
            // invalidate semantic text stage and stale text vectors for affected assets.
            sqlx::query(
                "DELETE FROM asset_stage_state
                 WHERE stage = ?
                   AND asset_id IN (SELECT asset_id FROM asset_tag WHERE tag = ?)",
            )
            .bind(STAGE_SEMANTIC_TEXT)
            .bind(new_name)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "DELETE FROM asset_embedding
                 WHERE modality = 'text'
                   AND asset_id IN (SELECT asset_id FROM asset_tag WHERE tag = ?)",
            )
            .bind(new_name)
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
            let conflict: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM tag_alias WHERE LOWER(alias) = LOWER(?))",
            )
            .bind(trimmed)
            .fetch_one(&mut *tx)
            .await?;
            if conflict {
                return Err(Error::TagExists);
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
        let conflict: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM tag_alias WHERE LOWER(alias) = LOWER(?))",
        )
        .bind(alias)
        .fetch_one(&mut *tx)
        .await?;
        if conflict {
            return Err(Error::TagExists);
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
        let normalized_rules = validate_and_normalize_rules(rules)?;
        let id = Uuid::new_v4();
        let rules_json = serde_json::to_string(&normalized_rules)
            .map_err(|_| Error::InvalidRecord("smart folder rules"))?;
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
            rules: normalized_rules,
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
        let normalized_rules = validate_and_normalize_rules(rules)?;
        let rules_json = serde_json::to_string(&normalized_rules)
            .map_err(|_| Error::InvalidRecord("smart folder rules"))?;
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

        // Exact duplicates: group readable files by current on-disk byte length first,
        // then verify actual current SHA-256 contents for size-matching candidates so edited
        // or unreadable files are never falsely reported as `ExactSha256`.
        let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
        for (idx, (asset, _)) in items.iter().enumerate() {
            if let Ok(meta) = std::fs::metadata(&asset.path)
                && meta.is_file()
            {
                by_size.entry(meta.len()).or_default().push(idx);
            }
        }

        let mut verified_sha: HashMap<usize, [u8; 32]> = HashMap::new();
        let mut by_sha: BTreeMap<[u8; 32], Vec<usize>> = BTreeMap::new();
        for indices in by_size.values() {
            if indices.len() < 2 {
                continue;
            }
            for &idx in indices {
                if let Some(digest) = hash_file_sha256(&items[idx].0.path) {
                    verified_sha.insert(idx, digest);
                    by_sha.entry(digest).or_default().push(idx);
                }
            }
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

        // Visual perceptual duplicates via Multi-Index Hashing (pigeonhole candidate index)
        // + exact Hamming check + secondary appearance check for low-information dHashes +
        // connected components via Disjoint Set Union.
        let hashed: Vec<(usize, u64)> = items
            .iter()
            .enumerate()
            .filter_map(|(idx, (_, ph))| ph.map(|h| (idx, h)))
            .collect();

        let n = hashed.len();
        if n >= 2 {
            let mut parent: Vec<usize> = (0..n).collect();
            let mut comp_max_dist: Vec<u32> = vec![0; n];
            let mut luma_cache: HashMap<usize, Option<[u8; 72]>> = HashMap::new();

            let mut consider_pair = |a: usize, b: usize| {
                let ha = hashed[a].1;
                let hb = hashed[b].1;
                let d = hamming_distance(ha, hb);
                if d > max_hamming {
                    return;
                }
                if is_low_info_dhash(ha) || is_low_info_dhash(hb) {
                    let idx_a = hashed[a].0;
                    let idx_b = hashed[b].0;
                    let grid_a = *luma_cache
                        .entry(idx_a)
                        .or_insert_with(|| load_asset_luma_grid(&items[idx_a].0));
                    let grid_b = *luma_cache
                        .entry(idx_b)
                        .or_insert_with(|| load_asset_luma_grid(&items[idx_b].0));
                    let Some((ga, gb)) = grid_a.zip(grid_b) else {
                        return;
                    };
                    if !luma_grids_match(&ga, &gb) {
                        return;
                    }
                }
                let ra = dsu_find(&mut parent, a);
                let rb = dsu_find(&mut parent, b);
                if ra != rb {
                    parent[rb] = ra;
                    comp_max_dist[ra] = comp_max_dist[ra].max(comp_max_dist[rb]).max(d);
                } else {
                    comp_max_dist[ra] = comp_max_dist[ra].max(d);
                }
            };

            if max_hamming == 0 {
                let mut exact_buckets: HashMap<u64, Vec<usize>> = HashMap::with_capacity(n);
                for (pos, &(_, h)) in hashed.iter().enumerate() {
                    exact_buckets.entry(h).or_default().push(pos);
                }
                for bucket in exact_buckets.values() {
                    if bucket.len() < 2 {
                        continue;
                    }
                    // For low-info hashes, compare every pair in bucket because appearance check
                    // may split the bucket into multiple visual components.
                    if is_low_info_dhash(hashed[bucket[0]].1) {
                        for x in 0..bucket.len() {
                            for y in (x + 1)..bucket.len() {
                                consider_pair(bucket[x], bucket[y]);
                            }
                        }
                    } else {
                        let first = bucket[0];
                        for &other in &bucket[1..] {
                            consider_pair(first, other);
                        }
                    }
                }
            } else if max_hamming <= 15 {
                // Pigeonhole multi-index hashing: splitting 64 bits into `T + 1` disjoint slices
                // guarantees any pair with Hamming distance `<= T` shares at least one slice.
                let blocks = (max_hamming as usize) + 1;
                let mut tables: Vec<HashMap<u64, Vec<usize>>> =
                    (0..blocks).map(|_| HashMap::new()).collect();
                for (pos, &(_, h)) in hashed.iter().enumerate() {
                    for (b, table) in tables.iter_mut().enumerate() {
                        let key = hash_block(h, b, blocks);
                        table.entry(key).or_default().push(pos);
                    }
                }
                let mut seen_candidates: Vec<usize> = Vec::new();
                let mut seen_stamp: Vec<usize> = vec![0; n];
                for (pos, &(_, h)) in hashed.iter().enumerate() {
                    let stamp = pos + 1;
                    seen_candidates.clear();
                    for (b, table) in tables.iter().enumerate() {
                        let key = hash_block(h, b, blocks);
                        if let Some(bucket) = table.get(&key) {
                            for &other in bucket {
                                if other > pos && seen_stamp[other] != stamp {
                                    seen_stamp[other] = stamp;
                                    seen_candidates.push(other);
                                }
                            }
                        }
                    }
                    for &other in &seen_candidates {
                        consider_pair(pos, other);
                    }
                }
            } else {
                for i in 0..n {
                    for j in (i + 1)..n {
                        consider_pair(i, j);
                    }
                }
            }

            let mut components: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
            for (pos, &(idx, _)) in hashed.iter().enumerate() {
                let root = dsu_find(&mut parent, pos);
                components.entry(root).or_default().push(idx);
            }
            for (root, mut component) in components {
                if component.len() < 2 {
                    continue;
                }
                // Skip if all members already belong to the exact same verified SHA-256 group.
                if let Some(&first_sha) = verified_sha.get(&component[0])
                    && component.iter().all(|&idx| {
                        verified_sha.get(&idx) == Some(&first_sha) && exact_members.contains(&idx)
                    })
                {
                    continue;
                }
                component.sort_unstable();
                groups.push(DuplicateGroup {
                    kind: DuplicateKind::VisualPerceptual {
                        max_distance: comp_max_dist[root],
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

            // Merge point and timed comments idempotently so repeating a metadata-only merge does
            // not create duplicate copies of comments already present on the kept asset.
            sqlx::query(
                "INSERT INTO asset_comment (asset_id, x, y, body, timestamp_ms)
                 SELECT ?1, src.x, src.y, src.body, src.timestamp_ms
                 FROM asset_comment src
                 WHERE src.asset_id = ?2
                   AND NOT EXISTS (
                       SELECT 1 FROM asset_comment dst
                       WHERE dst.asset_id = ?1
                         AND dst.x = src.x
                         AND dst.y = src.y
                         AND dst.body = src.body
                         AND dst.timestamp_ms IS src.timestamp_ms
                   )",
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
                let already_present = !n_trim.is_empty()
                    && (merged_notes.trim() == n_trim
                        || merged_notes.lines().any(|line| line.trim() == n_trim));
                if !n_trim.is_empty() && !already_present {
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
    provenance: &AssetProvenance,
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

    sqlx::query(
        "INSERT INTO asset_provenance (
             asset_id, has_c2pa, c2pa_status, c2pa_generator, c2pa_signer, c2pa_title,
             c2pa_assertions_json, is_ai_generated, ai_generator, ai_model, ai_prompt,
             ai_negative_prompt, ai_seed, ai_steps, ai_cfg_scale, ai_sampler,
             extracted_at_unix_ms
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(asset_id) DO UPDATE SET
             has_c2pa = excluded.has_c2pa,
             c2pa_status = excluded.c2pa_status,
             c2pa_generator = excluded.c2pa_generator,
             c2pa_signer = excluded.c2pa_signer,
             c2pa_title = excluded.c2pa_title,
             c2pa_assertions_json = excluded.c2pa_assertions_json,
             is_ai_generated = excluded.is_ai_generated,
             ai_generator = excluded.ai_generator,
             ai_model = excluded.ai_model,
             ai_prompt = excluded.ai_prompt,
             ai_negative_prompt = excluded.ai_negative_prompt,
             ai_seed = excluded.ai_seed,
             ai_steps = excluded.ai_steps,
             ai_cfg_scale = excluded.ai_cfg_scale,
             ai_sampler = excluded.ai_sampler,
             extracted_at_unix_ms = excluded.extracted_at_unix_ms",
    )
    .bind(id_bytes)
    .bind(i64::from(provenance.has_c2pa))
    .bind(provenance.c2pa_status.as_str())
    .bind(&provenance.c2pa_generator)
    .bind(&provenance.c2pa_signer)
    .bind(&provenance.c2pa_title)
    .bind(&provenance.c2pa_assertions_json)
    .bind(i64::from(provenance.is_ai_generated))
    .bind(&provenance.ai_generator)
    .bind(&provenance.ai_model)
    .bind(&provenance.ai_prompt)
    .bind(&provenance.ai_negative_prompt)
    .bind(&provenance.ai_seed)
    .bind(provenance.ai_steps.map(i64::from))
    .bind(provenance.ai_cfg_scale.map(f64::from))
    .bind(&provenance.ai_sampler)
    .bind(provenance.extracted_at_unix_ms)
    .execute(&mut *db)
    .await?;

    Ok(())
}

async fn write_asset_license(
    db: &mut SqliteConnection,
    id: Uuid,
    license: &AssetLicense,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO asset_license (
             asset_id, license_id, license_url, author_credit, rights_notes,
             commercial_use, updated_at_unix_ms
         ) VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(asset_id) DO UPDATE SET
             license_id = excluded.license_id,
             license_url = excluded.license_url,
             author_credit = excluded.author_credit,
             rights_notes = excluded.rights_notes,
             commercial_use = excluded.commercial_use,
             updated_at_unix_ms = excluded.updated_at_unix_ms",
    )
    .bind(id.as_bytes().as_slice())
    .bind(&license.license_id)
    .bind(&license.license_url)
    .bind(&license.author_credit)
    .bind(&license.rights_notes)
    .bind(license.commercial_use.map(i64::from))
    .bind(license.updated_at_unix_ms)
    .execute(&mut *db)
    .await?;
    Ok(())
}

pub(crate) fn read_asset_provenance(
    row: &sqlx::sqlite::SqliteRow,
) -> Result<AssetProvenance, Error> {
    let status_raw: String = row.try_get("c2pa_status")?;
    let ai_steps: Option<i64> = row.try_get("ai_steps")?;
    let ai_cfg_scale: Option<f64> = row.try_get("ai_cfg_scale")?;
    Ok(AssetProvenance {
        has_c2pa: row.try_get::<i64, _>("has_c2pa")? != 0,
        c2pa_status: C2paStatus::from_db(&status_raw),
        c2pa_generator: row.try_get("c2pa_generator")?,
        c2pa_signer: row.try_get("c2pa_signer")?,
        c2pa_title: row.try_get("c2pa_title")?,
        c2pa_assertions_json: row.try_get("c2pa_assertions_json")?,
        is_ai_generated: row.try_get::<i64, _>("is_ai_generated")? != 0,
        ai_generator: row.try_get("ai_generator")?,
        ai_model: row.try_get("ai_model")?,
        ai_prompt: row.try_get("ai_prompt")?,
        ai_negative_prompt: row.try_get("ai_negative_prompt")?,
        ai_seed: row.try_get("ai_seed")?,
        ai_steps: ai_steps.and_then(|v| u32::try_from(v).ok()),
        ai_cfg_scale: ai_cfg_scale.map(|v| v as f32),
        ai_sampler: row.try_get("ai_sampler")?,
        extracted_at_unix_ms: row.try_get("extracted_at_unix_ms")?,
    })
}

pub(crate) fn read_asset_license(row: &sqlx::sqlite::SqliteRow) -> Result<AssetLicense, Error> {
    let commercial: Option<i64> = row.try_get("commercial_use")?;
    Ok(AssetLicense {
        license_id: row.try_get("license_id")?,
        license_url: row.try_get("license_url")?,
        author_credit: row.try_get("author_credit")?,
        rights_notes: row.try_get("rights_notes")?,
        commercial_use: commercial.map(|v| v != 0),
        updated_at_unix_ms: row.try_get("updated_at_unix_ms")?,
    })
}

pub(crate) async fn sync_fts_asset(db: &mut SqliteConnection, id: Uuid) -> Result<(), Error> {
    sync_fts_asset_inner(db, id, true, true).await
}

async fn sync_fts_asset_inner(
    db: &mut SqliteConnection,
    id: Uuid,
    invalidate_semantic_text: bool,
    delete_existing: bool,
) -> Result<(), Error> {
    let id_hex = id.simple().to_string();
    let id_bytes = id.as_bytes().as_slice();
    if invalidate_semantic_text {
        // Updating OCR, native text, notes, tags, or display name invalidates ONLY the text
        // semantic stage and stale text-modality vectors so visual/audio embeddings stay intact.
        sqlx::query("DELETE FROM asset_stage_state WHERE asset_id = ? AND stage = ?")
            .bind(id_bytes)
            .bind(STAGE_SEMANTIC_TEXT)
            .execute(&mut *db)
            .await?;
        sqlx::query("DELETE FROM asset_embedding WHERE asset_id = ? AND modality = 'text'")
            .bind(id_bytes)
            .execute(&mut *db)
            .await?;
    }

    let Some((rowid, display_name)): Option<(i64, String)> =
        sqlx::query_as("SELECT rowid, display_name FROM asset WHERE id = ?")
            .bind(id_bytes)
            .fetch_optional(&mut *db)
            .await?
    else {
        if delete_existing {
            sqlx::query("DELETE FROM asset_fts WHERE asset_id = ?")
                .bind(&id_hex)
                .execute(&mut *db)
                .await?;
        }
        return Ok(());
    };

    if delete_existing {
        sqlx::query("DELETE FROM asset_fts WHERE rowid = ?")
            .bind(rowid)
            .execute(&mut *db)
            .await?;
    }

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

    let mut metadata_parts: Vec<String> = Vec::new();
    if let Some(row) = sqlx::query("SELECT * FROM asset_meta WHERE asset_id = ?")
        .bind(id_bytes)
        .fetch_optional(&mut *db)
        .await?
    {
        let meta_text = read_asset_meta(&row)?.searchable_metadata_text();
        if !meta_text.is_empty() {
            metadata_parts.push(meta_text);
        }
    }
    if let Some(row) = sqlx::query("SELECT * FROM asset_provenance WHERE asset_id = ?")
        .bind(id_bytes)
        .fetch_optional(&mut *db)
        .await?
    {
        let prov_text = read_asset_provenance(&row)?.searchable_text();
        if !prov_text.is_empty() {
            metadata_parts.push(prov_text);
        }
    }
    if let Some(row) = sqlx::query("SELECT * FROM asset_license WHERE asset_id = ?")
        .bind(id_bytes)
        .fetch_optional(&mut *db)
        .await?
    {
        let lic_text = read_asset_license(&row)?.searchable_text();
        if !lic_text.is_empty() {
            metadata_parts.push(lic_text);
        }
    }
    let metadata_text = metadata_parts.join(" ");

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
             rowid, asset_id, display_name, tags, notes, source_url, comments,
             metadata_text, native_text, ocr_text
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(rowid)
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

pub(crate) async fn delete_fts_asset_rowid(
    db: &mut SqliteConnection,
    rowid: i64,
) -> Result<(), Error> {
    sqlx::query("DELETE FROM asset_fts WHERE rowid = ?")
        .bind(rowid)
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
        sync_fts_asset_inner(db, id, false, false).await?;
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
        sync_fts_asset_inner(db, id, false, true).await?;
    }
    Ok(())
}

async fn load_smart_folder_rules_for_view(
    db: &mut SqliteConnection,
    view: &AssetView,
) -> Result<Option<Option<SmartFolderRules>>, Error> {
    if let AssetView::SmartFolder(sf_id) = view {
        let row =
            sqlx::query("SELECT id, name, icon, color, rules_json FROM smart_folder WHERE id = ?")
                .bind(sf_id.as_bytes().as_slice())
                .fetch_optional(&mut *db)
                .await?;
        match row {
            Some(row) => Ok(Some(Some(read_smart_folder(&row)?.rules))),
            None => Ok(None),
        }
    } else {
        Ok(Some(None))
    }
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
    let parsed = parse_search_query(needle);
    query_assets_with_parsed_and_rules(
        db,
        managed_root,
        view,
        &parsed,
        needle,
        tag,
        include_subcategories,
        explicit_rules,
    )
    .await
}

/// Unified evaluator accepting a pre-parsed query (used by semantic/hybrid search so positive
/// text terms can be cleared while keeping inline and explicit structured filters independent).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn query_assets_with_parsed_and_rules(
    db: &mut SqliteConnection,
    managed_root: Option<&Path>,
    view: AssetView,
    parsed: &ParsedQuery,
    raw_needle: &str,
    tag: Option<&str>,
    include_subcategories: bool,
    explicit_rules: Option<&SmartFolderRules>,
) -> Result<Vec<(Asset, AssetState)>, Error> {
    let Some(loaded_rules) = load_smart_folder_rules_for_view(db, &view).await? else {
        return Ok(Vec::new());
    };

    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT asset.*, COALESCE(asset_state.favorite, 0) AS favorite,
                COALESCE(asset_state.trashed, 0) AS trashed
         FROM asset
         LEFT JOIN asset_state ON asset_state.asset_id = asset.id
         LEFT JOIN asset_details ON asset_details.asset_id = asset.id
         LEFT JOIN asset_meta ON asset_meta.asset_id = asset.id
         WHERE COALESCE(asset_state.trashed, 0) = ",
    );
    push_filtered_where_clause(
        &mut query,
        &view,
        parsed,
        raw_needle,
        tag,
        include_subcategories,
        loaded_rules.as_ref(),
        explicit_rules,
    );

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

/// Count assets matching view + needle + smart folder / explicit rules without sorting or decoding rows.
pub(crate) async fn count_assets_with_rules(
    db: &mut SqliteConnection,
    view: AssetView,
    needle: &str,
    tag: Option<&str>,
    include_subcategories: bool,
    explicit_rules: Option<&SmartFolderRules>,
) -> Result<u64, Error> {
    let Some(loaded_rules) = load_smart_folder_rules_for_view(db, &view).await? else {
        return Ok(0);
    };
    let parsed = parse_search_query(needle);

    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT COUNT(*)
         FROM asset
         LEFT JOIN asset_state ON asset_state.asset_id = asset.id
         LEFT JOIN asset_details ON asset_details.asset_id = asset.id
         LEFT JOIN asset_meta ON asset_meta.asset_id = asset.id
         WHERE COALESCE(asset_state.trashed, 0) = ",
    );
    push_filtered_where_clause(
        &mut query,
        &view,
        &parsed,
        needle,
        tag,
        include_subcategories,
        loaded_rules.as_ref(),
        explicit_rules,
    );

    let count: i64 = query.build_query_scalar().fetch_one(&mut *db).await?;
    Ok(count.max(0) as u64)
}

#[allow(clippy::too_many_arguments)]
fn push_filtered_where_clause(
    query: &mut sqlx::QueryBuilder<sqlx::Sqlite>,
    view: &AssetView,
    parsed: &ParsedQuery,
    raw_needle: &str,
    tag: Option<&str>,
    include_subcategories: bool,
    loaded_rules: Option<&SmartFolderRules>,
    explicit_rules: Option<&SmartFolderRules>,
) {
    query.push_bind(*view == AssetView::Trash);

    // Apply parsed user needle query (FTS5 + substring fallback for exact compatibility).
    apply_parsed_query(query, parsed, raw_needle);

    // Apply view constraints
    match view {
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
            push_tag_hierarchy_filter(query, tag_name, true);
        }
        AssetView::SmartFolder(_) | AssetView::All | AssetView::Random | AssetView::Trash => {}
    }

    if let Some(tag_name) = tag {
        push_tag_hierarchy_filter(query, tag_name, true);
    }

    // Apply saved SmartFolder rules and interactive explicit rules independently (conjunction)
    // so an interactive browse filter (e.g. Portrait) narrows or yields empty against a saved
    // rule (e.g. Landscape) instead of overwriting it.
    if let Some(r) = loaded_rules {
        push_smart_folder_rules(query, r);
    }
    if let Some(r) = explicit_rules {
        push_smart_folder_rules(query, r);
    }
}

fn push_smart_folder_rules(query: &mut sqlx::QueryBuilder<sqlx::Sqlite>, r: &SmartFolderRules) {
    if !r.query.trim().is_empty() {
        let rules_parsed = parse_search_query(&r.query);
        apply_parsed_query(query, &rules_parsed, &r.query);
    }
    for t in &r.include_tags {
        push_tag_hierarchy_filter(query, t, true);
    }
    for t in &r.exclude_tags {
        push_tag_hierarchy_filter(query, t, false);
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
        push_color_filter(query, cf);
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
        query.push(" AND NOT EXISTS (SELECT 1 FROM asset_tag WHERE asset_tag.asset_id = asset.id)");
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
        push_has_text_filter(query, has_text);
    }
    if let Some(orient) = r.orientation {
        push_orientation_filter(query, orient);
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
    if let Some(has_c2pa) = r.has_c2pa {
        push_has_c2pa_filter(query, has_c2pa);
    }
    if let Some(is_ai) = r.is_ai_generated {
        push_is_ai_generated_filter(query, is_ai);
    }
    let lic = r.license.trim();
    if !lic.is_empty() {
        push_license_filter(query, lic);
    }
}

fn push_literal_term_predicate(
    query: &mut sqlx::QueryBuilder<sqlx::Sqlite>,
    term: &str,
    positive: bool,
) {
    let owned = term.to_owned();
    if positive {
        query.push(" AND (");
    } else {
        query.push(" AND NOT (");
    }
    query
        .push("instr(asset.display_name, ")
        .push_bind(owned.clone())
        .push(") > 0 OR EXISTS (SELECT 1 FROM asset_tag WHERE asset_tag.asset_id = asset.id AND instr(asset_tag.tag, ")
        .push_bind(owned)
        .push(") > 0))");
}

fn apply_parsed_query(
    query: &mut sqlx::QueryBuilder<sqlx::Sqlite>,
    parsed: &ParsedQuery,
    raw_needle: &str,
) {
    if parsed.is_empty() && raw_needle.trim().is_empty() {
        return;
    }

    let fts_match = parsed.fts_match_expr();
    let literal_includes = parsed.literal_include_terms();

    if let Some(fts_expr) = fts_match {
        // Uncorrelated IN subquery so SQLite evaluates each FTS5 MATCH once per search.
        query.push(" AND (asset.rowid IN (SELECT rowid FROM asset_fts WHERE asset_fts MATCH ");
        query.push_bind(fts_expr);
        query.push(")");
        // Substring fallback on display_name/tag when user types a single mid-word substring.
        if parsed.include_terms.len() == 1
            && literal_includes.is_empty()
            && !parsed.has_structured_filters()
        {
            let term = parsed.include_terms[0].clone();
            query
                .push(" OR instr(LOWER(asset.display_name), LOWER(")
                .push_bind(term.clone())
                .push(")) > 0 OR EXISTS (SELECT 1 FROM asset_tag WHERE asset_tag.asset_id = asset.id AND instr(LOWER(asset_tag.tag), LOWER(")
                .push_bind(term)
                .push(")) > 0)");
        }
        query.push(")");
    } else if literal_includes.is_empty()
        && !raw_needle.trim().is_empty()
        && !parsed.has_structured_filters()
    {
        // Pure punctuation / non-FTS fallback (case-sensitive literal match).
        push_literal_term_predicate(query, raw_needle.trim(), true);
    }

    for term in literal_includes {
        push_literal_term_predicate(query, term, true);
    }

    if let Some(exclude_expr) = parsed.fts_exclude_expr() {
        query
            .push(" AND asset.rowid NOT IN (SELECT rowid FROM asset_fts WHERE asset_fts MATCH ")
            .push_bind(exclude_expr)
            .push(")");
    }

    for term in parsed.literal_exclude_terms() {
        push_literal_term_predicate(query, term, false);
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
    if !parsed.extensions.is_empty() {
        query.push(" AND (");
        for (idx, ext) in parsed.extensions.iter().enumerate() {
            if idx > 0 {
                query.push(" OR ");
            }
            let escaped = ext
                .to_ascii_lowercase()
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            query
                .push("LOWER(asset.display_name) LIKE ")
                .push_bind(format!("%.{escaped}"))
                .push(" ESCAPE '\\'");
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
    if let Some(has_c2pa) = parsed.has_c2pa {
        push_has_c2pa_filter(query, has_c2pa);
    }
    if let Some(is_ai) = parsed.is_ai_generated {
        push_is_ai_generated_filter(query, is_ai);
    }
    if let Some(ref lic) = parsed.license {
        push_license_filter(query, lic);
    }
}

fn push_has_c2pa_filter(query: &mut sqlx::QueryBuilder<sqlx::Sqlite>, has_c2pa: bool) {
    if has_c2pa {
        query.push(
            " AND EXISTS (SELECT 1 FROM asset_provenance p
                          WHERE p.asset_id = asset.id AND p.has_c2pa = 1)",
        );
    } else {
        query.push(
            " AND NOT EXISTS (SELECT 1 FROM asset_provenance p
                              WHERE p.asset_id = asset.id AND p.has_c2pa = 1)",
        );
    }
}

fn push_is_ai_generated_filter(query: &mut sqlx::QueryBuilder<sqlx::Sqlite>, is_ai: bool) {
    if is_ai {
        query.push(
            " AND EXISTS (SELECT 1 FROM asset_provenance p
                          WHERE p.asset_id = asset.id AND p.is_ai_generated = 1)",
        );
    } else {
        query.push(
            " AND NOT EXISTS (SELECT 1 FROM asset_provenance p
                              WHERE p.asset_id = asset.id AND p.is_ai_generated = 1)",
        );
    }
}

fn push_license_filter(query: &mut sqlx::QueryBuilder<sqlx::Sqlite>, license: &str) {
    let trimmed = license.trim();
    if trimmed.is_empty() {
        return;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "any" || lower == "*" {
        query.push(
            " AND EXISTS (SELECT 1 FROM asset_license l
                          WHERE l.asset_id = asset.id AND length(trim(l.license_id)) > 0)",
        );
    } else if lower == "none" || lower == "unspecified" {
        query.push(
            " AND NOT EXISTS (SELECT 1 FROM asset_license l
                              WHERE l.asset_id = asset.id AND length(trim(l.license_id)) > 0)",
        );
    } else {
        query
            .push(
                " AND EXISTS (SELECT 1 FROM asset_license l
                              WHERE l.asset_id = asset.id AND LOWER(l.license_id) = LOWER(",
            )
            .push_bind(trimmed.to_owned())
            .push("))");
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
    let tol = if filter.tolerance.is_finite() && filter.tolerance > 0.0 {
        filter.tolerance.clamp(0.01, 1.0)
    } else {
        crate::search::DEFAULT_COLOR_TOLERANCE
    };
    let max_dist_sq = f64::from(tol) * f64::from(tol);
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

fn validate_and_normalize_rules(rules: &SmartFolderRules) -> Result<SmartFolderRules, Error> {
    let mut normalized = rules.clone();
    let mut colors = Vec::with_capacity(rules.colors.len());
    for cf in &rules.colors {
        let valid = ColorFilter::from_hex(&cf.hex, cf.tolerance)
            .ok_or(Error::InvalidRecord("smart folder color filter"))?;
        colors.push(valid);
    }
    normalized.colors = colors;
    Ok(normalized)
}

fn hash_file_sha256(path: &Path) -> Option<[u8; 32]> {
    let mut file = local_file::open_read(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Some(digest)
}

fn dsu_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

/// Extract the `block`-th disjoint bit slice of a 64-bit hash partitioned into `blocks` slices.
#[inline]
fn hash_block(hash: u64, block: usize, blocks: usize) -> u64 {
    let start = (block * 64) / blocks;
    let end = ((block + 1) * 64) / blocks;
    let width = end - start;
    let mask = if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    };
    (hash >> start) & mask
}

fn load_asset_luma_grid(asset: &Asset) -> Option<[u8; 72]> {
    let codec = asset
        .format
        .codec()
        .filter(|c| c.is_enabled() && c.caps().read)?;
    let mut file = local_file::open_read(&asset.path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 32 * 1024 * 1024 {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.read_to_end(&mut bytes).ok()?;
    let opts = craft::image_codecs::DecodeOptions {
        limits: craft::image_codecs::Limits {
            max_width: 16_384,
            max_height: 16_384,
            max_pixels: 64_000_000,
            max_alloc: 128 * 1024 * 1024,
        },
        ..Default::default()
    };
    let image = craft::image_codecs::decode_as_with(codec, &bytes, &opts).ok()?;
    let rgba = image.to_rgba8();
    compute_luma_grid_rgba(image.width(), image.height(), &rgba)
}
