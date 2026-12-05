use crate::phase1::{file_fingerprint, write_stage_state};
use crate::search::{SearchMode, SmartFolderRules, parse_search_query};
use crate::semantic::{
    BUILTIN_TAG_VOCABULARY, EmbeddingModality, InMemoryVectorIndex, QuantizedEmbedding,
    STAGE_SEMANTIC_AUDIO, STAGE_SEMANTIC_TEXT, STAGE_SEMANTIC_VISUAL, SemanticEngine,
    SemanticError, StoredEmbedding, cosine_similarity_f32_i8, decode_asset_rgb8_for_embedding,
    is_visual_embedding_eligible, l2_normalize,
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SemanticEmbedReport {
    pub visual_embedded: usize,
    pub text_embedded: usize,
    pub reused_by_hash: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticStats {
    pub model_id: String,
    pub visual_count: u64,
    pub text_count: u64,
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
    /// Return counts of stored visual/text embeddings and pending assets for `model_id`.
    pub async fn semantic_stats(&mut self, model_id: &str) -> Result<SemanticStats, Error> {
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

        let pending_assets = self.semantic_pending_count(model_id).await?;
        Ok(SemanticStats {
            model_id: model_id.to_owned(),
            visual_count: visual_count.max(0) as u64,
            text_count: text_count.max(0) as u64,
            pending_assets,
        })
    }

    /// Count non-trashed assets that still need visual or text semantic indexing for `model_id`.
    pub async fn semantic_pending_count(&mut self, model_id: &str) -> Result<u64, Error> {
        let rows = sqlx::query(
            "SELECT a.format,
                    (sv.asset_id IS NOT NULL AND sv.engine = ?) AS has_visual,
                    (st.asset_id IS NOT NULL AND st.engine = ?) AS has_text
             FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_stage_state sv ON sv.asset_id = a.id AND sv.stage = ?
             LEFT JOIN asset_stage_state st ON st.asset_id = a.id AND st.stage = ?
             WHERE COALESCE(s.trashed, 0) = 0",
        )
        .bind(model_id)
        .bind(model_id)
        .bind(STAGE_SEMANTIC_VISUAL)
        .bind(STAGE_SEMANTIC_TEXT)
        .fetch_all(&mut self.db)
        .await?;

        let mut pending = 0u64;
        for row in rows {
            let format_str: String = row.try_get("format")?;
            let has_visual = row.try_get::<i64, _>("has_visual")? != 0;
            let has_text = row.try_get::<i64, _>("has_text")? != 0;
            let visual_needed = crate::Format::from_id(&format_str)
                .map(is_visual_embedding_eligible)
                .unwrap_or(false)
                && !has_visual;
            if visual_needed || !has_text {
                pending += 1;
            }
        }
        Ok(pending)
    }

    /// Compute and store visual and/or text embeddings for a single asset.
    /// Reuses an existing visual embedding when another asset shares the exact SHA-256 content hash.
    pub async fn embed_asset(
        &mut self,
        id: Uuid,
        engine: &dyn SemanticEngine,
    ) -> Result<SemanticEmbedReport, Error> {
        let row = sqlx::query(
            "SELECT a.*,
                    COALESCE(d.notes, '') AS notes,
                    COALESCE(t.native_text, '') AS native_text,
                    COALESCE(t.ocr_text, '') AS ocr_text,
                    (sv.asset_id IS NOT NULL AND sv.engine = ?) AS has_visual,
                    (st.asset_id IS NOT NULL AND st.engine = ?) AS has_text
             FROM asset a
             LEFT JOIN asset_details d ON d.asset_id = a.id
             LEFT JOIN asset_text t ON t.asset_id = a.id
             LEFT JOIN asset_stage_state sv ON sv.asset_id = a.id AND sv.stage = ?
             LEFT JOIN asset_stage_state st ON st.asset_id = a.id AND st.stage = ?
             WHERE a.id = ?",
        )
        .bind(engine.model_id())
        .bind(engine.model_id())
        .bind(STAGE_SEMANTIC_VISUAL)
        .bind(STAGE_SEMANTIC_TEXT)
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

        // 1) Visual embedding (only for eligible raster/PDF assets when missing or stale).
        let mut visual_quant: Option<QuantizedEmbedding> = None;
        let mut mark_visual_stage = false;
        if is_visual_embedding_eligible(asset.format) && !has_visual {
            if let Some(reused) = self
                .find_cached_embedding_by_sha256(
                    model_id,
                    EmbeddingModality::Visual,
                    &asset.sha256_at_import,
                )
                .await?
            {
                visual_quant = Some(reused);
                mark_visual_stage = true;
                report.visual_embedded += 1;
                report.reused_by_hash += 1;
            } else {
                match decode_asset_rgb8_for_embedding(&asset.path, asset.format) {
                    Ok(Some((rgb, w, h))) => {
                        match engine.embed_rgb8(&rgb, w, h) {
                            Ok(vec) if !vec.is_empty() => {
                                visual_quant = Some(QuantizedEmbedding::from_f32(&vec));
                                mark_visual_stage = true;
                                report.visual_embedded += 1;
                            }
                            Ok(_) | Err(_) => {
                                // Mark stage done so permanently undecodable/corrupt files
                                // do not spin forever in background indexing.
                                mark_visual_stage = true;
                                report.skipped += 1;
                            }
                        }
                    }
                    Ok(None) | Err(_) => {
                        mark_visual_stage = true;
                        report.skipped += 1;
                    }
                }
            }
        }

        // 2) Text embedding (separated from visual so OCR/tag/note edits never invalidate visual).
        let mut text_quant: Option<QuantizedEmbedding> = None;
        let mut mark_text_stage = false;
        if !has_text {
            let body = compose_asset_text_body(&tags, &notes, &native_text, &ocr_text);
            let has_meaningful_text = !body.is_empty() || !asset.display_name.trim().is_empty();
            if has_meaningful_text {
                match engine.embed_text_document(&asset.display_name, &body) {
                    Ok(vec) if !vec.is_empty() => {
                        text_quant = Some(QuantizedEmbedding::from_f32(&vec));
                        mark_text_stage = true;
                        report.text_embedded += 1;
                    }
                    Ok(_) | Err(_) => {
                        mark_text_stage = true;
                        report.skipped += 1;
                    }
                }
            } else {
                mark_text_stage = true;
            }
        }

        if !mark_visual_stage && !mark_text_stage {
            return Ok(report);
        }

        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(q) = visual_quant {
            upsert_embedding(
                &mut tx,
                id,
                EmbeddingModality::Visual,
                0,
                "",
                model_id,
                &q,
                Some(&asset.sha256_at_import),
                now_ms,
            )
            .await?;
        }
        if mark_visual_stage {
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

        if let Some(q) = text_quant {
            upsert_embedding(
                &mut tx,
                id,
                EmbeddingModality::Text,
                0,
                "",
                model_id,
                &q,
                None,
                now_ms,
            )
            .await?;
        }
        if mark_text_stage {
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
        tx.commit().await?;

        Ok(report)
    }

    /// Incrementally compute semantic embeddings for up to `limit` pending non-trashed assets.
    /// Returns the number of assets processed.
    pub async fn embed_unindexed(
        &mut self,
        engine: &dyn SemanticEngine,
        limit: usize,
    ) -> Result<usize, Error> {
        if limit == 0 {
            return Ok(0);
        }
        let model_id = engine.model_id();
        let rows = sqlx::query(
            "SELECT a.id, a.format,
                    (sv.asset_id IS NOT NULL AND sv.engine = ?) AS has_visual,
                    (st.asset_id IS NOT NULL AND st.engine = ?) AS has_text
             FROM asset a
             LEFT JOIN asset_state s ON s.asset_id = a.id
             LEFT JOIN asset_stage_state sv ON sv.asset_id = a.id AND sv.stage = ?
             LEFT JOIN asset_stage_state st ON st.asset_id = a.id AND st.stage = ?
             WHERE COALESCE(s.trashed, 0) = 0
             ORDER BY a.imported_at_unix_ms DESC, a.display_name ASC",
        )
        .bind(model_id)
        .bind(model_id)
        .bind(STAGE_SEMANTIC_VISUAL)
        .bind(STAGE_SEMANTIC_TEXT)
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
            let visual_needed = crate::Format::from_id(&format_str)
                .map(is_visual_embedding_eligible)
                .unwrap_or(false)
                && !has_visual;
            if visual_needed || !has_text {
                targets.push(read_id(&row)?);
            }
        }

        let mut processed = 0usize;
        for id in targets {
            let _ = self.embed_asset(id, engine).await?;
            processed += 1;
        }
        Ok(processed)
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
             ORDER BY CASE modality WHEN 'visual' THEN 0 WHEN 'text' THEN 1 ELSE 2 END,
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
    /// text embeddings via Reciprocal Rank Fusion (RRF, `k = 60`), while honoring all structured
    /// filters in `SmartFolderRules` (`colors`, `tags`, `formats`, `rating`, `orientation`, etc.).
    pub async fn find_hybrid(
        &mut self,
        rules: &SmartFolderRules,
        mode: SearchMode,
        query_vector: Option<&[f32]>,
        model_id: Option<&str>,
        min_similarity: f32,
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

        let vis_ranked: Vec<(Uuid, f32)> = index
            .search_f32(
                &query_unit,
                Some(EmbeddingModality::Visual),
                min_similarity,
                0,
            )
            .into_iter()
            .filter(|(id, _)| candidate_map.contains_key(id))
            .collect();
        let txt_ranked: Vec<(Uuid, f32)> = index
            .search_f32(
                &query_unit,
                Some(EmbeddingModality::Text),
                min_similarity,
                0,
            )
            .into_iter()
            .filter(|(id, _)| candidate_map.contains_key(id))
            .collect();

        if mode == SearchMode::Semantic {
            let mut best: HashMap<Uuid, f32> = HashMap::new();
            for (id, score) in vis_ranked.into_iter().chain(txt_ranked) {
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

        // Hybrid RRF fusion: combine FTS5 keyword rank + visual semantic rank + text semantic rank.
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
             ORDER BY CASE modality WHEN 'visual' THEN 0 WHEN 'text' THEN 1 ELSE 2 END,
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

    async fn find_cached_embedding_by_sha256(
        &mut self,
        model_id: &str,
        modality: EmbeddingModality,
        sha256: &[u8; 32],
    ) -> Result<Option<QuantizedEmbedding>, Error> {
        let row = sqlx::query(
            "SELECT vector, scale
             FROM asset_embedding
             WHERE model_id = ? AND modality = ? AND content_sha256 = ?
             LIMIT 1",
        )
        .bind(model_id)
        .bind(modality.as_str())
        .bind(sha256.as_slice())
        .fetch_optional(&mut self.db)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let bytes: Vec<u8> = row.try_get("vector")?;
        let scale: f64 = row.try_get("scale")?;
        Ok(Some(QuantizedEmbedding {
            bytes,
            scale: scale as f32,
        }))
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
        parts.push(notes.to_owned());
    }
    let native = native_text.trim();
    if !native.is_empty() {
        parts.push(native.chars().take(4000).collect());
    }
    let ocr = ocr_text.trim();
    if !ocr.is_empty() {
        parts.push(ocr.chars().take(4000).collect());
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
