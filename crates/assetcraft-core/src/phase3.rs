use crate::phase1::{file_fingerprint, write_stage_state};
use crate::search::{SearchMode, SmartFolderRules, parse_search_query};
use crate::semantic::{
    AudioPcmProvider, BUILTIN_TAG_VOCABULARY, CoreVisualFrameProvider, EmbeddingModality,
    InMemoryVectorIndex, NoopAudioProvider, QuantizedEmbedding, STAGE_SEMANTIC_AUDIO,
    STAGE_SEMANTIC_TEXT, STAGE_SEMANTIC_VISUAL, SemanticEngine, SemanticError, SemanticThresholds,
    StoredEmbedding, VisualFrameProvider, chunk_text_segments, cosine_similarity_f32_i8,
    is_rich_visual_format, is_visual_embedding_eligible, l2_normalize,
};
use crate::{Asset, AssetState, Catalog, Error, read_asset, read_id};
use chrono::Utc;
use sqlx::{Connection, Row};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const RRF_K: f32 = 60.0;
const RRF_WEIGHT_FTS: f32 = 1.25;
const RRF_WEIGHT_VISUAL: f32 = 1.0;
const RRF_WEIGHT_TEXT: f32 = 0.85;
const RRF_WEIGHT_AUDIO: f32 = 0.90;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SemanticEmbedReport {
    pub visual_embedded: usize,
    pub text_embedded: usize,
    pub audio_embedded: usize,
    pub reused_by_hash: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticStats {
    pub model_id: String,
    pub visual_count: u64,
    pub text_count: u64,
    pub audio_count: u64,
    pub pending_assets: u64,
}

#[derive(Debug, Clone)]
pub struct SimilarAssetMatch {
    pub asset: Asset,
    pub state: AssetState,
    pub score: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TagSuggestion {
    pub tag: String,
    pub score: f32,
    pub is_library_tag: bool,
}

#[derive(Debug, Clone)]
pub struct PrecomputedTagVector {
    pub tag: String,
    pub is_library_tag: bool,
    pub vector_unit: Vec<f32>,
}

impl Catalog {
    /// Return counts of stored visual/text/audio embeddings and pending assets for `model_id`
    /// using core-only format eligibility.
    pub async fn semantic_stats(&mut self, model_id: &str) -> Result<SemanticStats, Error> {
        self.semantic_stats_with_capabilities(model_id, false, false)
            .await
    }

    /// Return counts of stored visual/text/audio embeddings and pending assets for `model_id`,
    /// taking into account whether rich visual previews (SVG/video/3D/PSD/etc.) and/or audio
    /// encoding are enabled in the caller's environment.
    pub async fn semantic_stats_with_capabilities(
        &mut self,
        model_id: &str,
        rich_visual: bool,
        audio_enabled: bool,
    ) -> Result<SemanticStats, Error> {
        let visual_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT e.asset_id)
             FROM asset_embedding e
             LEFT JOIN asset_state s ON s.asset_id = e.asset_id
             WHERE e.model_id = ? AND e.modality = 'visual' AND COALESCE(s.trashed, 0) = 0",
        )
        .bind(model_id)
        .fetch_one(&mut self.db)
        .await?;

        let text_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT e.asset_id)
             FROM asset_embedding e
             LEFT JOIN asset_state s ON s.asset_id = e.asset_id
             WHERE e.model_id = ? AND e.modality = 'text' AND COALESCE(s.trashed, 0) = 0",
        )
        .bind(model_id)
        .fetch_one(&mut self.db)
        .await?;

        let audio_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT e.asset_id)
             FROM asset_embedding e
             LEFT JOIN asset_state s ON s.asset_id = e.asset_id
             WHERE e.model_id = ? AND e.modality = 'audio' AND COALESCE(s.trashed, 0) = 0",
        )
        .bind(model_id)
        .fetch_one(&mut self.db)
        .await?;

        let pending_assets = self
            .semantic_pending_count_with_capabilities(model_id, rich_visual, audio_enabled)
            .await?;
        Ok(SemanticStats {
            model_id: model_id.to_owned(),
            visual_count: visual_count.max(0) as u64,
            text_count: text_count.max(0) as u64,
            audio_count: audio_count.max(0) as u64,
            pending_assets,
        })
    }

    /// Count non-trashed assets that still need visual or text semantic indexing for `model_id`
    /// using core-only format eligibility.
    pub async fn semantic_pending_count(&mut self, model_id: &str) -> Result<u64, Error> {
        self.semantic_pending_count_with_capabilities(model_id, false, false)
            .await
    }

    /// Count non-trashed assets that still need visual, text, or audio semantic indexing.
    pub async fn semantic_pending_count_with_capabilities(
        &mut self,
        model_id: &str,
        rich_visual: bool,
        audio_enabled: bool,
    ) -> Result<u64, Error> {
        let rows = sqlx::query(
            "SELECT a.format,
                    (sv.asset_id IS NOT NULL AND sv.engine = ?) AS has_visual,
                    (st.asset_id IS NOT NULL AND st.engine = ?) AS has_text,
                    (sa.asset_id IS NOT NULL AND sa.engine = ?) AS has_audio
             FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_stage_state sv ON sv.asset_id = a.id AND sv.stage = ?
             LEFT JOIN asset_stage_state st ON st.asset_id = a.id AND st.stage = ?
             LEFT JOIN asset_stage_state sa ON sa.asset_id = a.id AND sa.stage = ?
             WHERE COALESCE(s.trashed, 0) = 0",
        )
        .bind(model_id)
        .bind(model_id)
        .bind(model_id)
        .bind(STAGE_SEMANTIC_VISUAL)
        .bind(STAGE_SEMANTIC_TEXT)
        .bind(STAGE_SEMANTIC_AUDIO)
        .fetch_all(&mut self.db)
        .await?;

        let mut pending = 0u64;
        for row in rows {
            let format_str: String = row.try_get("format")?;
            let has_visual = row.try_get::<i64, _>("has_visual")? != 0;
            let has_text = row.try_get::<i64, _>("has_text")? != 0;
            let has_audio = row.try_get::<i64, _>("has_audio")? != 0;
            let format = crate::Format::from_id(&format_str);
            let visual_eligible = format
                .map(|fmt| {
                    if rich_visual {
                        is_rich_visual_format(fmt)
                    } else {
                        is_visual_embedding_eligible(fmt)
                    }
                })
                .unwrap_or(false);
            let audio_eligible = audio_enabled && format.map(|fmt| fmt.is_audio()).unwrap_or(false);
            if (visual_eligible && !has_visual) || !has_text || (audio_eligible && !has_audio) {
                pending += 1;
            }
        }
        Ok(pending)
    }

    /// Compute and store visual and/or text embeddings for a single asset using core decoders.
    /// Reuses an existing visual embedding when another asset shares the exact SHA-256 content hash.
    pub async fn embed_asset(
        &mut self,
        id: Uuid,
        engine: &dyn SemanticEngine,
    ) -> Result<SemanticEmbedReport, Error> {
        self.embed_asset_with_providers(id, engine, &CoreVisualFrameProvider, &NoopAudioProvider)
            .await
    }

    /// Compute and store multimodal (visual, chunked text, and optional audio) embeddings for a
    /// single asset using custom visual frame and audio PCM providers.
    pub async fn embed_asset_with_providers(
        &mut self,
        id: Uuid,
        engine: &dyn SemanticEngine,
        visual_provider: &dyn VisualFrameProvider,
        audio_provider: &dyn AudioPcmProvider,
    ) -> Result<SemanticEmbedReport, Error> {
        let row = sqlx::query(
            "SELECT a.*,
                    COALESCE(d.notes, '') AS notes,
                    COALESCE(t.native_text, '') AS native_text,
                    COALESCE(t.ocr_text, '') AS ocr_text,
                    (sv.asset_id IS NOT NULL AND sv.engine = ?) AS has_visual,
                    (st.asset_id IS NOT NULL AND st.engine = ?) AS has_text,
                    (sa.asset_id IS NOT NULL AND sa.engine = ?) AS has_audio
             FROM asset a
             LEFT JOIN asset_details d ON d.asset_id = a.id
             LEFT JOIN asset_text t ON t.asset_id = a.id
             LEFT JOIN asset_stage_state sv ON sv.asset_id = a.id AND sv.stage = ?
             LEFT JOIN asset_stage_state st ON st.asset_id = a.id AND st.stage = ?
             LEFT JOIN asset_stage_state sa ON sa.asset_id = a.id AND sa.stage = ?
             WHERE a.id = ?",
        )
        .bind(engine.model_id())
        .bind(engine.model_id())
        .bind(engine.model_id())
        .bind(STAGE_SEMANTIC_VISUAL)
        .bind(STAGE_SEMANTIC_TEXT)
        .bind(STAGE_SEMANTIC_AUDIO)
        .bind(id.as_bytes().as_slice())
        .fetch_optional(&mut self.db)
        .await?;

        let Some(row) = row else {
            return Ok(SemanticEmbedReport {
                skipped: 1,
                ..Default::default()
            });
        };

        let asset = read_asset(&row, self.managed_root.as_deref())?;
        let notes: String = row.try_get("notes")?;
        let native_text: String = row.try_get("native_text")?;
        let ocr_text: String = row.try_get("ocr_text")?;
        let has_visual = row.try_get::<i64, _>("has_visual")? != 0;
        let has_text = row.try_get::<i64, _>("has_text")? != 0;
        let has_audio = row.try_get::<i64, _>("has_audio")? != 0;

        let tags: Vec<String> = sqlx::query_scalar(
            "SELECT tag FROM asset_tag WHERE asset_id = ? ORDER BY tag COLLATE NOCASE",
        )
        .bind(id.as_bytes().as_slice())
        .fetch_all(&mut self.db)
        .await?;

        let fingerprint = file_fingerprint(&asset.path);
        let now_ms = Utc::now().timestamp_millis();
        let model_id = engine.model_id();
        let mut report = SemanticEmbedReport::default();

        // 1) Visual embedding(s) (raster, PDF, SVG, video keyframes, 3D, PSD/XCF/RAW, CAD, Lottie).
        let mut visual_segments: Vec<(i64, String, QuantizedEmbedding)> = Vec::new();
        let mut mark_visual_stage = false;
        if visual_provider.supports_format(asset.format) && !has_visual {
            let cached = self
                .find_cached_embeddings_by_sha256(
                    model_id,
                    EmbeddingModality::Visual,
                    &asset.sha256_at_import,
                )
                .await?;
            if !cached.is_empty() {
                visual_segments = cached;
                mark_visual_stage = true;
                report.visual_embedded += 1;
                report.reused_by_hash += 1;
            } else {
                match visual_provider.extract_frames(&asset.path, asset.format) {
                    Ok(frames) if !frames.is_empty() => {
                        let vecs: Vec<Option<Vec<f32>>> = if frames.len() > 1 {
                            let refs: Vec<(&[u8], u32, u32)> = frames
                                .iter()
                                .map(|f| (f.rgb.as_slice(), f.width, f.height))
                                .collect();
                            match engine.embed_rgb8_batch(&refs) {
                                Ok(list) if list.len() == frames.len() => {
                                    list.into_iter().map(Some).collect()
                                }
                                _ => frames
                                    .iter()
                                    .map(|f| engine.embed_rgb8(&f.rgb, f.width, f.height).ok())
                                    .collect(),
                            }
                        } else {
                            vec![
                                engine
                                    .embed_rgb8(&frames[0].rgb, frames[0].width, frames[0].height)
                                    .ok(),
                            ]
                        };
                        for (idx, (frame, maybe_vec)) in frames.into_iter().zip(vecs).enumerate() {
                            if let Some(vec) = maybe_vec
                                && !vec.is_empty()
                            {
                                visual_segments.push((
                                    idx as i64,
                                    frame.segment_ref,
                                    QuantizedEmbedding::from_f32(&vec),
                                ));
                            }
                        }
                        mark_visual_stage = true;
                        if visual_segments.is_empty() {
                            report.skipped += 1;
                        } else {
                            report.visual_embedded += 1;
                        }
                    }
                    Ok(_) | Err(_) => {
                        // Mark stage done so permanently undecodable/corrupt files
                        // do not spin forever in background indexing.
                        mark_visual_stage = true;
                        report.skipped += 1;
                    }
                }
            }
        }

        // 2) Text embedding(s) with multi-segment overlapping chunking for long documents.
        let mut text_segments: Vec<(i64, String, QuantizedEmbedding)> = Vec::new();
        let mut mark_text_stage = false;
        if !has_text {
            let body = compose_asset_text_body(&tags, &notes, &native_text, &ocr_text);
            let (max_chars, overlap_chars, max_segments) = if engine.supports_long_text() {
                (2_400, 200, 8)
            } else {
                (240, 40, 4)
            };
            let chunks = if body.is_empty() {
                if !asset.display_name.trim().is_empty() {
                    vec![String::new()]
                } else {
                    Vec::new()
                }
            } else {
                chunk_text_segments(&body, max_chars, overlap_chars, max_segments)
            };
            if chunks.is_empty() {
                mark_text_stage = true;
            } else {
                let total_chunks = chunks.len();
                let vecs: Vec<Option<Vec<f32>>> = if total_chunks > 1 {
                    let docs: Vec<(&str, &str)> = chunks
                        .iter()
                        .map(|c| (asset.display_name.as_str(), c.as_str()))
                        .collect();
                    match engine.embed_text_documents_batch(&docs) {
                        Ok(list) if list.len() == total_chunks => {
                            list.into_iter().map(Some).collect()
                        }
                        _ => chunks
                            .iter()
                            .map(|c| engine.embed_text_document(&asset.display_name, c).ok())
                            .collect(),
                    }
                } else {
                    vec![
                        engine
                            .embed_text_document(&asset.display_name, &chunks[0])
                            .ok(),
                    ]
                };
                for (idx, maybe_vec) in vecs.into_iter().enumerate() {
                    if let Some(vec) = maybe_vec
                        && !vec.is_empty()
                    {
                        let seg_ref = if total_chunks > 1 {
                            format!("chunk-{}/{}", idx + 1, total_chunks)
                        } else {
                            String::new()
                        };
                        text_segments.push((
                            idx as i64,
                            seg_ref,
                            QuantizedEmbedding::from_f32(&vec),
                        ));
                    }
                }
                mark_text_stage = true;
                if text_segments.is_empty() {
                    report.skipped += 1;
                } else {
                    report.text_embedded += 1;
                }
            }
        }

        // 3) Optional audio embedding(s) when supported by both engine and provider.
        let mut audio_segments: Vec<(i64, String, QuantizedEmbedding)> = Vec::new();
        let mut mark_audio_stage = false;
        if engine.supports_audio() && audio_provider.supports_format(asset.format) && !has_audio {
            let cached = self
                .find_cached_embeddings_by_sha256(
                    model_id,
                    EmbeddingModality::Audio,
                    &asset.sha256_at_import,
                )
                .await?;
            if !cached.is_empty() {
                audio_segments = cached;
                mark_audio_stage = true;
                report.audio_embedded += 1;
                report.reused_by_hash += 1;
            } else {
                match audio_provider.extract_audio(&asset.path, asset.format) {
                    Ok(segments) if !segments.is_empty() => {
                        for (idx, seg) in segments.into_iter().enumerate() {
                            if let Ok(vec) = engine.embed_audio_pcm16k(&seg.pcm_16k_mono)
                                && !vec.is_empty()
                            {
                                audio_segments.push((
                                    idx as i64,
                                    seg.segment_ref,
                                    QuantizedEmbedding::from_f32(&vec),
                                ));
                            }
                        }
                        mark_audio_stage = true;
                        if audio_segments.is_empty() {
                            report.skipped += 1;
                        } else {
                            report.audio_embedded += 1;
                        }
                    }
                    Ok(_) | Err(_) => {
                        mark_audio_stage = true;
                        report.skipped += 1;
                    }
                }
            }
        }

        if !mark_visual_stage && !mark_text_stage && !mark_audio_stage {
            return Ok(report);
        }

        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        if mark_visual_stage {
            let count = visual_segments.len() as i64;
            for (seg_idx, seg_ref, q) in &visual_segments {
                upsert_embedding(
                    &mut tx,
                    id,
                    EmbeddingModality::Visual,
                    *seg_idx,
                    seg_ref,
                    model_id,
                    q,
                    Some(&asset.sha256_at_import),
                    now_ms,
                )
                .await?;
            }
            prune_tail_embeddings(&mut tx, id, EmbeddingModality::Visual, model_id, count).await?;
            write_stage_state(
                &mut tx,
                id,
                STAGE_SEMANTIC_VISUAL,
                fingerprint,
                model_id,
                now_ms,
            )
            .await?;
        }

        if mark_text_stage {
            let count = text_segments.len() as i64;
            for (seg_idx, seg_ref, q) in &text_segments {
                upsert_embedding(
                    &mut tx,
                    id,
                    EmbeddingModality::Text,
                    *seg_idx,
                    seg_ref,
                    model_id,
                    q,
                    None,
                    now_ms,
                )
                .await?;
            }
            prune_tail_embeddings(&mut tx, id, EmbeddingModality::Text, model_id, count).await?;
            write_stage_state(
                &mut tx,
                id,
                STAGE_SEMANTIC_TEXT,
                fingerprint,
                model_id,
                now_ms,
            )
            .await?;
        }

        if mark_audio_stage {
            let count = audio_segments.len() as i64;
            for (seg_idx, seg_ref, q) in &audio_segments {
                upsert_embedding(
                    &mut tx,
                    id,
                    EmbeddingModality::Audio,
                    *seg_idx,
                    seg_ref,
                    model_id,
                    q,
                    Some(&asset.sha256_at_import),
                    now_ms,
                )
                .await?;
            }
            prune_tail_embeddings(&mut tx, id, EmbeddingModality::Audio, model_id, count).await?;
            write_stage_state(
                &mut tx,
                id,
                STAGE_SEMANTIC_AUDIO,
                fingerprint,
                model_id,
                now_ms,
            )
            .await?;
        }
        tx.commit().await?;

        Ok(report)
    }

    /// Incrementally compute semantic embeddings for up to `limit` pending non-trashed assets
    /// using core decoders. Returns the number of assets processed.
    pub async fn embed_unindexed(
        &mut self,
        engine: &dyn SemanticEngine,
        limit: usize,
    ) -> Result<usize, Error> {
        self.embed_unindexed_with_providers(
            engine,
            &CoreVisualFrameProvider,
            &NoopAudioProvider,
            limit,
        )
        .await
    }

    /// Incrementally compute multimodal semantic embeddings for up to `limit` pending non-trashed
    /// assets using custom visual frame and audio PCM providers.
    pub async fn embed_unindexed_with_providers(
        &mut self,
        engine: &dyn SemanticEngine,
        visual_provider: &dyn VisualFrameProvider,
        audio_provider: &dyn AudioPcmProvider,
        limit: usize,
    ) -> Result<usize, Error> {
        if limit == 0 {
            return Ok(0);
        }
        let model_id = engine.model_id();
        let audio_enabled = engine.supports_audio();
        let rows = sqlx::query(
            "SELECT a.id, a.format,
                    (sv.asset_id IS NOT NULL AND sv.engine = ?) AS has_visual,
                    (st.asset_id IS NOT NULL AND st.engine = ?) AS has_text,
                    (sa.asset_id IS NOT NULL AND sa.engine = ?) AS has_audio
             FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_stage_state sv ON sv.asset_id = a.id AND sv.stage = ?
             LEFT JOIN asset_stage_state st ON st.asset_id = a.id AND st.stage = ?
             LEFT JOIN asset_stage_state sa ON sa.asset_id = a.id AND sa.stage = ?
             WHERE COALESCE(s.trashed, 0) = 0
             ORDER BY a.imported_at_unix_ms DESC, a.display_name ASC",
        )
        .bind(model_id)
        .bind(model_id)
        .bind(model_id)
        .bind(STAGE_SEMANTIC_VISUAL)
        .bind(STAGE_SEMANTIC_TEXT)
        .bind(STAGE_SEMANTIC_AUDIO)
        .fetch_all(&mut self.db)
        .await?;

        let mut targets = Vec::new();
        for row in rows {
            if targets.len() >= limit {
                break;
            }
            let format_str: String = row.try_get("format")?;
            let has_visual = row.try_get::<i64, _>("has_visual")? != 0;
            let has_text = row.try_get::<i64, _>("has_text")? != 0;
            let has_audio = row.try_get::<i64, _>("has_audio")? != 0;
            let format = crate::Format::from_id(&format_str);
            let visual_needed = format
                .map(|fmt| visual_provider.supports_format(fmt))
                .unwrap_or(false)
                && !has_visual;
            let audio_needed = audio_enabled
                && format
                    .map(|fmt| audio_provider.supports_format(fmt))
                    .unwrap_or(false)
                && !has_audio;
            if visual_needed || !has_text || audio_needed {
                targets.push(read_id(&row)?);
            }
        }

        let mut processed = 0usize;
        let batch_size = engine.preferred_visual_batch_size().max(1);
        if batch_size > 1 && targets.len() > 1 {
            for chunk in targets.chunks(batch_size) {
                processed += self
                    .embed_asset_batch_with_providers(
                        chunk,
                        engine,
                        visual_provider,
                        audio_provider,
                    )
                    .await?;
            }
        } else {
            for id in targets {
                let _ = self
                    .embed_asset_with_providers(id, engine, visual_provider, audio_provider)
                    .await?;
                processed += 1;
            }
        }
        Ok(processed)
    }

    /// Compute and persist multimodal embeddings for a small batch of assets in a single GPU
    /// forward pass (visual + text) and a single SQLite transaction, preserving identical
    /// behavior for both `Linked` and `Managed` libraries.
    async fn embed_asset_batch_with_providers(
        &mut self,
        ids: &[Uuid],
        engine: &dyn SemanticEngine,
        visual_provider: &dyn VisualFrameProvider,
        audio_provider: &dyn AudioPcmProvider,
    ) -> Result<usize, Error> {
        struct PendingBatchAsset {
            id: Uuid,
            sha256: [u8; 32],
            display_name: String,
            fingerprint: Option<(i64, i64)>,
            visual_segments: Vec<(i64, String, QuantizedEmbedding)>,
            mark_visual_stage: bool,
            text_segments: Vec<(i64, String, QuantizedEmbedding)>,
            mark_text_stage: bool,
            audio_segments: Vec<(i64, String, QuantizedEmbedding)>,
            mark_audio_stage: bool,
        }

        let model_id = engine.model_id();
        let now_ms = Utc::now().timestamp_millis();
        let mut items: Vec<PendingBatchAsset> = Vec::with_capacity(ids.len());
        // Deferred GPU inference jobs across the batch.
        let mut visual_jobs: Vec<(usize, i64, crate::semantic::VisualFrame)> = Vec::new();
        let mut sha_visual_pending: HashMap<[u8; 32], usize> = HashMap::new();
        let mut sha_visual_followers: Vec<(usize, usize)> = Vec::new();
        let mut text_jobs: Vec<(usize, i64, String, String, String)> = Vec::new();

        for &id in ids {
            let row = sqlx::query(
                "SELECT a.*,
                        COALESCE(d.notes, '') AS notes,
                        COALESCE(t.native_text, '') AS native_text,
                        COALESCE(t.ocr_text, '') AS ocr_text,
                        (sv.asset_id IS NOT NULL AND sv.engine = ?) AS has_visual,
                        (st.asset_id IS NOT NULL AND st.engine = ?) AS has_text,
                        (sa.asset_id IS NOT NULL AND sa.engine = ?) AS has_audio
                 FROM asset a
                 LEFT JOIN asset_details d ON d.asset_id = a.id
                 LEFT JOIN asset_text t ON t.asset_id = a.id
                 LEFT JOIN asset_stage_state sv ON sv.asset_id = a.id AND sv.stage = ?
                 LEFT JOIN asset_stage_state st ON st.asset_id = a.id AND st.stage = ?
                 LEFT JOIN asset_stage_state sa ON sa.asset_id = a.id AND sa.stage = ?
                 WHERE a.id = ?",
            )
            .bind(model_id)
            .bind(model_id)
            .bind(model_id)
            .bind(STAGE_SEMANTIC_VISUAL)
            .bind(STAGE_SEMANTIC_TEXT)
            .bind(STAGE_SEMANTIC_AUDIO)
            .bind(id.as_bytes().as_slice())
            .fetch_optional(&mut self.db)
            .await?;

            let Some(row) = row else {
                continue;
            };
            let asset = read_asset(&row, self.managed_root.as_deref())?;
            let notes: String = row.try_get("notes")?;
            let native_text: String = row.try_get("native_text")?;
            let ocr_text: String = row.try_get("ocr_text")?;
            let has_visual = row.try_get::<i64, _>("has_visual")? != 0;
            let has_text = row.try_get::<i64, _>("has_text")? != 0;
            let has_audio = row.try_get::<i64, _>("has_audio")? != 0;
            let tags: Vec<String> = sqlx::query_scalar(
                "SELECT tag FROM asset_tag WHERE asset_id = ? ORDER BY tag COLLATE NOCASE",
            )
            .bind(id.as_bytes().as_slice())
            .fetch_all(&mut self.db)
            .await?;

            let slot_idx = items.len();
            let mut item = PendingBatchAsset {
                id,
                sha256: asset.sha256_at_import,
                display_name: asset.display_name.clone(),
                fingerprint: file_fingerprint(&asset.path),
                visual_segments: Vec::new(),
                mark_visual_stage: false,
                text_segments: Vec::new(),
                mark_text_stage: false,
                audio_segments: Vec::new(),
                mark_audio_stage: false,
            };

            if visual_provider.supports_format(asset.format) && !has_visual {
                let cached = self
                    .find_cached_embeddings_by_sha256(
                        model_id,
                        EmbeddingModality::Visual,
                        &asset.sha256_at_import,
                    )
                    .await?;
                if !cached.is_empty() {
                    item.visual_segments = cached;
                    item.mark_visual_stage = true;
                } else if let Some(&leader_slot) = sha_visual_pending.get(&asset.sha256_at_import) {
                    sha_visual_followers.push((slot_idx, leader_slot));
                    item.mark_visual_stage = true;
                } else {
                    match visual_provider.extract_frames(&asset.path, asset.format) {
                        Ok(frames) if !frames.is_empty() => {
                            sha_visual_pending.insert(asset.sha256_at_import, slot_idx);
                            for (idx, frame) in frames.into_iter().enumerate() {
                                visual_jobs.push((slot_idx, idx as i64, frame));
                            }
                            item.mark_visual_stage = true;
                        }
                        Ok(_) | Err(_) => {
                            item.mark_visual_stage = true;
                        }
                    }
                }
            }

            if !has_text {
                let body = compose_asset_text_body(&tags, &notes, &native_text, &ocr_text);
                let (max_chars, overlap_chars, max_segments) = if engine.supports_long_text() {
                    (2_400, 200, 8)
                } else {
                    (240, 40, 4)
                };
                let chunks = if body.is_empty() {
                    if !asset.display_name.trim().is_empty() {
                        vec![String::new()]
                    } else {
                        Vec::new()
                    }
                } else {
                    chunk_text_segments(&body, max_chars, overlap_chars, max_segments)
                };
                let total_chunks = chunks.len();
                for (idx, chunk) in chunks.into_iter().enumerate() {
                    let seg_ref = if total_chunks > 1 {
                        format!("chunk-{}/{}", idx + 1, total_chunks)
                    } else {
                        String::new()
                    };
                    text_jobs.push((
                        slot_idx,
                        idx as i64,
                        seg_ref,
                        item.display_name.clone(),
                        chunk,
                    ));
                }
                item.mark_text_stage = true;
            }

            if engine.supports_audio() && audio_provider.supports_format(asset.format) && !has_audio
            {
                let cached = self
                    .find_cached_embeddings_by_sha256(
                        model_id,
                        EmbeddingModality::Audio,
                        &asset.sha256_at_import,
                    )
                    .await?;
                if !cached.is_empty() {
                    item.audio_segments = cached;
                    item.mark_audio_stage = true;
                } else {
                    match audio_provider.extract_audio(&asset.path, asset.format) {
                        Ok(segments) if !segments.is_empty() => {
                            for (idx, seg) in segments.into_iter().enumerate() {
                                if let Ok(vec) = engine.embed_audio_pcm16k(&seg.pcm_16k_mono)
                                    && !vec.is_empty()
                                {
                                    item.audio_segments.push((
                                        idx as i64,
                                        seg.segment_ref,
                                        QuantizedEmbedding::from_f32(&vec),
                                    ));
                                }
                            }
                            item.mark_audio_stage = true;
                        }
                        Ok(_) | Err(_) => {
                            item.mark_audio_stage = true;
                        }
                    }
                }
            }

            items.push(item);
        }

        // 1) Batched visual inference on GPU (with per-frame fallback on error).
        if !visual_jobs.is_empty() {
            let refs: Vec<(&[u8], u32, u32)> = visual_jobs
                .iter()
                .map(|(_, _, f)| (f.rgb.as_slice(), f.width, f.height))
                .collect();
            let vecs: Vec<Option<Vec<f32>>> = match engine.embed_rgb8_batch(&refs) {
                Ok(list) if list.len() == visual_jobs.len() => list.into_iter().map(Some).collect(),
                _ => visual_jobs
                    .iter()
                    .map(|(_, _, f)| engine.embed_rgb8(&f.rgb, f.width, f.height).ok())
                    .collect(),
            };
            for ((slot_idx, seg_idx, frame), maybe_vec) in visual_jobs.into_iter().zip(vecs) {
                if let Some(vec) = maybe_vec
                    && !vec.is_empty()
                {
                    items[slot_idx].visual_segments.push((
                        seg_idx,
                        frame.segment_ref,
                        QuantizedEmbedding::from_f32(&vec),
                    ));
                }
            }
            for (follower_slot, leader_slot) in sha_visual_followers {
                items[follower_slot].visual_segments = items[leader_slot].visual_segments.clone();
            }
        }

        // 2) Batched text inference on GPU (with per-item fallback on error).
        if !text_jobs.is_empty() {
            let docs: Vec<(&str, &str)> = text_jobs
                .iter()
                .map(|(_, _, _, title, chunk)| (title.as_str(), chunk.as_str()))
                .collect();
            let vecs: Vec<Option<Vec<f32>>> = match engine.embed_text_documents_batch(&docs) {
                Ok(list) if list.len() == text_jobs.len() => list.into_iter().map(Some).collect(),
                _ => text_jobs
                    .iter()
                    .map(|(_, _, _, title, chunk)| engine.embed_text_document(title, chunk).ok())
                    .collect(),
            };
            for ((slot_idx, seg_idx, seg_ref, _, _), maybe_vec) in text_jobs.into_iter().zip(vecs) {
                if let Some(vec) = maybe_vec
                    && !vec.is_empty()
                {
                    items[slot_idx].text_segments.push((
                        seg_idx,
                        seg_ref,
                        QuantizedEmbedding::from_f32(&vec),
                    ));
                }
            }
        }

        // 3) Single SQLite transaction for the entire batch.
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        for item in &items {
            if item.mark_visual_stage {
                let count = item.visual_segments.len() as i64;
                for (seg_idx, seg_ref, q) in &item.visual_segments {
                    upsert_embedding(
                        &mut tx,
                        item.id,
                        EmbeddingModality::Visual,
                        *seg_idx,
                        seg_ref,
                        model_id,
                        q,
                        Some(&item.sha256),
                        now_ms,
                    )
                    .await?;
                }
                prune_tail_embeddings(&mut tx, item.id, EmbeddingModality::Visual, model_id, count)
                    .await?;
                write_stage_state(
                    &mut tx,
                    item.id,
                    STAGE_SEMANTIC_VISUAL,
                    item.fingerprint,
                    model_id,
                    now_ms,
                )
                .await?;
            }
            if item.mark_text_stage {
                let count = item.text_segments.len() as i64;
                for (seg_idx, seg_ref, q) in &item.text_segments {
                    upsert_embedding(
                        &mut tx,
                        item.id,
                        EmbeddingModality::Text,
                        *seg_idx,
                        seg_ref,
                        model_id,
                        q,
                        None,
                        now_ms,
                    )
                    .await?;
                }
                prune_tail_embeddings(&mut tx, item.id, EmbeddingModality::Text, model_id, count)
                    .await?;
                write_stage_state(
                    &mut tx,
                    item.id,
                    STAGE_SEMANTIC_TEXT,
                    item.fingerprint,
                    model_id,
                    now_ms,
                )
                .await?;
            }
            if item.mark_audio_stage {
                let count = item.audio_segments.len() as i64;
                for (seg_idx, seg_ref, q) in &item.audio_segments {
                    upsert_embedding(
                        &mut tx,
                        item.id,
                        EmbeddingModality::Audio,
                        *seg_idx,
                        seg_ref,
                        model_id,
                        q,
                        Some(&item.sha256),
                        now_ms,
                    )
                    .await?;
                }
                prune_tail_embeddings(&mut tx, item.id, EmbeddingModality::Audio, model_id, count)
                    .await?;
                write_stage_state(
                    &mut tx,
                    item.id,
                    STAGE_SEMANTIC_AUDIO,
                    item.fingerprint,
                    model_id,
                    now_ms,
                )
                .await?;
            }
        }
        tx.commit().await?;
        Ok(ids.len())
    }

    /// Reset semantic embeddings and stage markers (either for one `model_id` or all models).
    pub async fn reset_semantic(&mut self, model_id: Option<&str>) -> Result<(), Error> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(mid) = model_id {
            sqlx::query("DELETE FROM asset_embedding WHERE model_id = ?")
                .bind(mid)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "DELETE FROM asset_stage_state
                 WHERE stage IN (?, ?, ?) AND engine = ?",
            )
            .bind(STAGE_SEMANTIC_VISUAL)
            .bind(STAGE_SEMANTIC_TEXT)
            .bind(STAGE_SEMANTIC_AUDIO)
            .bind(mid)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query("DELETE FROM asset_embedding")
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM asset_stage_state WHERE stage IN (?, ?, ?)")
                .bind(STAGE_SEMANTIC_VISUAL)
                .bind(STAGE_SEMANTIC_TEXT)
                .bind(STAGE_SEMANTIC_AUDIO)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Load all non-trashed quantized embeddings for `model_id` into a fast in-memory scan index.
    pub async fn load_vector_index(
        &mut self,
        model_id: &str,
    ) -> Result<InMemoryVectorIndex, Error> {
        let rows = sqlx::query(
            "SELECT e.asset_id AS id, e.modality, e.segment_index, e.segment_ref, e.vector, e.scale
             FROM asset_embedding e
             LEFT JOIN asset_state s ON s.asset_id = e.asset_id
             WHERE e.model_id = ? AND COALESCE(s.trashed, 0) = 0",
        )
        .bind(model_id)
        .fetch_all(&mut self.db)
        .await?;

        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let asset_id = read_id(&row)?;
            let modality_str: String = row.try_get("modality")?;
            let Some(modality) = EmbeddingModality::from_db(&modality_str) else {
                continue;
            };
            let segment_index: i64 = row.try_get("segment_index")?;
            let segment_ref: String = row.try_get("segment_ref")?;
            let vector: Vec<u8> = row.try_get("vector")?;
            let scale: f64 = row.try_get("scale")?;
            entries.push(StoredEmbedding {
                asset_id,
                modality,
                segment_index,
                segment_ref,
                vector,
                scale: scale as f32,
            });
        }

        Ok(InMemoryVectorIndex::new(model_id.to_owned(), entries))
    }

    /// Reverse image/asset similarity search: find the most similar non-trashed assets
    /// to `asset_id` using stored embeddings for `model_id` (preferring visual, falling back to text).
    pub async fn find_similar_assets(
        &mut self,
        asset_id: Uuid,
        model_id: &str,
        limit: usize,
    ) -> Result<Vec<SimilarAssetMatch>, Error> {
        let row = sqlx::query(
            "SELECT modality, vector, scale
             FROM asset_embedding
             WHERE asset_id = ? AND model_id = ?
             ORDER BY CASE modality WHEN 'visual' THEN 0 WHEN 'audio' THEN 1 WHEN 'text' THEN 2 ELSE 3 END,
                      segment_index ASC
             LIMIT 1",
        )
        .bind(asset_id.as_bytes().as_slice())
        .bind(model_id)
        .fetch_optional(&mut self.db)
        .await?;

        let Some(row) = row else {
            return Ok(Vec::new());
        };
        let modality_str: String = row.try_get("modality")?;
        let target_modality = EmbeddingModality::from_db(&modality_str);
        let q_vec: Vec<u8> = row.try_get("vector")?;
        let q_scale: f64 = row.try_get("scale")?;

        let index = self.load_vector_index(model_id).await?;
        let ranked = index.search_i8(
            &q_vec,
            q_scale as f32,
            target_modality,
            Some(asset_id),
            0.0,
            limit,
        );
        self.hydrate_scored_assets(&ranked).await
    }

    /// Rank non-trashed assets by cosine similarity against a raw `f32` query vector
    /// (used for "Search by image…" or semantic-only queries).
    pub async fn find_similar_to_vector(
        &mut self,
        query_vector: &[f32],
        model_id: &str,
        modality: Option<EmbeddingModality>,
        min_score: f32,
        limit: usize,
    ) -> Result<Vec<SimilarAssetMatch>, Error> {
        if query_vector.is_empty() {
            return Ok(Vec::new());
        }
        let mut unit = query_vector.to_vec();
        l2_normalize(&mut unit);
        let index = self.load_vector_index(model_id).await?;
        let ranked = index.search_f32(&unit, modality, min_score, limit);
        self.hydrate_scored_assets(&ranked).await
    }

    /// Hybrid search combining FTS5 keyword search, semantic visual embeddings, and semantic
    /// text/audio embeddings via Reciprocal Rank Fusion (RRF, `k = 60`), while honoring all
    /// structured filters in `SmartFolderRules` (`colors`, `tags`, `formats`, `rating`, etc.).
    pub async fn find_hybrid(
        &mut self,
        rules: &SmartFolderRules,
        mode: SearchMode,
        query_vector: Option<&[f32]>,
        model_id: Option<&str>,
        min_similarity: f32,
    ) -> Result<Vec<(Asset, AssetState)>, Error> {
        self.find_hybrid_with_thresholds(
            rules,
            mode,
            query_vector,
            model_id,
            SemanticThresholds::uniform(min_similarity),
        )
        .await
    }

    /// Hybrid search with explicit per-modality thresholds and relative tail cutoff.
    pub async fn find_hybrid_with_thresholds(
        &mut self,
        rules: &SmartFolderRules,
        mode: SearchMode,
        query_vector: Option<&[f32]>,
        model_id: Option<&str>,
        thresholds: SemanticThresholds,
    ) -> Result<Vec<(Asset, AssetState)>, Error> {
        let parsed = parse_search_query(&rules.query);
        let has_text_terms = !parsed.include_terms.is_empty();

        // Fallback cleanly to standard FTS5 + structured filter search when no semantic vector
        // is available, when Keyword mode is requested, or when there are no free-text terms.
        let (Some(raw_vec), Some(mid)) = (query_vector, model_id) else {
            return self.find_by_rules(rules).await;
        };
        if mode == SearchMode::Keyword || !has_text_terms || raw_vec.is_empty() {
            return self.find_by_rules(rules).await;
        }

        let index = self.load_vector_index(mid).await?;
        if index.is_empty() {
            return self.find_by_rules(rules).await;
        }

        let mut query_unit = raw_vec.to_vec();
        l2_normalize(&mut query_unit);

        // Structured-only candidate set: preserve all structured rules and any inline operators
        // (e.g. `tag:`, `format:`, `color:`, `-exclude`), stripping only positive free-text terms.
        let candidate_rules = strip_positive_text_terms(rules);
        let candidate_rows = self.find_by_rules(&candidate_rules).await?;
        if candidate_rows.is_empty() {
            return Ok(Vec::new());
        }
        let candidate_map: HashMap<Uuid, (Asset, AssetState)> = candidate_rows
            .into_iter()
            .map(|(a, s)| (a.id, (a, s)))
            .collect();

        let vis_ranked = filter_modality_ranked(
            index
                .search_f32(
                    &query_unit,
                    Some(EmbeddingModality::Visual),
                    thresholds.min_visual,
                    0,
                )
                .into_iter()
                .filter(|(id, _)| candidate_map.contains_key(id))
                .collect(),
            thresholds.relative_cutoff,
        );
        let txt_ranked = filter_modality_ranked(
            index
                .search_f32(
                    &query_unit,
                    Some(EmbeddingModality::Text),
                    thresholds.min_text,
                    0,
                )
                .into_iter()
                .filter(|(id, _)| candidate_map.contains_key(id))
                .collect(),
            thresholds.relative_cutoff,
        );
        let aud_ranked = filter_modality_ranked(
            index
                .search_f32(
                    &query_unit,
                    Some(EmbeddingModality::Audio),
                    thresholds.min_audio,
                    0,
                )
                .into_iter()
                .filter(|(id, _)| candidate_map.contains_key(id))
                .collect(),
            thresholds.relative_cutoff,
        );

        if mode == SearchMode::Semantic {
            let mut best: HashMap<Uuid, f32> = HashMap::new();
            for (id, score) in vis_ranked.into_iter().chain(txt_ranked).chain(aud_ranked) {
                best.entry(id)
                    .and_modify(|prev| {
                        if score > *prev {
                            *prev = score;
                        }
                    })
                    .or_insert(score);
            }
            let mut ordered: Vec<(Uuid, f32)> = best.into_iter().collect();
            ordered.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let mut out = Vec::with_capacity(ordered.len());
            for (id, _) in ordered {
                if let Some(pair) = candidate_map.get(&id) {
                    out.push(pair.clone());
                }
            }
            return Ok(out);
        }

        // Hybrid RRF fusion: combine FTS5 keyword rank + visual + text + audio semantic ranks.
        let keyword_rows = self.find_by_rules(rules).await?;
        let mut rrf_scores: HashMap<Uuid, f32> = HashMap::new();
        for (rank, (asset, _)) in keyword_rows.iter().enumerate() {
            *rrf_scores.entry(asset.id).or_insert(0.0) +=
                RRF_WEIGHT_FTS / (RRF_K + (rank as f32) + 1.0);
        }
        for (rank, (id, _)) in vis_ranked.iter().enumerate() {
            *rrf_scores.entry(*id).or_insert(0.0) +=
                RRF_WEIGHT_VISUAL / (RRF_K + (rank as f32) + 1.0);
        }
        for (rank, (id, _)) in txt_ranked.iter().enumerate() {
            *rrf_scores.entry(*id).or_insert(0.0) +=
                RRF_WEIGHT_TEXT / (RRF_K + (rank as f32) + 1.0);
        }
        for (rank, (id, _)) in aud_ranked.iter().enumerate() {
            *rrf_scores.entry(*id).or_insert(0.0) +=
                RRF_WEIGHT_AUDIO / (RRF_K + (rank as f32) + 1.0);
        }

        let mut fused: Vec<(Uuid, f32)> = rrf_scores.into_iter().collect();
        fused.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let mut out = Vec::with_capacity(fused.len());
        for (id, _) in fused {
            if let Some(pair) = candidate_map.get(&id) {
                out.push(pair.clone());
            }
        }
        Ok(out)
    }

    /// Build precomputed unit vectors for the library's existing tags (plus optionally the
    /// built-in creative vocabulary) so zero-shot tag suggestions run in < 0.1 ms per asset.
    pub async fn precompute_tag_vocabulary(
        &mut self,
        engine: &dyn SemanticEngine,
        include_builtin_vocab: bool,
    ) -> Result<Vec<PrecomputedTagVector>, SemanticError> {
        let library_tags: Vec<String> =
            sqlx::query_scalar("SELECT name FROM library_tag ORDER BY name COLLATE NOCASE")
                .fetch_all(&mut self.db)
                .await
                .map_err(|err| SemanticError::Engine(err.to_string()))?;

        let mut seen_lower: HashSet<String> = HashSet::new();
        let mut candidates: Vec<(String, bool)> = Vec::new();
        for tag in library_tags {
            let trimmed = tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            if seen_lower.insert(trimmed.to_ascii_lowercase()) {
                candidates.push((trimmed.to_owned(), true));
            }
        }
        if include_builtin_vocab {
            for &tag in BUILTIN_TAG_VOCABULARY {
                if seen_lower.insert(tag.to_ascii_lowercase()) {
                    candidates.push((tag.to_owned(), false));
                }
            }
        }

        let mut vectors = Vec::with_capacity(candidates.len());
        for (tag, is_library_tag) in candidates {
            let mut v = engine.embed_text_query(&tag)?;
            l2_normalize(&mut v);
            vectors.push(PrecomputedTagVector {
                tag,
                is_library_tag,
                vector_unit: v,
            });
        }
        Ok(vectors)
    }

    /// Score precomputed tag vectors against an asset's stored embedding (preferring visual,
    /// falling back to text) while excluding tags already applied to the asset.
    pub async fn suggest_tags_with_vocab(
        &mut self,
        asset_id: Uuid,
        model_id: &str,
        vocab: &[PrecomputedTagVector],
        min_score: f32,
        limit: usize,
    ) -> Result<Vec<TagSuggestion>, Error> {
        if vocab.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let row = sqlx::query(
            "SELECT vector, scale
             FROM asset_embedding
             WHERE asset_id = ? AND model_id = ?
             ORDER BY CASE modality WHEN 'visual' THEN 0 WHEN 'audio' THEN 1 WHEN 'text' THEN 2 ELSE 3 END,
                      segment_index ASC
             LIMIT 1",
        )
        .bind(asset_id.as_bytes().as_slice())
        .bind(model_id)
        .fetch_optional(&mut self.db)
        .await?;

        let Some(row) = row else {
            return Ok(Vec::new());
        };
        let asset_vec: Vec<u8> = row.try_get("vector")?;
        let asset_scale: f64 = row.try_get("scale")?;

        let existing: Vec<String> =
            sqlx::query_scalar("SELECT tag FROM asset_tag WHERE asset_id = ?")
                .bind(asset_id.as_bytes().as_slice())
                .fetch_all(&mut self.db)
                .await?;
        let existing_lower: HashSet<String> = existing
            .into_iter()
            .map(|t| t.to_ascii_lowercase())
            .collect();

        let mut suggestions = Vec::new();
        for item in vocab {
            if existing_lower.contains(&item.tag.to_ascii_lowercase()) {
                continue;
            }
            let score = cosine_similarity_f32_i8(&item.vector_unit, &asset_vec, asset_scale as f32);
            if score >= min_score {
                suggestions.push(TagSuggestion {
                    tag: item.tag.clone(),
                    score,
                    is_library_tag: item.is_library_tag,
                });
            }
        }
        suggestions.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| b.is_library_tag.cmp(&a.is_library_tag))
                .then_with(|| a.tag.cmp(&b.tag))
        });
        suggestions.truncate(limit);
        Ok(suggestions)
    }

    /// Convenience one-shot zero-shot tag suggestion for an asset (ensuring its embedding exists).
    pub async fn suggest_tags_for_asset(
        &mut self,
        asset_id: Uuid,
        engine: &dyn SemanticEngine,
        include_builtin_vocab: bool,
        limit: usize,
    ) -> Result<Vec<TagSuggestion>, SemanticError> {
        self.embed_asset(asset_id, engine)
            .await
            .map_err(|err| SemanticError::Engine(err.to_string()))?;
        let vocab = self
            .precompute_tag_vocabulary(engine, include_builtin_vocab)
            .await?;
        self.suggest_tags_with_vocab(
            asset_id,
            engine.model_id(),
            &vocab,
            engine.min_similarity_threshold(),
            limit,
        )
        .await
        .map_err(|err| SemanticError::Engine(err.to_string()))
    }

    async fn find_cached_embeddings_by_sha256(
        &mut self,
        model_id: &str,
        modality: EmbeddingModality,
        sha256: &[u8; 32],
    ) -> Result<Vec<(i64, String, QuantizedEmbedding)>, Error> {
        let source_asset: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT asset_id
             FROM asset_embedding
             WHERE model_id = ? AND modality = ? AND content_sha256 = ?
             LIMIT 1",
        )
        .bind(model_id)
        .bind(modality.as_str())
        .bind(sha256.as_slice())
        .fetch_optional(&mut self.db)
        .await?;
        let Some(source_asset) = source_asset else {
            return Ok(Vec::new());
        };
        let rows = sqlx::query(
            "SELECT segment_index, segment_ref, vector, scale
             FROM asset_embedding
             WHERE asset_id = ? AND model_id = ? AND modality = ? AND content_sha256 = ?
             ORDER BY segment_index ASC",
        )
        .bind(source_asset.as_slice())
        .bind(model_id)
        .bind(modality.as_str())
        .bind(sha256.as_slice())
        .fetch_all(&mut self.db)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let seg_idx: i64 = row.try_get("segment_index")?;
            let seg_ref: String = row.try_get("segment_ref")?;
            let bytes: Vec<u8> = row.try_get("vector")?;
            let scale: f64 = row.try_get("scale")?;
            out.push((
                seg_idx,
                seg_ref,
                QuantizedEmbedding {
                    bytes,
                    scale: scale as f32,
                },
            ));
        }
        Ok(out)
    }

    async fn hydrate_scored_assets(
        &mut self,
        ranked: &[(Uuid, f32)],
    ) -> Result<Vec<SimilarAssetMatch>, Error> {
        if ranked.is_empty() {
            return Ok(Vec::new());
        }
        let all = self.find_by_rules(&SmartFolderRules::default()).await?;
        let map: HashMap<Uuid, (Asset, AssetState)> =
            all.into_iter().map(|(a, s)| (a.id, (a, s))).collect();
        let mut out = Vec::with_capacity(ranked.len());
        for &(id, score) in ranked {
            if let Some((asset, state)) = map.get(&id) {
                out.push(SimilarAssetMatch {
                    asset: asset.clone(),
                    state: *state,
                    score,
                });
            }
        }
        Ok(out)
    }
}

#[allow(clippy::too_many_arguments)]
async fn upsert_embedding(
    tx: &mut sqlx::SqliteConnection,
    asset_id: Uuid,
    modality: EmbeddingModality,
    segment_index: i64,
    segment_ref: &str,
    model_id: &str,
    quant: &QuantizedEmbedding,
    content_sha256: Option<&[u8; 32]>,
    updated_at_unix_ms: i64,
) -> Result<(), Error> {
    let dim = i64::try_from(quant.dim()).unwrap_or(0);
    if dim <= 0 {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO asset_embedding
         (asset_id, modality, segment_index, segment_ref, model_id, dim, vector, scale, content_sha256, updated_at_unix_ms)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(asset_id, modality, segment_index, model_id) DO UPDATE SET
           segment_ref = excluded.segment_ref,
           dim = excluded.dim,
           vector = excluded.vector,
           scale = excluded.scale,
           content_sha256 = excluded.content_sha256,
           updated_at_unix_ms = excluded.updated_at_unix_ms",
    )
    .bind(asset_id.as_bytes().as_slice())
    .bind(modality.as_str())
    .bind(segment_index)
    .bind(segment_ref)
    .bind(model_id)
    .bind(dim)
    .bind(quant.bytes.as_slice())
    .bind(f64::from(quant.scale))
    .bind(content_sha256.map(|s| s.as_slice()))
    .bind(updated_at_unix_ms)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn prune_tail_embeddings(
    tx: &mut sqlx::SqliteConnection,
    asset_id: Uuid,
    modality: EmbeddingModality,
    model_id: &str,
    keep_count: i64,
) -> Result<(), Error> {
    sqlx::query(
        "DELETE FROM asset_embedding
         WHERE asset_id = ? AND modality = ? AND model_id = ? AND segment_index >= ?",
    )
    .bind(asset_id.as_bytes().as_slice())
    .bind(modality.as_str())
    .bind(model_id)
    .bind(keep_count)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

fn filter_modality_ranked(ranked: Vec<(Uuid, f32)>, relative_cutoff: f32) -> Vec<(Uuid, f32)> {
    if relative_cutoff <= 0.0 || ranked.len() <= 1 {
        return ranked;
    }
    let Some(&(_, top_score)) = ranked.first() else {
        return ranked;
    };
    if top_score <= 0.0 {
        return ranked;
    }
    let floor = top_score * relative_cutoff;
    ranked
        .into_iter()
        .filter(|&(_, score)| score >= floor)
        .collect()
}

fn compose_asset_text_body(
    tags: &[String],
    notes: &str,
    native_text: &str,
    ocr_text: &str,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !tags.is_empty() {
        parts.push(format!("tags: {}", tags.join(", ")));
    }
    let notes = notes.trim();
    if !notes.is_empty() {
        parts.push(notes.chars().take(8_000).collect());
    }
    let native = native_text.trim();
    if !native.is_empty() {
        parts.push(native.chars().take(16_000).collect());
    }
    let ocr = ocr_text.trim();
    if !ocr.is_empty() {
        parts.push(ocr.chars().take(16_000).collect());
    }
    parts.join("\n")
}

/// Build a copy of `rules` keeping all structured filters (and any inline structured operators
/// from `rules.query`), while removing positive free-text terms so semantic search can rank
/// across the full filter-matching candidate set.
fn strip_positive_text_terms(rules: &SmartFolderRules) -> SmartFolderRules {
    let parsed = parse_search_query(&rules.query);
    let mut out = rules.clone();
    // Re-encode only negative terms into `query`; merge parsed structured operators into fields.
    let mut neg_terms = Vec::new();
    for term in parsed.exclude_terms {
        if term.contains(char::is_whitespace) {
            neg_terms.push(format!("-\"{}\"", term.replace('"', "")));
        } else {
            neg_terms.push(format!("-{term}"));
        }
    }
    out.query = neg_terms.join(" ");
    for t in parsed.include_tags {
        if !out.include_tags.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
            out.include_tags.push(t);
        }
    }
    for t in parsed.exclude_tags {
        if !out.exclude_tags.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
            out.exclude_tags.push(t);
        }
    }
    for f in parsed.formats {
        if !out.formats.iter().any(|x| x.eq_ignore_ascii_case(&f)) {
            out.formats.push(f);
        }
    }
    out.colors.extend(parsed.colors);
    if parsed.untagged_only {
        out.untagged_only = true;
    }
    if out.has_alpha.is_none() {
        out.has_alpha = parsed.has_alpha;
    }
    if out.is_animated.is_none() {
        out.is_animated = parsed.is_animated;
    }
    if out.is_hdr.is_none() {
        out.is_hdr = parsed.is_hdr;
    }
    if out.has_text.is_none() {
        out.has_text = parsed.has_text;
    }
    if out.min_rating.is_none() {
        out.min_rating = parsed.min_rating;
    }
    if out.orientation.is_none() {
        out.orientation = parsed.orientation;
    }
    out
}
