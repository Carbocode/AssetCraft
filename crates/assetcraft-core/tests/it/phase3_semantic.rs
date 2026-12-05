use crate::common::{CATALOG, Fixture};
use assetcraft::{
    Added, Appearance, Catalog, ColorFilter, EmbeddingModality, LibraryKind, MetadataEdit,
    QuantizedEmbedding, SearchMode, SemanticEngine, SemanticError, SmartFolderRules,
    cosine_similarity_f32_i8, cosine_similarity_i8_pair, l2_normalize,
};
use futures_executor::block_on;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

fn make_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                if crc & 1 != 0 {
                    crc = (crc >> 1) ^ 0xedb8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }
    fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        let mut crc_input = Vec::with_capacity(4 + payload.len());
        crc_input.extend_from_slice(kind);
        crc_input.extend_from_slice(payload);
        out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    }

    let mut raw = Vec::with_capacity((h as usize) * (1 + (w as usize) * 4));
    for _ in 0..h {
        raw.push(0);
        raw.extend(std::iter::repeat_n(rgba, w as usize).flatten());
    }

    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut encoder, &raw).unwrap();
    let compressed = encoder.finish().unwrap();

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.push(8);
    ihdr.push(6);
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &compressed);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

/// Deterministic 4-dimensional mock semantic engine for fast, offline CI tests.
/// Axis 0 = warm/red/sunset, Axis 1 = green/forest/nature, Axis 2 = blue/ocean/sky, Axis 3 = document/invoice/text.
struct MockSemanticEngine {
    id: &'static str,
    visual_calls: AtomicUsize,
    text_calls: AtomicUsize,
}

impl MockSemanticEngine {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            visual_calls: AtomicUsize::new(0),
            text_calls: AtomicUsize::new(0),
        }
    }

    fn visual_calls(&self) -> usize {
        self.visual_calls.load(Ordering::Relaxed)
    }

    fn text_calls(&self) -> usize {
        self.text_calls.load(Ordering::Relaxed)
    }
}

impl SemanticEngine for MockSemanticEngine {
    fn model_id(&self) -> &str {
        self.id
    }

    fn dim(&self) -> usize {
        4
    }

    fn min_similarity_threshold(&self) -> f32 {
        0.5
    }

    fn embed_rgb8(&self, rgb: &[u8], width: u32, height: u32) -> Result<Vec<f32>, SemanticError> {
        self.visual_calls.fetch_add(1, Ordering::Relaxed);
        let n = (width as usize * height as usize).max(1) as f32;
        let (mut r, mut g, mut b) = (0.0f32, 0.0f32, 0.0f32);
        for px in rgb.chunks_exact(3) {
            r += f32::from(px[0]) / 255.0;
            g += f32::from(px[1]) / 255.0;
            b += f32::from(px[2]) / 255.0;
        }
        let mut v = vec![r / n, g / n, b / n, 0.02];
        l2_normalize(&mut v);
        Ok(v)
    }

    fn embed_text_query(&self, query: &str) -> Result<Vec<f32>, SemanticError> {
        self.text_calls.fetch_add(1, Ordering::Relaxed);
        let lower = query.to_ascii_lowercase();
        let mut v = vec![0.01f32, 0.01, 0.01, 0.01];
        if lower.contains("red") || lower.contains("sunset") || lower.contains("tramonto") {
            v[0] += 1.0;
        }
        if lower.contains("green") || lower.contains("forest") || lower.contains("natura") {
            v[1] += 1.0;
        }
        if lower.contains("blue") || lower.contains("ocean") || lower.contains("mare") {
            v[2] += 1.0;
        }
        if lower.contains("invoice") || lower.contains("fattura") || lower.contains("document") {
            v[3] += 1.0;
        }
        l2_normalize(&mut v);
        Ok(v)
    }
}

#[test]
fn quantized_int8_roundtrip_preserves_cosine_similarity() {
    let mut a = vec![0.6f32, -0.3, 0.7, 0.1, -0.5, 0.2, 0.4, -0.1];
    let mut b = vec![0.5f32, -0.2, 0.8, 0.0, -0.4, 0.1, 0.3, -0.2];
    l2_normalize(&mut a);
    l2_normalize(&mut b);
    let exact: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();

    let qa = QuantizedEmbedding::from_f32(&a);
    let qb = QuantizedEmbedding::from_f32(&b);
    let sim_f32_i8 = cosine_similarity_f32_i8(&a, &qb.bytes, qb.scale);
    let sim_i8_i8 = cosine_similarity_i8_pair(&qa.bytes, qa.scale, &qb.bytes, qb.scale);

    assert!((exact - sim_f32_i8).abs() < 0.02);
    assert!((exact - sim_i8_i8).abs() < 0.02);
}

#[test]
fn phase3_semantic_indexing_hybrid_rrf_similar_and_tags_work_on_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let red_path = fixture.0.join("red_photo.png");
        let red_copy_path = fixture.0.join("red_duplicate.png");
        let green_path = fixture.0.join("forest_scene.png");
        let blue_path = fixture.0.join("ocean_view.png");

        let red_bytes = make_solid_png(16, 16, [240, 20, 20, 255]);
        fs::write(&red_path, &red_bytes).unwrap();
        fs::write(&red_copy_path, &red_bytes).unwrap();
        fs::write(&green_path, make_solid_png(16, 16, [20, 230, 20, 255])).unwrap();
        fs::write(&blue_path, make_solid_png(16, 16, [20, 20, 240, 255])).unwrap();

        let catalog_path = if kind == LibraryKind::Managed {
            let package = fixture.0.join("Phase3.assetcraft");
            fs::create_dir(&package).unwrap();
            package.join(CATALOG)
        } else {
            fixture.0.join(CATALOG)
        };
        let engine = MockSemanticEngine::new("mock-semantic-v1");

        block_on(async {
            let mut catalog = Catalog::create_with_kind(
                &catalog_path,
                "SemanticTest",
                &Appearance::default(),
                kind,
            )
            .await
            .unwrap();
            let outcomes = catalog
                .add(&[
                    red_path.clone(),
                    red_copy_path.clone(),
                    green_path.clone(),
                    blue_path.clone(),
                ])
                .await
                .unwrap();
            let ids: Vec<_> = outcomes
                .into_iter()
                .map(|o| match o {
                    Added::Imported(a) | Added::Existing(a) => a.id,
                    Added::Rejected { error, .. } => panic!("unexpected reject: {error}"),
                })
                .collect();
            let red_id = ids[0];
            let green_id = ids[2];
            let blue_id = ids[3];

            catalog.index_unindexed(100).await.unwrap();
            catalog.create_tag("sunset").await.unwrap();
            catalog.create_tag("ocean").await.unwrap();
            catalog.create_tag("forest").await.unwrap();

            // Embed all assets; red_duplicate shares exact SHA-256 with red_photo so visual
            // inference should be skipped via content_sha256 reuse!
            assert_eq!(
                catalog
                    .semantic_pending_count(engine.model_id())
                    .await
                    .unwrap(),
                4
            );
            let processed = catalog.embed_unindexed(&engine, 10).await.unwrap();
            assert_eq!(processed, 4);
            assert_eq!(
                catalog
                    .semantic_pending_count(engine.model_id())
                    .await
                    .unwrap(),
                0
            );
            // Only 3 visual inferences for 4 images because red_duplicate reused red_photo by SHA-256!
            assert_eq!(engine.visual_calls(), 3);

            let stats = catalog.semantic_stats(engine.model_id()).await.unwrap();
            assert_eq!(stats.visual_count, 4);
            assert_eq!(stats.text_count, 4);

            // 1) Hybrid RRF search with an Italian concept query ("tramonto") that does NOT appear
            // in any filename or tag: Keyword mode returns 0, Hybrid/Semantic returns red assets first!
            let q_vec = engine.embed_text_query("tramonto").unwrap();
            let rules = SmartFolderRules {
                query: "tramonto".to_owned(),
                ..SmartFolderRules::default()
            };
            let kw_only = catalog
                .find_hybrid(
                    &rules,
                    SearchMode::Keyword,
                    Some(&q_vec),
                    Some(engine.model_id()),
                    engine.min_similarity_threshold(),
                )
                .await
                .unwrap();
            assert!(kw_only.is_empty());

            let hybrid = catalog
                .find_hybrid(
                    &rules,
                    SearchMode::Hybrid,
                    Some(&q_vec),
                    Some(engine.model_id()),
                    engine.min_similarity_threshold(),
                )
                .await
                .unwrap();
            assert!(!hybrid.is_empty());
            assert!(
                hybrid[0].0.display_name.starts_with("red_"),
                "expected red asset at rank #1 for 'tramonto', got {}",
                hybrid[0].0.display_name
            );

            // Hybrid search MUST respect structured filters (e.g., green color filter excludes red).
            let green_filtered_rules = SmartFolderRules {
                query: "tramonto".to_owned(),
                colors: vec![ColorFilter::from_hex("#14e614", 0.2).unwrap()],
                ..SmartFolderRules::default()
            };
            let filtered = catalog
                .find_hybrid(
                    &green_filtered_rules,
                    SearchMode::Hybrid,
                    Some(&q_vec),
                    Some(engine.model_id()),
                    engine.min_similarity_threshold(),
                )
                .await
                .unwrap();
            assert!(filtered.is_empty());

            // 2) Reverse image search ("Find similar"): red_photo's closest match is red_duplicate!
            let similar = catalog
                .find_similar_assets(red_id, engine.model_id(), 5)
                .await
                .unwrap();
            assert!(!similar.is_empty());
            assert_eq!(similar[0].asset.display_name, "red_duplicate.png");
            assert!(similar[0].score > 0.95);

            // 3) Zero-shot tag suggestions: blue_id should suggest "ocean" as #1 library tag.
            let suggestions = catalog
                .suggest_tags_for_asset(blue_id, &engine, true, 5)
                .await
                .unwrap();
            assert!(!suggestions.is_empty());
            assert_eq!(suggestions[0].tag, "ocean");
            assert!(suggestions[0].is_library_tag);

            // Once applied, "ocean" must no longer be suggested for blue_id.
            catalog
                .edit_metadata(
                    &[blue_id],
                    &MetadataEdit::Tags {
                        add: vec!["ocean".to_owned()],
                        remove: Vec::new(),
                    },
                )
                .await
                .unwrap();
            let suggestions_after = catalog
                .suggest_tags_for_asset(blue_id, &engine, true, 5)
                .await
                .unwrap();
            assert!(
                suggestions_after.iter().all(|s| s.tag != "ocean"),
                "already-applied tag should be excluded from suggestions"
            );

            // 4) Updating OCR text on green_id MUST invalidate ONLY semantic_text, NOT semantic_visual!
            let vis_before = engine.visual_calls();
            let txt_before = engine.text_calls();
            catalog
                .set_asset_ocr_text(green_id, "Fattura 2026 documento fiscale")
                .await
                .unwrap();
            assert_eq!(
                catalog
                    .semantic_pending_count(engine.model_id())
                    .await
                    .unwrap(),
                1
            );
            let re_embedded = catalog.embed_unindexed(&engine, 10).await.unwrap();
            assert_eq!(re_embedded, 1);
            assert_eq!(
                engine.visual_calls(),
                vis_before,
                "OCR update must NOT recompute visual embedding"
            );
            assert_eq!(
                engine.text_calls(),
                txt_before + 1,
                "OCR update must recompute text embedding"
            );

            // Semantic search for "fattura" now finds green_id via its updated text embedding!
            let inv_vec = engine.embed_text_query("fattura").unwrap();
            let inv_hits = catalog
                .find_similar_to_vector(
                    &inv_vec,
                    engine.model_id(),
                    Some(EmbeddingModality::Text),
                    0.5,
                    5,
                )
                .await
                .unwrap();
            assert_eq!(inv_hits[0].asset.id, green_id);

            // 5) Model ID isolation: switching to another model sees all 4 assets as pending
            // without deleting the first model's embeddings.
            let engine_b = MockSemanticEngine::new("mock-semantic-v2");
            assert_eq!(
                catalog
                    .semantic_pending_count(engine_b.model_id())
                    .await
                    .unwrap(),
                4
            );
            assert_eq!(
                catalog
                    .semantic_stats(engine.model_id())
                    .await
                    .unwrap()
                    .visual_count,
                4
            );

            // 6) File mutation + reconcile_library() invalidates semantic stages on BOTH Linked and Managed.
            let stored_path = catalog
                .find("")
                .await
                .unwrap()
                .into_iter()
                .find(|a| a.id == blue_id)
                .unwrap()
                .path;
            // Change file size so (file_size, file_mtime_ms) fingerprint definitely changes.
            fs::write(&stored_path, make_solid_png(24, 24, [240, 20, 20, 255])).unwrap();
            let rec = catalog.reconcile_library().await.unwrap();
            assert_eq!(rec.stale_semantic, 1);
            assert_eq!(
                catalog
                    .semantic_pending_count(engine.model_id())
                    .await
                    .unwrap(),
                1
            );

            // Reset clears embeddings cleanly for one model.
            catalog
                .reset_semantic(Some(engine.model_id()))
                .await
                .unwrap();
            assert_eq!(
                catalog
                    .semantic_stats(engine.model_id())
                    .await
                    .unwrap()
                    .visual_count,
                0
            );
            assert_eq!(
                catalog
                    .semantic_pending_count(engine.model_id())
                    .await
                    .unwrap(),
                4
            );

            catalog.close().await.unwrap();
        });
    }
}
