use crate::local_file;
use crate::phase1::{
    file_fingerprint, query_assets_with_parsed_and_rules, query_assets_with_rules,
    write_stage_state,
};
use crate::search::{SearchMode, SmartFolderRules, parse_search_query};
use crate::semantic::{
    AudioPcmProvider, BUILTIN_TAG_VOCABULARY, CoreVisualFrameProvider, EmbeddingModality,
    InMemoryVectorIndex, NoopAudioProvider, QuantizedEmbedding, STAGE_SEMANTIC_AUDIO,
    STAGE_SEMANTIC_TEXT, STAGE_SEMANTIC_VISUAL, SemanticEngine, SemanticError, SemanticThresholds,
    StoredEmbedding, VisualFrameProvider, chunk_text_segments, cosine_similarity_f32_i8,
    is_rich_visual_format, is_visual_embedding_eligible, l2_normalize,
};
use crate::{Asset, AssetState, AssetView, Catalog, Error, Format, read_asset, read_id};
use chrono::Utc;
use sha2::{Digest, Sha256};
use sqlx::{Connection, Row};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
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
    pub stages_committed: usize,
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
        let visual_formats: Vec<&'static str> = Format::ALL
            .iter()
            .copied()
            .filter(|&fmt| {
                if rich_visual {
                    is_rich_visual_format(fmt)
                } else {
                    is_visual_embedding_eligible(fmt)
                }
            })
            .map(Format::as_str)
            .collect();
        let audio_formats: Vec<&'static str> = if audio_enabled {
            Format::ALL
                .iter()
                .copied()
                .filter(|&fmt| fmt.is_audio())
                .map(Format::as_str)
                .collect()
        } else {
            Vec::new()
        };

        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT COUNT(*)
             FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_stage_state sv ON sv.asset_id = a.id AND sv.stage = ",
        );
        query.push_bind(STAGE_SEMANTIC_VISUAL);
        query
            .push(" LEFT JOIN asset_stage_state st ON st.asset_id = a.id AND st.stage = ")
            .push_bind(STAGE_SEMANTIC_TEXT);
        query
            .push(" LEFT JOIN asset_stage_state sa ON sa.asset_id = a.id AND sa.stage = ")
            .push_bind(STAGE_SEMANTIC_AUDIO);
        query.push(" WHERE COALESCE(s.trashed, 0) = 0 AND ((st.asset_id IS NULL OR st.engine != ");
        query.push_bind(model_id);
        query.push(")");
        if !visual_formats.is_empty() {
            query.push(" OR (LOWER(a.format) IN (");
            let mut sep = query.separated(", ");
            for f in &visual_formats {
                sep.push_bind(*f);
            }
            query
                .push(") AND (sv.asset_id IS NULL OR sv.engine != ")
                .push_bind(model_id)
                .push("))");
        }
        if !audio_formats.is_empty() {
            query.push(" OR (LOWER(a.format) IN (");
            let mut sep = query.separated(", ");
            for f in &audio_formats {
                sep.push_bind(*f);
            }
            query
                .push(") AND (sa.asset_id IS NULL OR sa.engine != ")
                .push_bind(model_id)
                .push("))");
        }
        query.push(")");

        let count: i64 = query.build_query_scalar().fetch_one(&mut self.db).await?;
        Ok(count.max(0) as u64)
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

        let rendition = visual_provider.rendition_prefix(asset.format);
        let has_visual = if has_visual && let Some(prefix) = rendition {
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM asset_embedding
                  WHERE asset_id = ? AND model_id = ? AND modality = 'visual'
                    AND segment_ref GLOB ?)",
            )
            .bind(id.as_bytes().as_slice())
            .bind(model_id)
            .bind(format!("{prefix}*"))
            .fetch_one(&mut self.db)
            .await?
        } else {
            has_visual
        };
        let need_visual = visual_provider.supports_format(asset.format) && !has_visual;
        let need_audio =
            engine.supports_audio() && audio_provider.supports_format(asset.format) && !has_audio;
        // Compute current content SHA-256 on disk (never reuse via stale `sha256_at_import`).
        let current_sha256 = if need_visual || need_audio {
            hash_file_sha256(&asset.path)
        } else {
            None
        };

        // 1) Visual embedding(s) (raster, PDF, SVG, video keyframes, 3D, PSD/XCF/RAW, CAD, Lottie).
        let mut visual_segments: Vec<(i64, String, QuantizedEmbedding)> = Vec::new();
        let mut visual_sha256: Option<[u8; 32]> = None;
        let mut mark_visual_stage = false;
        if need_visual {
            let cached = if rendition.is_none()
                && let Some(ref sha) = current_sha256
            {
                self.find_cached_embeddings_by_sha256(model_id, EmbeddingModality::Visual, sha)
                    .await?
            } else {
                Vec::new()
            };
            if !cached.is_empty() {
                visual_segments = cached;
                visual_sha256 = current_sha256;
                mark_visual_stage = true;
                report.visual_embedded += 1;
                report.reused_by_hash += 1;
            } else {
                match self.extract_visual_frames(&asset, visual_provider).await {
                    Ok(frames) if !frames.is_empty() => {
                        // Verify file bytes did not change between hashing and decoding so we
                        // never publish an embedding under a mismatched content digest.
                        let post_sha = hash_file_sha256(&asset.path);
                        let stable = current_sha256.is_some() && post_sha == current_sha256;
                        if !stable {
                            report.skipped += 1;
                        } else {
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
                                        .embed_rgb8(
                                            &frames[0].rgb,
                                            frames[0].width,
                                            frames[0].height,
                                        )
                                        .ok(),
                                ]
                            };
                            for (idx, (frame, maybe_vec)) in
                                frames.into_iter().zip(vecs).enumerate()
                            {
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
                            if visual_segments.is_empty() {
                                // Leave stage pending so transient inference/model failures can be retried.
                                report.skipped += 1;
                            } else {
                                visual_sha256 = post_sha;
                                mark_visual_stage = true;
                                report.visual_embedded += 1;
                            }
                        }
                    }
                    Ok(_) => {
                        // Permanently produced zero visual frames.
                        mark_visual_stage = true;
                        report.skipped += 1;
                    }
                    Err(SemanticError::Io(_)) => {
                        // Transient file-read failure: keep retryable.
                        report.skipped += 1;
                    }
                    Err(_) => {
                        // Undecodable/corrupt media format: mark skipped so background indexing progresses.
                        mark_visual_stage = true;
                        report.skipped += 1;
                    }
                }
            }
        }

        // 2) Text embedding(s) with fair multi-source chunking so OCR text is never crowded out.
        let mut text_segments: Vec<(i64, String, QuantizedEmbedding)> = Vec::new();
        let mut mark_text_stage = false;
        let text_snapshot_hash = if !has_text {
            Some(compute_text_snapshot_hash(
                &asset.display_name,
                &tags,
                &notes,
                &native_text,
                &ocr_text,
            ))
        } else {
            None
        };
        if !has_text {
            let (max_chars, overlap_chars, max_segments) = if engine.supports_long_text() {
                (2_400, 200, 8)
            } else {
                (240, 40, 4)
            };
            let chunks = build_asset_text_chunks(
                &asset.display_name,
                &tags,
                &notes,
                &native_text,
                &ocr_text,
                max_chars,
                overlap_chars,
                max_segments,
            );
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
                if text_segments.is_empty() {
                    // Inference failed for all chunks: leave stage retryable.
                    report.skipped += 1;
                } else {
                    mark_text_stage = true;
                    report.text_embedded += 1;
                }
            }
        }

        // 3) Optional audio embedding(s) when supported by both engine and provider.
        let mut audio_segments: Vec<(i64, String, QuantizedEmbedding)> = Vec::new();
        let mut audio_sha256: Option<[u8; 32]> = None;
        let mut mark_audio_stage = false;
        if need_audio {
            let cached = if let Some(ref sha) = current_sha256 {
                self.find_cached_embeddings_by_sha256(model_id, EmbeddingModality::Audio, sha)
                    .await?
            } else {
                Vec::new()
            };
            if !cached.is_empty() {
                audio_segments = cached;
                audio_sha256 = current_sha256;
                mark_audio_stage = true;
                report.audio_embedded += 1;
                report.reused_by_hash += 1;
            } else {
                match audio_provider.extract_audio(&asset.path, asset.format) {
                    Ok(segments) if !segments.is_empty() => {
                        let post_sha = hash_file_sha256(&asset.path);
                        let stable = current_sha256.is_some() && post_sha == current_sha256;
                        if !stable {
                            report.skipped += 1;
                        } else {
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
                            if audio_segments.is_empty() {
                                // Leave audio stage pending so transient inference errors can be retried.
                                report.skipped += 1;
                            } else {
                                audio_sha256 = post_sha;
                                mark_audio_stage = true;
                                report.audio_embedded += 1;
                            }
                        }
                    }
                    Ok(_) => {
                        mark_audio_stage = true;
                        report.skipped += 1;
                    }
                    Err(SemanticError::Io(_)) => {
                        report.skipped += 1;
                    }
                    Err(_) => {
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
            replace_asset_embeddings(
                &mut tx,
                id,
                EmbeddingModality::Visual,
                model_id,
                &visual_segments,
                visual_sha256.as_ref(),
                now_ms,
            )
            .await?;
            write_stage_state(
                &mut tx,
                id,
                STAGE_SEMANTIC_VISUAL,
                fingerprint,
                model_id,
                now_ms,
            )
            .await?;
            report.stages_committed += 1;
        }

        if mark_text_stage {
            // Re-verify text inputs under the write lock so a concurrent OCR/note/tag edit
            // is never overwritten by a stale embedding computed before that edit.
            let current_hash = current_text_snapshot_hash(&mut tx, id).await?;
            if current_hash == text_snapshot_hash {
                replace_asset_embeddings(
                    &mut tx,
                    id,
                    EmbeddingModality::Text,
                    model_id,
                    &text_segments,
                    None,
                    now_ms,
                )
                .await?;
                write_stage_state(
                    &mut tx,
                    id,
                    STAGE_SEMANTIC_TEXT,
                    fingerprint,
                    model_id,
                    now_ms,
                )
                .await?;
                report.stages_committed += 1;
            }
        }

        if mark_audio_stage {
            replace_asset_embeddings(
                &mut tx,
                id,
                EmbeddingModality::Audio,
                model_id,
                &audio_segments,
                audio_sha256.as_ref(),
                now_ms,
            )
            .await?;
            write_stage_state(
                &mut tx,
                id,
                STAGE_SEMANTIC_AUDIO,
                fingerprint,
                model_id,
                now_ms,
            )
            .await?;
            report.stages_committed += 1;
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
        let mut skipped = HashSet::new();
        self.embed_unindexed_with_providers_skipping(
            engine,
            visual_provider,
            audio_provider,
            limit,
            &mut skipped,
        )
        .await
    }

    /// Incrementally compute multimodal semantic embeddings for up to `limit` pending non-trashed
    /// assets, paging past retryable failures recorded in `skip_ids` so a missing/unreadable
    /// newest asset never blocks older readable assets in the same run.
    pub async fn embed_unindexed_with_providers_skipping(
        &mut self,
        engine: &dyn SemanticEngine,
        visual_provider: &dyn VisualFrameProvider,
        audio_provider: &dyn AudioPcmProvider,
        limit: usize,
        skip_ids: &mut HashSet<Uuid>,
    ) -> Result<usize, Error> {
        if limit == 0 {
            return Ok(0);
        }
        let model_id = engine.model_id();
        let audio_enabled = engine.supports_audio();
        let visual_formats: Vec<&'static str> = Format::ALL
            .iter()
            .copied()
            .filter(|&fmt| visual_provider.supports_format(fmt))
            .map(Format::as_str)
            .collect();
        let audio_formats: Vec<&'static str> = if audio_enabled {
            Format::ALL
                .iter()
                .copied()
                .filter(|&fmt| audio_provider.supports_format(fmt))
                .map(Format::as_str)
                .collect()
        } else {
            Vec::new()
        };

        let batch_size = engine.preferred_visual_batch_size().max(1);
        let page_size = limit.max(batch_size).clamp(16, 128) as i64;
        let mut cursor: Option<(i64, Vec<u8>)> = None;
        let mut processed = 0usize;

        while processed < limit {
            let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
                "SELECT a.id, a.imported_at_unix_ms
                 FROM asset a
                 LEFT JOIN asset_state s ON s.asset_id = a.id
                 LEFT JOIN asset_stage_state sv ON sv.asset_id = a.id AND sv.stage = ",
            );
            query.push_bind(STAGE_SEMANTIC_VISUAL);
            query
                .push(" LEFT JOIN asset_stage_state st ON st.asset_id = a.id AND st.stage = ")
                .push_bind(STAGE_SEMANTIC_TEXT);
            query
                .push(" LEFT JOIN asset_stage_state sa ON sa.asset_id = a.id AND sa.stage = ")
                .push_bind(STAGE_SEMANTIC_AUDIO);
            query.push(
                " WHERE COALESCE(s.trashed, 0) = 0 AND ((st.asset_id IS NULL OR st.engine != ",
            );
            query.push_bind(model_id);
            query.push(")");
            if !visual_formats.is_empty() {
                query.push(" OR (LOWER(a.format) IN (");
                let mut sep = query.separated(", ");
                for f in &visual_formats {
                    sep.push_bind(*f);
                }
                query
                    .push(") AND (sv.asset_id IS NULL OR sv.engine != ")
                    .push_bind(model_id)
                    .push("))");
            }
            if !audio_formats.is_empty() {
                query.push(" OR (LOWER(a.format) IN (");
                let mut sep = query.separated(", ");
                for f in &audio_formats {
                    sep.push_bind(*f);
                }
                query
                    .push(") AND (sa.asset_id IS NULL OR sa.engine != ")
                    .push_bind(model_id)
                    .push("))");
            }
            query.push(")");
            if let Some((cur_ts, ref cur_id)) = cursor {
                query
                    .push(" AND (a.imported_at_unix_ms < ")
                    .push_bind(cur_ts)
                    .push(" OR (a.imported_at_unix_ms = ")
                    .push_bind(cur_ts)
                    .push(" AND a.id < ")
                    .push_bind(cur_id.as_slice())
                    .push("))");
            }
            query
                .push(" ORDER BY a.imported_at_unix_ms DESC, a.id DESC LIMIT ")
                .push_bind(page_size);

            let rows = query.build().fetch_all(&mut self.db).await?;
            if rows.is_empty() {
                break;
            }
            let fetched = rows.len() as i64;
            let mut page_targets: Vec<(i64, Uuid)> = Vec::with_capacity(rows.len());
            let mut page_last: Option<(i64, Vec<u8>)> = None;
            for row in rows {
                let id = read_id(&row)?;
                let ts: i64 = row.try_get("imported_at_unix_ms")?;
                page_last = Some((ts, id.as_bytes().to_vec()));
                if !skip_ids.contains(&id) {
                    page_targets.push((ts, id));
                }
            }
            // Advance past the whole page even when every candidate was skipped, so a page full
            // of retryable failures can never stall the scan.
            cursor = page_last;

            if batch_size > 1 && page_targets.len() > 1 {
                let mut idx = 0usize;
                while idx < page_targets.len() && processed < limit {
                    let take = (limit - processed)
                        .min(batch_size)
                        .min(page_targets.len() - idx);
                    let chunk = &page_targets[idx..idx + take];
                    idx += take;
                    let ids: Vec<Uuid> = chunk.iter().map(|(_, id)| *id).collect();
                    let (committed, failed_ids) = self
                        .embed_asset_batch_with_providers(
                            &ids,
                            engine,
                            visual_provider,
                            audio_provider,
                        )
                        .await?;
                    processed += committed;
                    for failed in failed_ids {
                        skip_ids.insert(failed);
                    }
                    let (ts, id) = chunk[chunk.len() - 1];
                    cursor = Some((ts, id.as_bytes().to_vec()));
                }
            } else {
                for (ts, id) in page_targets {
                    if processed >= limit {
                        break;
                    }
                    cursor = Some((ts, id.as_bytes().to_vec()));
                    let rep = self
                        .embed_asset_with_providers(id, engine, visual_provider, audio_provider)
                        .await?;
                    if rep.stages_committed > 0 {
                        processed += 1;
                    } else {
                        skip_ids.insert(id);
                    }
                }
            }

            if fetched < page_size {
                break;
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
    ) -> Result<(usize, Vec<Uuid>), Error> {
        struct PendingBatchAsset {
            id: Uuid,
            visual_sha256: Option<[u8; 32]>,
            audio_sha256: Option<[u8; 32]>,
            display_name: String,
            fingerprint: Option<(i64, i64)>,
            text_snapshot_hash: Option<[u8; 32]>,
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

            let need_visual = visual_provider.supports_format(asset.format) && !has_visual;
            let need_audio = engine.supports_audio()
                && audio_provider.supports_format(asset.format)
                && !has_audio;
            let current_sha256 = if need_visual || need_audio {
                hash_file_sha256(&asset.path)
            } else {
                None
            };

            let slot_idx = items.len();
            let mut item = PendingBatchAsset {
                id,
                visual_sha256: None,
                audio_sha256: None,
                display_name: asset.display_name.clone(),
                fingerprint: file_fingerprint(&asset.path),
                text_snapshot_hash: (!has_text).then(|| {
                    compute_text_snapshot_hash(
                        &asset.display_name,
                        &tags,
                        &notes,
                        &native_text,
                        &ocr_text,
                    )
                }),
                visual_segments: Vec::new(),
                mark_visual_stage: false,
                text_segments: Vec::new(),
                mark_text_stage: false,
                audio_segments: Vec::new(),
                mark_audio_stage: false,
            };

            if need_visual {
                let reuse_by_hash = visual_provider.rendition_prefix(asset.format).is_none();
                let cached = if reuse_by_hash && let Some(ref sha) = current_sha256 {
                    self.find_cached_embeddings_by_sha256(model_id, EmbeddingModality::Visual, sha)
                        .await?
                } else {
                    Vec::new()
                };
                if !cached.is_empty() {
                    item.visual_segments = cached;
                    item.visual_sha256 = current_sha256;
                    item.mark_visual_stage = true;
                } else if reuse_by_hash
                    && let Some(ref sha) = current_sha256
                    && let Some(&leader_slot) = sha_visual_pending.get(sha)
                {
                    item.visual_sha256 = current_sha256;
                    sha_visual_followers.push((slot_idx, leader_slot));
                } else {
                    match self.extract_visual_frames(&asset, visual_provider).await {
                        Ok(frames) if !frames.is_empty() => {
                            let post_sha = hash_file_sha256(&asset.path);
                            if current_sha256.is_some() && post_sha == current_sha256 {
                                item.visual_sha256 = post_sha;
                                if reuse_by_hash && let Some(sha) = post_sha {
                                    sha_visual_pending.insert(sha, slot_idx);
                                }
                                for (idx, frame) in frames.into_iter().enumerate() {
                                    visual_jobs.push((slot_idx, idx as i64, frame));
                                }
                            }
                        }
                        Ok(_) => {
                            item.mark_visual_stage = true;
                        }
                        Err(SemanticError::Io(_)) => {}
                        Err(_) => {
                            item.mark_visual_stage = true;
                        }
                    }
                }
            }

            if !has_text {
                let (max_chars, overlap_chars, max_segments) = if engine.supports_long_text() {
                    (2_400, 200, 8)
                } else {
                    (240, 40, 4)
                };
                let chunks = build_asset_text_chunks(
                    &asset.display_name,
                    &tags,
                    &notes,
                    &native_text,
                    &ocr_text,
                    max_chars,
                    overlap_chars,
                    max_segments,
                );
                if chunks.is_empty() {
                    item.mark_text_stage = true;
                } else {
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
                }
            }

            if need_audio {
                let cached = if let Some(ref sha) = current_sha256 {
                    self.find_cached_embeddings_by_sha256(model_id, EmbeddingModality::Audio, sha)
                        .await?
                } else {
                    Vec::new()
                };
                if !cached.is_empty() {
                    item.audio_segments = cached;
                    item.audio_sha256 = current_sha256;
                    item.mark_audio_stage = true;
                } else {
                    match audio_provider.extract_audio(&asset.path, asset.format) {
                        Ok(segments) if !segments.is_empty() => {
                            let post_sha = hash_file_sha256(&asset.path);
                            if current_sha256.is_some() && post_sha == current_sha256 {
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
                                if !item.audio_segments.is_empty() {
                                    item.audio_sha256 = post_sha;
                                    item.mark_audio_stage = true;
                                }
                            }
                        }
                        Ok(_) => {
                            item.mark_audio_stage = true;
                        }
                        Err(SemanticError::Io(_)) => {}
                        Err(_) => {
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
                    items[slot_idx].mark_visual_stage = true;
                }
            }
            for (follower_slot, leader_slot) in sha_visual_followers {
                if !items[leader_slot].visual_segments.is_empty() {
                    items[follower_slot].visual_segments =
                        items[leader_slot].visual_segments.clone();
                    items[follower_slot].mark_visual_stage = true;
                }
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
                    items[slot_idx].mark_text_stage = true;
                }
            }
        }

        // 3) Single SQLite transaction for the entire batch.
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let mut committed_assets = 0usize;
        let mut failed_ids = Vec::new();
        for item in &items {
            let mut wrote_any = false;
            if item.mark_visual_stage {
                replace_asset_embeddings(
                    &mut tx,
                    item.id,
                    EmbeddingModality::Visual,
                    model_id,
                    &item.visual_segments,
                    item.visual_sha256.as_ref(),
                    now_ms,
                )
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
                wrote_any = true;
            }
            if item.mark_text_stage {
                let current_hash = current_text_snapshot_hash(&mut tx, item.id).await?;
                if current_hash == item.text_snapshot_hash {
                    replace_asset_embeddings(
                        &mut tx,
                        item.id,
                        EmbeddingModality::Text,
                        model_id,
                        &item.text_segments,
                        None,
                        now_ms,
                    )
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
                    wrote_any = true;
                }
            }
            if item.mark_audio_stage {
                replace_asset_embeddings(
                    &mut tx,
                    item.id,
                    EmbeddingModality::Audio,
                    model_id,
                    &item.audio_segments,
                    item.audio_sha256.as_ref(),
                    now_ms,
                )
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
                wrote_any = true;
            }
            if wrote_any {
                committed_assets += 1;
            } else {
                failed_ids.push(item.id);
            }
        }
        tx.commit().await?;
        Ok((committed_assets, failed_ids))
    }

    async fn extract_visual_frames(
        &mut self,
        asset: &Asset,
        provider: &dyn VisualFrameProvider,
    ) -> Result<Vec<crate::semantic::VisualFrame>, SemanticError> {
        if asset.managed_compound && provider.rendition_prefix(asset.format).is_some() {
            let directory = tempfile::tempdir()?;
            let source = self
                .materialize_managed_preview(asset.id, &directory.path().join("preview"))
                .await
                .map_err(|error| match error {
                    Error::Io(error) => SemanticError::Io(error),
                    error => SemanticError::Engine(error.to_string()),
                })?
                .ok_or_else(|| SemanticError::Engine("Managed preview is unavailable".into()))?;
            provider.extract_frames(&source, asset.format)
        } else {
            provider.extract_frames(&asset.path, asset.format)
        }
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
        self.find_hybrid_in_view_with_thresholds(
            AssetView::All,
            true,
            rules,
            mode,
            query_vector,
            model_id,
            thresholds,
        )
        .await
    }

    /// Hybrid search scoped to an `AssetView` (such as a category with subcategories, favorites,
    /// untagged, or a saved smart folder) so view predicates are applied BEFORE semantic ranking
    /// and relative similarity cutoffs.
    #[allow(clippy::too_many_arguments)]
    pub async fn find_hybrid_in_view_with_thresholds(
        &mut self,
        view: AssetView,
        include_subcategories: bool,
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
            return query_assets_with_rules(
                &mut self.db,
                self.managed_root.as_deref(),
                view,
                "",
                None,
                include_subcategories,
                Some(rules),
            )
            .await;
        };
        if mode == SearchMode::Keyword || !has_text_terms || raw_vec.is_empty() {
            return query_assets_with_rules(
                &mut self.db,
                self.managed_root.as_deref(),
                view,
                "",
                None,
                include_subcategories,
                Some(rules),
            )
            .await;
        }

        let index = self.load_vector_index(mid).await?;
        if index.is_empty() {
            return query_assets_with_rules(
                &mut self.db,
                self.managed_root.as_deref(),
                view,
                "",
                None,
                include_subcategories,
                Some(rules),
            )
            .await;
        }

        let mut query_unit = raw_vec.to_vec();
        l2_normalize(&mut query_unit);

        // Structured-only candidate set: pass the parsed inline query with ONLY `include_terms`
        // cleared, keeping inline operators (`format:`, `rating:`, `-exclude`, etc.) and explicit
        // `SmartFolderRules` completely separate so Hybrid/Semantic enforce identical constraints
        // to Keyword mode and scope the relative cutoff to `view`.
        let mut candidate_parsed = parsed.clone();
        candidate_parsed.include_terms.clear();
        let mut candidate_explicit = rules.clone();
        candidate_explicit.query.clear();
        let candidate_rows = query_assets_with_parsed_and_rules(
            &mut self.db,
            self.managed_root.as_deref(),
            view.clone(),
            &candidate_parsed,
            "",
            None,
            include_subcategories,
            Some(&candidate_explicit),
        )
        .await?;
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
        let keyword_rows = query_assets_with_rules(
            &mut self.db,
            self.managed_root.as_deref(),
            view,
            "",
            None,
            include_subcategories,
            Some(rules),
        )
        .await?;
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

    /// Return all tag names defined in the library, sorted case-insensitively.
    pub async fn library_tag_names(&mut self) -> Result<Vec<String>, Error> {
        sqlx::query_scalar("SELECT name FROM library_tag ORDER BY name COLLATE NOCASE")
            .fetch_all(&mut self.db)
            .await
            .map_err(Error::from)
    }

    /// Build precomputed unit vectors for the library's existing tags (plus optionally the
    /// built-in creative vocabulary) so zero-shot tag suggestions run in < 0.1 ms per asset.
    pub async fn precompute_tag_vocabulary(
        &mut self,
        engine: &dyn SemanticEngine,
        include_builtin_vocab: bool,
    ) -> Result<Vec<PrecomputedTagVector>, SemanticError> {
        self.precompute_tag_vocabulary_cached(engine, include_builtin_vocab, &HashMap::new())
            .await
    }

    /// Like [`Self::precompute_tag_vocabulary`], but reuses any unit vectors already present in
    /// `cached_by_lower` (keyed by lowercase tag name) so previously embedded built-in or library
    /// tags are never recomputed.
    pub async fn precompute_tag_vocabulary_cached(
        &mut self,
        engine: &dyn SemanticEngine,
        include_builtin_vocab: bool,
        cached_by_lower: &HashMap<String, Vec<f32>>,
    ) -> Result<Vec<PrecomputedTagVector>, SemanticError> {
        let library_tags: Vec<String> =
            sqlx::query_scalar("SELECT name FROM library_tag ORDER BY name COLLATE NOCASE")
                .fetch_all(&mut self.db)
                .await
                .map_err(|err| SemanticError::Engine(err.to_string()))?;

        let mut seen_lower: HashSet<String> = HashSet::new();
        let mut candidates: Vec<(String, String, bool)> = Vec::new();
        for tag in library_tags {
            let trimmed = tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if seen_lower.insert(lower.clone()) {
                candidates.push((trimmed.to_owned(), lower, true));
            }
        }
        if include_builtin_vocab {
            for &tag in BUILTIN_TAG_VOCABULARY {
                let lower = tag.to_ascii_lowercase();
                if seen_lower.insert(lower.clone()) {
                    candidates.push((tag.to_owned(), lower, false));
                }
            }
        }

        let mut vectors = Vec::with_capacity(candidates.len());
        for (tag, lower, is_library_tag) in candidates {
            let vector_unit =
                if let Some(cached) = cached_by_lower.get(&lower).filter(|v| !v.is_empty()) {
                    cached.clone()
                } else {
                    let mut v = engine.embed_text_query(&tag)?;
                    l2_normalize(&mut v);
                    v
                };
            vectors.push(PrecomputedTagVector {
                tag,
                is_library_tag,
                vector_unit,
            });
        }
        Ok(vectors)
    }

    /// Score precomputed tag vectors against an asset's visual views or its best available
    /// modality while excluding tags already applied to the asset.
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
        let (is_model, vectors) = self.stored_tag_vectors(asset_id, model_id).await?;
        self.rank_tag_vectors(asset_id, is_model, &vectors, vocab, min_score, limit)
            .await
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

    /// Zero-shot tag suggestion for an asset that NEVER writes to the catalog database.
    /// Uses stored embeddings when available, or computes a transient in-memory embedding
    /// on the fly for unembedded assets.
    pub async fn suggest_tags_for_asset_read_only(
        &mut self,
        asset_id: Uuid,
        engine: &dyn SemanticEngine,
        include_builtin_vocab: bool,
        limit: usize,
    ) -> Result<Vec<TagSuggestion>, SemanticError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let vocab = self
            .precompute_tag_vocabulary(engine, include_builtin_vocab)
            .await?;
        if vocab.is_empty() {
            return Ok(Vec::new());
        }

        let (is_model, mut vectors) = self
            .stored_tag_vectors(asset_id, engine.model_id())
            .await
            .map_err(|error| SemanticError::Engine(error.to_string()))?;
        if vectors.is_empty() {
            let row = sqlx::query(
                "SELECT a.*,
                        COALESCE(d.notes, '') AS notes,
                        COALESCE(t.native_text, '') AS native_text,
                        COALESCE(t.ocr_text, '') AS ocr_text
                 FROM asset a
                 LEFT JOIN asset_details d ON d.asset_id = a.id
                 LEFT JOIN asset_text t ON t.asset_id = a.id
                 WHERE a.id = ?",
            )
            .bind(asset_id.as_bytes().as_slice())
            .fetch_optional(&mut self.db)
            .await
            .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let Some(row) = row else {
                return Ok(Vec::new());
            };
            let asset = read_asset(&row, self.managed_root.as_deref())
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            if asset.format.is_model() {
                return Ok(Vec::new());
            }
            let notes: String = row
                .try_get("notes")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let native_text: String = row
                .try_get("native_text")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
            let ocr_text: String = row
                .try_get("ocr_text")
                .map_err(|err| SemanticError::Engine(err.to_string()))?;

            let visual_provider = CoreVisualFrameProvider;
            let mut transient: Option<Vec<f32>> = None;
            if visual_provider.supports_format(asset.format)
                && let Ok(frames) = visual_provider.extract_frames(&asset.path, asset.format)
                && let Some(first) = frames.first()
                && let Ok(vec) = engine.embed_rgb8(&first.rgb, first.width, first.height)
                && !vec.is_empty()
            {
                transient = Some(vec);
            }
            if transient.is_none() {
                let tags: Vec<String> = sqlx::query_scalar(
                    "SELECT tag FROM asset_tag WHERE asset_id = ? ORDER BY tag COLLATE NOCASE",
                )
                .bind(asset_id.as_bytes().as_slice())
                .fetch_all(&mut self.db)
                .await
                .map_err(|err| SemanticError::Engine(err.to_string()))?;
                let (max_chars, overlap_chars, max_segments) = if engine.supports_long_text() {
                    (2_400, 200, 8)
                } else {
                    (240, 40, 4)
                };
                let chunks = build_asset_text_chunks(
                    &asset.display_name,
                    &tags,
                    &notes,
                    &native_text,
                    &ocr_text,
                    max_chars,
                    overlap_chars,
                    max_segments,
                );
                if let Some(first_chunk) = chunks.first()
                    && let Ok(vec) = engine.embed_text_document(&asset.display_name, first_chunk)
                    && !vec.is_empty()
                {
                    transient = Some(vec);
                }
            }
            let Some(vec) = transient else {
                return Ok(Vec::new());
            };
            vectors.push(QuantizedEmbedding::from_f32(&vec));
        }

        self.rank_tag_vectors(
            asset_id,
            is_model,
            &vectors,
            &vocab,
            engine.min_similarity_threshold(),
            limit,
        )
        .await
        .map_err(|error| SemanticError::Engine(error.to_string()))
    }

    async fn stored_tag_vectors(
        &mut self,
        asset_id: Uuid,
        model_id: &str,
    ) -> Result<(bool, Vec<QuantizedEmbedding>), Error> {
        let rows = sqlx::query(
            "SELECT e.vector, e.scale, e.modality, a.format
             FROM asset_embedding e JOIN asset a ON a.id = e.asset_id
             WHERE e.asset_id = ? AND e.model_id = ?
             ORDER BY CASE e.modality WHEN 'visual' THEN 0 WHEN 'audio' THEN 1 WHEN 'text' THEN 2 ELSE 3 END,
                      e.segment_index ASC
             LIMIT 16",
        )
        .bind(asset_id.as_bytes().as_slice())
        .bind(model_id)
        .fetch_all(&mut self.db)
        .await?;
        let Some(first) = rows.first() else {
            return Ok((false, Vec::new()));
        };
        let is_model = Format::from_id(first.try_get("format")?).is_some_and(Format::is_model);
        let preferred: &str = first.try_get("modality")?;
        let mut vectors = Vec::new();
        if is_model && preferred != "visual" {
            return Ok((true, vectors));
        }
        for row in &rows {
            if row.try_get::<&str, _>("modality")? != preferred {
                break;
            }
            vectors.push(QuantizedEmbedding {
                bytes: row.try_get("vector")?,
                scale: row.try_get::<f64, _>("scale")? as f32,
            });
            if preferred != "visual" {
                break;
            }
        }
        Ok((is_model, vectors))
    }

    async fn rank_tag_vectors(
        &mut self,
        asset_id: Uuid,
        is_model: bool,
        vectors: &[QuantizedEmbedding],
        vocab: &[PrecomputedTagVector],
        min_score: f32,
        limit: usize,
    ) -> Result<Vec<TagSuggestion>, Error> {
        if vectors.is_empty() {
            return Ok(Vec::new());
        }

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
            let tag = item.tag.to_ascii_lowercase();
            let generic_model_tag = is_model
                && !item.is_library_tag
                && matches!(tag.as_str(), "3d" | "mesh" | "render");
            if generic_model_tag || existing_lower.contains(&tag) {
                continue;
            }
            let score = vectors
                .iter()
                .map(|vector| {
                    cosine_similarity_f32_i8(&item.vector_unit, &vector.bytes, vector.scale)
                })
                .fold(f32::NEG_INFINITY, f32::max);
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

#[allow(clippy::too_many_arguments)]
async fn replace_asset_embeddings(
    tx: &mut sqlx::SqliteConnection,
    asset_id: Uuid,
    modality: EmbeddingModality,
    model_id: &str,
    segments: &[(i64, String, QuantizedEmbedding)],
    content_sha256: Option<&[u8; 32]>,
    updated_at_unix_ms: i64,
) -> Result<(), Error> {
    // Replace the full segment set atomically so sparse segment indices (e.g. frames 1 and 2
    // when frame 0 failed) are preserved without index-count truncation bugs.
    sqlx::query(
        "DELETE FROM asset_embedding
         WHERE asset_id = ? AND modality = ? AND model_id = ?",
    )
    .bind(asset_id.as_bytes().as_slice())
    .bind(modality.as_str())
    .bind(model_id)
    .execute(&mut *tx)
    .await?;

    for (seg_idx, seg_ref, q) in segments {
        upsert_embedding(
            tx,
            asset_id,
            modality,
            *seg_idx,
            seg_ref,
            model_id,
            q,
            content_sha256,
            updated_at_unix_ms,
        )
        .await?;
    }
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

/// Allocate semantic text chunks across all nonempty sources (`tags + notes`, `native_text`,
/// `ocr_text`) so a long earlier source cannot crowd out OCR text from the chunk budget.
#[allow(clippy::too_many_arguments)]
fn build_asset_text_chunks(
    display_name: &str,
    tags: &[String],
    notes: &str,
    native_text: &str,
    ocr_text: &str,
    max_chars: usize,
    overlap_chars: usize,
    max_segments: usize,
) -> Vec<String> {
    if max_segments == 0 {
        return Vec::new();
    }
    let mut meta_parts: Vec<String> = Vec::new();
    if !tags.is_empty() {
        meta_parts.push(format!("tags: {}", tags.join(", ")));
    }
    let notes_trim = notes.trim();
    if !notes_trim.is_empty() {
        meta_parts.push(notes_trim.chars().take(8_000).collect());
    }
    let meta_source = meta_parts.join("\n");
    let native_source: String = native_text.trim().chars().take(16_000).collect();
    let ocr_source: String = ocr_text.trim().chars().take(16_000).collect();

    let sources: Vec<String> = [meta_source, native_source, ocr_source]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();

    if sources.is_empty() {
        return if !display_name.trim().is_empty() {
            vec![String::new()]
        } else {
            Vec::new()
        };
    }

    if sources.len() == 1 {
        return chunk_text_segments(&sources[0], max_chars, overlap_chars, max_segments);
    }

    // If all sources fit comfortably inside a single chunk, keep them together as one chunk.
    let combined = sources.join("\n");
    if combined.chars().count() <= max_chars {
        return vec![combined];
    }

    // Otherwise reserve at least one chunk slot for every nonempty source, then distribute
    // remaining slots to sources that still have additional chunks.
    let per_source_chunks: Vec<Vec<String>> = sources
        .iter()
        .map(|src| chunk_text_segments(src, max_chars, overlap_chars, max_segments))
        .collect();

    let mut quotas: Vec<usize> = per_source_chunks
        .iter()
        .map(|chunks| usize::from(!chunks.is_empty()))
        .collect();
    let mut used: usize = quotas.iter().sum();

    while used < max_segments {
        let mut grew = false;
        for (idx, chunks) in per_source_chunks.iter().enumerate() {
            if used >= max_segments {
                break;
            }
            if quotas[idx] < chunks.len() {
                quotas[idx] += 1;
                used += 1;
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }

    let mut out = Vec::with_capacity(used.min(max_segments));
    for (chunks, quota) in per_source_chunks.into_iter().zip(quotas) {
        for chunk in chunks.into_iter().take(quota) {
            if out.len() >= max_segments {
                break;
            }
            out.push(chunk);
        }
    }
    out
}

fn compute_text_snapshot_hash(
    display_name: &str,
    tags: &[String],
    notes: &str,
    native_text: &str,
    ocr_text: &str,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for field in [display_name, notes, native_text, ocr_text] {
        hasher.update((field.len() as u64).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    hasher.update((tags.len() as u64).to_le_bytes());
    for tag in tags {
        hasher.update((tag.len() as u64).to_le_bytes());
        hasher.update(tag.as_bytes());
    }
    hasher.finalize().into()
}

async fn current_text_snapshot_hash(
    tx: &mut sqlx::SqliteConnection,
    asset_id: Uuid,
) -> Result<Option<[u8; 32]>, Error> {
    let row = sqlx::query(
        "SELECT a.display_name,
                COALESCE(d.notes, '') AS notes,
                COALESCE(t.native_text, '') AS native_text,
                COALESCE(t.ocr_text, '') AS ocr_text
         FROM asset a
         LEFT JOIN asset_details d ON d.asset_id = a.id
         LEFT JOIN asset_text t ON t.asset_id = a.id
         WHERE a.id = ?",
    )
    .bind(asset_id.as_bytes().as_slice())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let display_name: String = row.try_get("display_name")?;
    let notes: String = row.try_get("notes")?;
    let native_text: String = row.try_get("native_text")?;
    let ocr_text: String = row.try_get("ocr_text")?;
    let tags: Vec<String> = sqlx::query_scalar(
        "SELECT tag FROM asset_tag WHERE asset_id = ? ORDER BY tag COLLATE NOCASE",
    )
    .bind(asset_id.as_bytes().as_slice())
    .fetch_all(&mut *tx)
    .await?;
    Ok(Some(compute_text_snapshot_hash(
        &display_name,
        &tags,
        &notes,
        &native_text,
        &ocr_text,
    )))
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
    Some(hasher.finalize().into())
}
