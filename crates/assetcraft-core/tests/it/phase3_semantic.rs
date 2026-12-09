use crate::common::{CATALOG, Fixture};
use assetcraft::{
    Added, Appearance, AssetView, AudioPcmProvider, AudioSegment, Catalog, ColorFilter,
    ComputeDevicePreference, EmbeddingModality, Format, LibraryKind, MetadataEdit,
    NoopAudioProvider, PrecomputedTagVector, QuantizedEmbedding, SearchMode, SemanticEngine,
    SemanticError, SemanticThresholds, SmartFolderRules, VisualFrame, VisualFrameProvider,
    chunk_text_segments, compute_gemma4_log_mel_16k, cosine_similarity_f32_i8,
    cosine_similarity_i8_pair, l2_normalize, probe_compute_devices, select_compute_device,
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

fn make_solid_bmp(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let row_bytes = w as usize * 3;
    let padded = row_bytes.div_ceil(4) * 4;
    let image_size = padded * h as usize;
    let file_size = 54 + image_size;
    let mut out = Vec::with_capacity(file_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(image_size as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let pad = padded - row_bytes;
    for _ in 0..h {
        for _ in 0..w {
            out.extend_from_slice(&[rgb[2], rgb[1], rgb[0]]);
        }
        out.extend(std::iter::repeat_n(0, pad));
    }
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
        for px in rgb.as_chunks::<3>().0 {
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

            // Relative cutoff & separate per-modality thresholds drop weak noisy tail matches.
            let strict_thresholds = SemanticThresholds {
                min_visual: 0.5,
                min_text: 0.99,
                min_audio: 1.0,
                relative_cutoff: 0.85,
            };
            let strict_hits = catalog
                .find_hybrid_with_thresholds(
                    &rules,
                    SearchMode::Hybrid,
                    Some(&q_vec),
                    Some(engine.model_id()),
                    strict_thresholds,
                )
                .await
                .unwrap();
            assert_eq!(strict_hits.len(), 2);
            assert!(
                strict_hits
                    .iter()
                    .all(|(a, _)| a.display_name.starts_with("red_")),
                "strict per-modality thresholds must keep only genuine red matches"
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
            // Leave a pending OCR refresh so reconcile also invalidates text vectors that may
            // already encode the stored OCR text.
            catalog.mark_ocr_stale().await.unwrap();
            // Change file size so (file_size, file_mtime_ms) fingerprint definitely changes.
            fs::write(&stored_path, make_solid_png(24, 24, [240, 20, 20, 255])).unwrap();
            let rec = catalog.reconcile_library().await.unwrap();
            assert_eq!(rec.stale_semantic, 1);
            assert_eq!(
                catalog
                    .semantic_stats(engine.model_id())
                    .await
                    .unwrap()
                    .text_count,
                3,
                "OCR invalidation must also drop text vectors derived from the cleared OCR"
            );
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

fn make_minimal_wav_pcm16(sample_rate: u32, num_samples: usize) -> Vec<u8> {
    let data_bytes = (num_samples * 2) as u32;
    let riff_size = 36 + data_bytes;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..num_samples {
        let t = (i as f32) / (sample_rate as f32);
        let s = (2.0 * std::f32::consts::PI * 440.0 * t).sin();
        let sample = (s * 16_000.0) as i16;
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// Multimodal mock engine supporting long text chunking and audio embeddings.
/// Axis 0 = red/sunset, Axis 1 = green/forest, Axis 2 = blue/ocean, Axis 3 = invoice/doc, Axis 4 = audio/music.
struct MultimodalMockEngine;

impl SemanticEngine for MultimodalMockEngine {
    fn model_id(&self) -> &str {
        "mock-multimodal-v1"
    }

    fn dim(&self) -> usize {
        5
    }

    fn min_similarity_threshold(&self) -> f32 {
        0.5
    }

    fn supports_long_text(&self) -> bool {
        true
    }

    fn supports_audio(&self) -> bool {
        true
    }

    fn embed_rgb8(&self, rgb: &[u8], width: u32, height: u32) -> Result<Vec<f32>, SemanticError> {
        let n = (width as usize * height as usize).max(1) as f32;
        let (mut r, mut g, mut b) = (0.0f32, 0.0f32, 0.0f32);
        for px in rgb.as_chunks::<3>().0 {
            r += f32::from(px[0]) / 255.0;
            g += f32::from(px[1]) / 255.0;
            b += f32::from(px[2]) / 255.0;
        }
        let mut v = vec![r / n, g / n, b / n, 0.01, 0.01];
        l2_normalize(&mut v);
        Ok(v)
    }

    fn embed_text_query(&self, query: &str) -> Result<Vec<f32>, SemanticError> {
        let lower = query.to_ascii_lowercase();
        let mut v = vec![0.01f32, 0.01, 0.01, 0.01, 0.01];
        if lower.contains("red") || lower.contains("sunset") {
            v[0] += 1.0;
        }
        if lower.contains("green") || lower.contains("forest") {
            v[1] += 1.0;
        }
        if lower.contains("blue") || lower.contains("ocean") {
            v[2] += 1.0;
        }
        if lower.contains("invoice") || lower.contains("fattura") {
            v[3] += 1.0;
        }
        if lower.contains("guitar") || lower.contains("chitarra") || lower.contains("music") {
            v[4] += 1.0;
        }
        l2_normalize(&mut v);
        Ok(v)
    }

    fn embed_audio_pcm16k(&self, pcm_16k: &[f32]) -> Result<Vec<f32>, SemanticError> {
        if pcm_16k.is_empty() {
            return Err(SemanticError::Engine("empty audio".to_owned()));
        }
        let mut v = vec![0.01f32, 0.01, 0.01, 0.01, 1.0];
        l2_normalize(&mut v);
        Ok(v)
    }
}

struct MultiFrameVisualProvider;

impl VisualFrameProvider for MultiFrameVisualProvider {
    fn supports_format(&self, format: Format) -> bool {
        format == Format::Png
    }

    fn extract_frames(
        &self,
        _path: &std::path::Path,
        _format: Format,
    ) -> Result<Vec<VisualFrame>, SemanticError> {
        // Simulate a 3-keyframe sequence where frame 0 is red, frame 1 is green, frame 2 is blue.
        let make_frame = |rgb: [u8; 3], tag: &str| VisualFrame {
            rgb: rgb.repeat(16),
            width: 4,
            height: 4,
            segment_ref: tag.to_owned(),
        };
        Ok(vec![
            make_frame([240, 10, 10], "t=0:01"),
            make_frame([10, 240, 10], "t=0:05"),
            make_frame([10, 10, 240], "t=0:10"),
        ])
    }
}

struct ModelVisualProvider {
    prefix: Option<&'static str>,
}

impl VisualFrameProvider for ModelVisualProvider {
    fn supports_format(&self, format: Format) -> bool {
        format == Format::Obj
    }

    fn rendition_prefix(&self, _format: Format) -> Option<&'static str> {
        self.prefix
    }

    fn extract_frames(
        &self,
        path: &std::path::Path,
        _format: Format,
    ) -> Result<Vec<VisualFrame>, SemanticError> {
        let frame = |rgb: [u8; 3], segment_ref| VisualFrame {
            rgb: rgb.repeat(16),
            width: 4,
            height: 4,
            segment_ref,
        };
        if let Some(prefix) = self.prefix {
            assert!(path.parent().unwrap().join("shell.mtl").is_file());
            Ok(vec![
                frame([245, 0, 0], format!("{prefix}1")),
                frame([0, 0, 245], format!("{prefix}2")),
            ])
        } else {
            Ok(vec![frame([245, 0, 0], String::new())])
        }
    }
}

#[test]
fn model_tag_suggestions_refresh_previous_views_and_score_the_subject() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let source_folder = fixture.0.join("source");
        fs::create_dir(&source_folder).unwrap();
        let source = source_folder.join("scene.obj");
        fs::write(
            &source,
            "mtllib shell.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl shell\nf 1 2 3\n",
        )
        .unwrap();
        fs::write(source_folder.join("shell.mtl"), "newmtl shell\nKd 0 0 1\n").unwrap();
        let catalog_path = if kind == LibraryKind::Managed {
            let package = fixture.0.join("Model.assetcraft");
            fs::create_dir(&package).unwrap();
            package.join(CATALOG)
        } else {
            fixture.0.join(CATALOG)
        };
        block_on(async {
            let mut catalog = Catalog::create_with_kind(
                &catalog_path,
                "Model tags",
                &Appearance::default(),
                kind,
            )
            .await
            .unwrap();
            let assets = catalog.add(&[source]).await.unwrap();
            let [Added::Imported(asset)] = assets.as_slice() else {
                panic!("expected a model: {assets:?}");
            };
            if kind == LibraryKind::Managed {
                assert!(asset.managed_compound);
                fs::remove_dir_all(&source_folder).unwrap();
            }
            let id = asset.id;
            let engine = MockSemanticEngine::new("model-tag-test");
            let vocab = [
                PrecomputedTagVector {
                    tag: "helmet".into(),
                    is_library_tag: false,
                    vector_unit: vec![0.0, 0.0, 1.0, 0.0],
                },
                PrecomputedTagVector {
                    tag: "3d".into(),
                    is_library_tag: false,
                    vector_unit: vec![1.0, 0.0, 0.0, 0.0],
                },
                PrecomputedTagVector {
                    tag: "mesh".into(),
                    is_library_tag: true,
                    vector_unit: vec![1.0, 0.0, 0.0, 0.0],
                },
            ];
            assert!(
                catalog
                    .suggest_tags_for_asset(id, &engine, true, 8)
                    .await
                    .unwrap()
                    .is_empty()
            );
            catalog
                .embed_asset_with_providers(
                    id,
                    &engine,
                    &ModelVisualProvider { prefix: None },
                    &NoopAudioProvider,
                )
                .await
                .unwrap();
            let old = catalog
                .suggest_tags_with_vocab(id, engine.model_id(), &vocab, 0.5, 8)
                .await
                .unwrap();
            assert_eq!(
                old.iter().map(|tag| tag.tag.as_str()).collect::<Vec<_>>(),
                ["mesh"]
            );

            let provider = ModelVisualProvider {
                prefix: Some("model-view-v1/"),
            };
            catalog
                .embed_asset_with_providers(id, &engine, &provider, &NoopAudioProvider)
                .await
                .unwrap();
            catalog
                .embed_asset_with_providers(id, &engine, &provider, &NoopAudioProvider)
                .await
                .unwrap();
            assert_eq!(
                engine.visual_calls(),
                3,
                "two fresh views and one legacy view"
            );
            let ranked = catalog
                .suggest_tags_with_vocab(id, engine.model_id(), &vocab, 0.5, 8)
                .await
                .unwrap();
            assert!(ranked.iter().any(|tag| tag.tag == "helmet"));
            assert!(
                ranked
                    .iter()
                    .any(|tag| tag.tag == "mesh" && tag.is_library_tag)
            );
            assert_eq!(ranked.len(), 2);
            let read_only = catalog
                .suggest_tags_for_asset_read_only(id, &engine, true, 8)
                .await
                .unwrap();
            assert!(
                read_only.iter().any(|tag| tag.tag == "ocean"),
                "{read_only:?}"
            );
            catalog.close().await.unwrap();
        });
    }
}

struct MockAudioProvider;

impl AudioPcmProvider for MockAudioProvider {
    fn supports_format(&self, format: Format) -> bool {
        format.is_audio()
    }

    fn extract_audio(
        &self,
        _path: &std::path::Path,
        _format: Format,
    ) -> Result<Vec<AudioSegment>, SemanticError> {
        Ok(vec![AudioSegment {
            pcm_16k_mono: vec![0.25f32; 1600],
            segment_ref: "0:00-0.1s".to_owned(),
        }])
    }
}

#[test]
fn chunk_text_segments_respects_boundaries_overlap_and_unicode() {
    let text = "Città d'arte italiana — ".repeat(40);
    let chunks = chunk_text_segments(&text, 120, 20, 6);
    assert!(chunks.len() >= 3);
    assert!(chunks.len() <= 6);
    for c in &chunks {
        assert!(!c.is_empty());
        assert!(c.chars().count() <= 120);
    }
    assert!(chunk_text_segments("   ", 100, 10, 4).is_empty());
}

#[test]
fn gemma4_log_mel_16k_produces_expected_shape_and_finite_values() {
    // 1 second of 440 Hz sine wave at 16 kHz.
    let pcm: Vec<f32> = (0..16_000)
        .map(|i| (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 16_000.0).sin())
        .collect();
    let (features, num_frames) = compute_gemma4_log_mel_16k(&pcm);
    // (16000 + 160 - 320) / 160 + 1 = 100 frames
    assert_eq!(num_frames, 100);
    assert_eq!(features.len(), num_frames * 128);
    assert!(features.iter().all(|v| v.is_finite()));

    // Verify spectral energy around 440 Hz (lower mel bins) is clearly stronger than high bins (~7 kHz).
    let mid_frame = &features[50 * 128..51 * 128];
    let peak_low = mid_frame[5..35]
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max);
    let peak_high = mid_frame[105..125]
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        peak_low > peak_high + 2.0,
        "expected stronger log-mel energy around 440 Hz ({peak_low}) than high frequencies ({peak_high})"
    );
}

#[test]
fn phase3_multimodal_keyframes_chunked_text_and_audio_work_on_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let visual_path = fixture.0.join("clip_scene.png");
        let audio_path = fixture.0.join("acoustic_loop.wav");
        fs::write(&visual_path, make_solid_png(16, 16, [120, 120, 120, 255])).unwrap();
        fs::write(&audio_path, make_minimal_wav_pcm16(16_000, 1_600)).unwrap();

        let catalog_path = if kind == LibraryKind::Managed {
            let package = fixture.0.join("Multimodal.assetcraft");
            fs::create_dir(&package).unwrap();
            package.join(CATALOG)
        } else {
            fixture.0.join(CATALOG)
        };
        let engine = MultimodalMockEngine;

        block_on(async {
            let mut catalog = Catalog::create_with_kind(
                &catalog_path,
                "MultimodalTest",
                &Appearance::default(),
                kind,
            )
            .await
            .unwrap();
            let outcomes = catalog
                .add(&[visual_path.clone(), audio_path.clone()])
                .await
                .unwrap();
            let ids: Vec<_> = outcomes
                .into_iter()
                .map(|o| match o {
                    Added::Imported(a) | Added::Existing(a) => a.id,
                    Added::Rejected { error, .. } => panic!("unexpected reject: {error}"),
                })
                .collect();
            let clip_id = ids[0];
            let wav_id = ids[1];

            // Set long OCR text (> 5000 chars) where "fattura" ONLY appears in the final chunk.
            let mut long_text = "lorem ipsum dolor sit amet ".repeat(140);
            long_text.push_str(" fattura finale numero 42");
            catalog
                .set_asset_ocr_text(clip_id, &long_text)
                .await
                .unwrap();

            assert_eq!(
                catalog
                    .semantic_pending_count_with_capabilities(engine.model_id(), true, true)
                    .await
                    .unwrap(),
                2
            );
            let processed = catalog
                .embed_unindexed_with_providers(
                    &engine,
                    &MultiFrameVisualProvider,
                    &MockAudioProvider,
                    10,
                )
                .await
                .unwrap();
            assert_eq!(processed, 2);

            let stats = catalog
                .semantic_stats_with_capabilities(engine.model_id(), true, true)
                .await
                .unwrap();
            assert_eq!(stats.visual_count, 1);
            assert_eq!(stats.text_count, 2);
            assert_eq!(stats.audio_count, 1);
            assert_eq!(stats.pending_assets, 0);

            // Inspect stored multi-segment index: clip_id must have 3 visual keyframes + >=2 text chunks.
            let index = catalog.load_vector_index(engine.model_id()).await.unwrap();
            let clip_visual_segs: Vec<_> = index
                .entries
                .iter()
                .filter(|e| e.asset_id == clip_id && e.modality == EmbeddingModality::Visual)
                .collect();
            assert_eq!(clip_visual_segs.len(), 3);
            let clip_text_segs: Vec<_> = index
                .entries
                .iter()
                .filter(|e| e.asset_id == clip_id && e.modality == EmbeddingModality::Text)
                .collect();
            assert!(
                clip_text_segs.len() >= 2,
                "expected multi-segment text chunking for long document, got {}",
                clip_text_segs.len()
            );

            // Query matching keyframe #2 ("ocean" = blue) finds clip_id!
            let ocean_vec = engine.embed_text_query("ocean").unwrap();
            let ocean_hits = catalog
                .find_similar_to_vector(
                    &ocean_vec,
                    engine.model_id(),
                    Some(EmbeddingModality::Visual),
                    0.5,
                    5,
                )
                .await
                .unwrap();
            assert_eq!(ocean_hits.first().map(|m| m.asset.id), Some(clip_id));

            // Query matching ONLY the final text chunk ("fattura") finds clip_id!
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
            assert_eq!(inv_hits.first().map(|m| m.asset.id), Some(clip_id));

            // Shortening OCR text to short string MUST prune stale tail text segments!
            catalog
                .set_asset_ocr_text(clip_id, "short note")
                .await
                .unwrap();
            catalog
                .embed_asset_with_providers(
                    clip_id,
                    &engine,
                    &MultiFrameVisualProvider,
                    &MockAudioProvider,
                )
                .await
                .unwrap();
            let index_after = catalog.load_vector_index(engine.model_id()).await.unwrap();
            let clip_text_segs_after = index_after
                .entries
                .iter()
                .filter(|e| e.asset_id == clip_id && e.modality == EmbeddingModality::Text)
                .count();
            assert_eq!(
                clip_text_segs_after, 1,
                "shortening text must prune stale tail chunk embeddings"
            );

            // Hybrid RRF search for "chitarra" (not in filename!) finds wav_id via its audio embedding!
            let guitar_vec = engine.embed_text_query("chitarra").unwrap();
            let guitar_rules = SmartFolderRules {
                query: "chitarra".to_owned(),
                ..SmartFolderRules::default()
            };
            let hybrid_audio = catalog
                .find_hybrid(
                    &guitar_rules,
                    SearchMode::Hybrid,
                    Some(&guitar_vec),
                    Some(engine.model_id()),
                    engine.min_similarity_threshold(),
                )
                .await
                .unwrap();
            assert_eq!(hybrid_audio.first().map(|(a, _)| a.id), Some(wav_id));

            // Mutating the WAV file + reconcile_library() MUST invalidate STAGE_SEMANTIC_AUDIO
            // and delete stale audio embeddings on BOTH Linked and Managed libraries!
            let stored_wav = catalog
                .find("")
                .await
                .unwrap()
                .into_iter()
                .find(|a| a.id == wav_id)
                .unwrap()
                .path;
            fs::write(&stored_wav, make_minimal_wav_pcm16(16_000, 3_200)).unwrap();
            let rec = catalog.reconcile_library().await.unwrap();
            assert_eq!(rec.stale_semantic, 1);
            let stats_after_rec = catalog
                .semantic_stats_with_capabilities(engine.model_id(), true, true)
                .await
                .unwrap();
            assert_eq!(stats_after_rec.audio_count, 0);
            assert_eq!(stats_after_rec.pending_assets, 1);

            catalog.close().await.unwrap();
        });
    }
}

/// Mock engine exposing GPU-style batching (`preferred_visual_batch_size() == 4`) so we can
/// verify batched visual/text indexing, within-batch SHA-256 deduplication, and batch-error
/// fallback identically on both `Linked` and `Managed` libraries.
struct MockBatchedGpuEngine {
    inner: MockSemanticEngine,
    batch_visual_calls: AtomicUsize,
    batch_text_calls: AtomicUsize,
    fail_batch_once: std::sync::atomic::AtomicBool,
}

impl MockBatchedGpuEngine {
    fn new(fail_batch_once: bool) -> Self {
        Self {
            inner: MockSemanticEngine::new("mock-gpu-batch-v1"),
            batch_visual_calls: AtomicUsize::new(0),
            batch_text_calls: AtomicUsize::new(0),
            fail_batch_once: std::sync::atomic::AtomicBool::new(fail_batch_once),
        }
    }
}

impl SemanticEngine for MockBatchedGpuEngine {
    fn model_id(&self) -> &str {
        self.inner.model_id()
    }
    fn dim(&self) -> usize {
        self.inner.dim()
    }
    fn min_similarity_threshold(&self) -> f32 {
        self.inner.min_similarity_threshold()
    }
    fn preferred_visual_batch_size(&self) -> usize {
        4
    }
    fn embed_rgb8(&self, rgb: &[u8], width: u32, height: u32) -> Result<Vec<f32>, SemanticError> {
        self.inner.embed_rgb8(rgb, width, height)
    }
    fn embed_rgb8_batch(
        &self,
        frames: &[(&[u8], u32, u32)],
    ) -> Result<Vec<Vec<f32>>, SemanticError> {
        self.batch_visual_calls.fetch_add(1, Ordering::Relaxed);
        if self.fail_batch_once.swap(false, Ordering::Relaxed) {
            return Err(SemanticError::Engine(
                "simulated GPU batch failure".to_owned(),
            ));
        }
        frames
            .iter()
            .map(|&(rgb, w, h)| self.inner.embed_rgb8(rgb, w, h))
            .collect()
    }
    fn embed_text_query(&self, query: &str) -> Result<Vec<f32>, SemanticError> {
        self.inner.embed_text_query(query)
    }
    fn embed_text_document(&self, title: &str, text: &str) -> Result<Vec<f32>, SemanticError> {
        self.inner.embed_text_document(title, text)
    }
    fn embed_text_documents_batch(
        &self,
        docs: &[(&str, &str)],
    ) -> Result<Vec<Vec<f32>>, SemanticError> {
        self.batch_text_calls.fetch_add(1, Ordering::Relaxed);
        docs.iter()
            .map(|&(t, b)| self.inner.embed_text_document(t, b))
            .collect()
    }
}

#[test]
fn compute_device_probing_excludes_software_and_honors_cpu_only() {
    // Also exercise probing from inside an active `futures_executor::block_on` context
    // (as CLI and Desktop background workers do) to ensure no nested `LocalPool` panic.
    let devices = block_on(async { probe_compute_devices() });
    assert!(
        devices.iter().any(|d| !d.is_gpu),
        "CPU fallback must always be listed"
    );
    for dev in &devices {
        if dev.is_gpu {
            let lower = dev.label.to_ascii_lowercase();
            assert!(
                !lower.contains("llvmpipe"),
                "software adapter must be excluded"
            );
            assert!(
                !lower.contains("lavapipe"),
                "software adapter must be excluded"
            );
            assert!(
                !lower.contains("swiftshader"),
                "software adapter must be excluded"
            );
        }
    }
    let cpu = select_compute_device(ComputeDevicePreference::CpuOnly);
    assert!(!cpu.is_gpu);
    assert_eq!(cpu.backend, "CPU");
    let _auto = select_compute_device(ComputeDevicePreference::Auto);

    // Deterministic seam test: `run_probe_isolated` runs cleanly inside `block_on` and
    // preserves both successful probe results and panicking probe isolation.
    let ok = block_on(async {
        assetcraft::semantic_gpu::run_probe_isolated(|| block_on(async { 42u32 }))
    });
    assert_eq!(ok, Some(42));
    let panicked: Option<u32> = block_on(async {
        assetcraft::semantic_gpu::run_probe_isolated(|| panic!("simulated probe panic"))
    });
    assert_eq!(panicked, None);
}

#[test]
fn semantic_view_cutoff_readonly_suggest_and_modified_file_dedup_regressions() {
    use assetcraft::AssetView;

    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let f = Fixture::new();
        let red_strong = f.0.join("strong_red.png");
        let warm_mild = f.0.join("mild_warm.png");
        fs::write(&red_strong, make_solid_png(16, 16, [255, 0, 0, 255])).unwrap();
        // Moderate red + moderate green: weaker sunset score than pure red, but still above threshold.
        fs::write(&warm_mild, make_solid_png(16, 16, [180, 120, 40, 255])).unwrap();

        let catalog_path = match kind {
            LibraryKind::Linked => f.0.join(CATALOG),
            LibraryKind::Managed => {
                let pkg = f.0.join("SemanticReg.assetcraft");
                fs::create_dir(&pkg).unwrap();
                pkg.join(CATALOG)
            }
        };
        let engine = MockSemanticEngine::new("mock-semantic-reg");

        block_on(async {
            let mut catalog =
                Catalog::create_with_kind(&catalog_path, "SemReg", &Appearance::default(), kind)
                    .await
                    .unwrap();
            let added = catalog
                .add(&[red_strong.clone(), warm_mild.clone()])
                .await
                .unwrap();
            let strong_id = match &added[0] {
                Added::Imported(a) => a.id,
                other => panic!("unexpected {other:?}"),
            };
            let mild_id = match &added[1] {
                Added::Imported(a) => a.id,
                other => panic!("unexpected {other:?}"),
            };
            let cat_a = catalog.create_category(None, "CatA").await.unwrap();
            let cat_b = catalog.create_category(None, "CatB").await.unwrap();
            catalog
                .edit_metadata(
                    &[strong_id],
                    &MetadataEdit::Category {
                        id: cat_a,
                        linked: true,
                    },
                )
                .await
                .unwrap();
            catalog
                .edit_metadata(
                    &[mild_id],
                    &MetadataEdit::Category {
                        id: cat_b,
                        linked: true,
                    },
                )
                .await
                .unwrap();
            catalog.create_tag("sunset").await.unwrap();
            catalog.embed_unindexed(&engine, 10).await.unwrap();

            // 1) View-scoped semantic search: a tighter relative cutoff that would exclude
            //    `mild_warm` when compared to `strong_red` globally must STILL return `mild_warm`
            //    when scoped to CatB!
            let q_vec = engine.embed_text_query("tramonto").unwrap();
            let rules = SmartFolderRules {
                query: "tramonto".to_owned(),
                ..SmartFolderRules::default()
            };
            let tight = SemanticThresholds {
                min_visual: 0.5,
                min_text: 0.5,
                min_audio: 0.5,
                relative_cutoff: 0.95,
            };
            let in_cat_b = catalog
                .find_hybrid_in_view_with_thresholds(
                    AssetView::Category(cat_b),
                    true,
                    &rules,
                    SearchMode::Semantic,
                    Some(&q_vec),
                    Some(engine.model_id()),
                    tight,
                )
                .await
                .unwrap();
            assert_eq!(in_cat_b.len(), 1);
            assert_eq!(in_cat_b[0].0.id, mild_id);

            // 2) Read-only tag suggestion works via `Catalog::open_read_only` without persisting.
            catalog
                .reset_semantic(Some(engine.model_id()))
                .await
                .unwrap();
            catalog.close().await.unwrap();

            let mut ro_catalog = Catalog::open_read_only(&catalog_path).await.unwrap();
            let suggestions = ro_catalog
                .suggest_tags_for_asset_read_only(strong_id, &engine, true, 5)
                .await
                .unwrap();
            assert!(
                suggestions.iter().any(|s| s.tag == "sunset"),
                "read-only tag suggestion should suggest sunset for red asset: {suggestions:?}"
            );
            let stats = ro_catalog.semantic_stats(engine.model_id()).await.unwrap();
            assert_eq!(
                stats.visual_count, 0,
                "read-only suggest_tags must not write embeddings"
            );
            ro_catalog.close().await.unwrap();

            // 3) Linked-only modified-file visual dedup regression: if a file is modified on disk
            //    after import, embedding it must NOT reuse another file's cached visual embedding.
            if kind == LibraryKind::Linked {
                let mut catalog = Catalog::open(&catalog_path).await.unwrap();
                let copy_path = f.0.join("strong_red_copy.png");
                fs::write(&copy_path, fs::read(&red_strong).unwrap()).unwrap();
                let added_copy = catalog.add(std::slice::from_ref(&copy_path)).await.unwrap();
                let copy_id = match &added_copy[0] {
                    Added::Imported(a) => a.id,
                    other => panic!("unexpected {other:?}"),
                };
                // Embed original first, then overwrite copy on disk with blue before embedding copy.
                catalog.embed_asset(strong_id, &engine).await.unwrap();
                let calls_before = engine.visual_calls();
                fs::write(&copy_path, make_solid_png(16, 16, [0, 0, 255, 255])).unwrap();
                catalog.embed_asset(copy_id, &engine).await.unwrap();
                assert!(
                    engine.visual_calls() > calls_before,
                    "modified linked file must be freshly embedded instead of reusing stale import SHA-256"
                );

                // 4) Advancing past a missing newest Linked original & marker-only progress count:
                //    delete `copy_path` after reset, embed with limit=1, and verify older readable
                //    assets still make progress while the missing asset stays pending.
                catalog
                    .reset_semantic(Some(engine.model_id()))
                    .await
                    .unwrap();
                fs::remove_file(&copy_path).unwrap();
                let mut skip_ids = std::collections::HashSet::new();
                // First pass completes text for copy_id, then subsequent passes skip copy_id's
                // retryable visual failure and embed older readable assets.
                let mut total_progressed = 0usize;
                for _ in 0..6 {
                    let n = catalog
                        .embed_unindexed_with_providers_skipping(
                            &engine,
                            &assetcraft::CoreVisualFrameProvider,
                            &assetcraft::NoopAudioProvider,
                            1,
                            &mut skip_ids,
                        )
                        .await
                        .unwrap();
                    if n == 0 {
                        break;
                    }
                    total_progressed += n;
                }
                assert!(
                    total_progressed >= 2,
                    "older readable assets must still be embedded despite missing newest file"
                );
                let final_stats = catalog.semantic_stats(engine.model_id()).await.unwrap();
                assert_eq!(
                    final_stats.visual_count, 2,
                    "both readable images must be visually embedded"
                );
                assert_eq!(
                    final_stats.pending_assets, 1,
                    "missing original must remain pending for future retry"
                );
                catalog.close().await.unwrap();
            }
        });
    }
}

#[test]
fn gpu_batched_indexing_and_within_batch_dedup_equal_on_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let f = Fixture::new();
        let red_bytes = make_solid_png(16, 16, [230, 30, 30, 255]);
        let red_a = f.0.join("sunset_a.png");
        let red_dup = f.0.join("sunset_dup.png");
        let green = f.0.join("forest.png");
        let blue = f.0.join("ocean.png");
        fs::write(&red_a, &red_bytes).unwrap();
        fs::write(&red_dup, &red_bytes).unwrap();
        fs::write(&green, make_solid_png(16, 16, [30, 220, 40, 255])).unwrap();
        fs::write(&blue, make_solid_png(16, 16, [30, 60, 235, 255])).unwrap();

        block_on(async {
            let catalog_path = match kind {
                LibraryKind::Linked => f.0.join(CATALOG),
                LibraryKind::Managed => {
                    let pkg = f.0.join("Batched.assetcraft");
                    fs::create_dir(&pkg).unwrap();
                    pkg.join(CATALOG)
                }
            };
            let mut catalog =
                Catalog::create_with_kind(&catalog_path, "Batched", &Appearance::default(), kind)
                    .await
                    .unwrap();
            let added = catalog.add(&[red_a, red_dup, green, blue]).await.unwrap();
            assert_eq!(added.len(), 4);

            // 1) Normal batched pass: 4 assets -> 1 visual batch (3 unique images, 1 within-batch SHA-256 dedup!)
            //    and 1 text batch.
            let engine = MockBatchedGpuEngine::new(false);
            let processed = catalog.embed_unindexed(&engine, 16).await.unwrap();
            assert_eq!(processed, 4);
            assert_eq!(
                engine.batch_visual_calls.load(Ordering::Relaxed),
                1,
                "4 assets should execute in a single visual GPU batch for {kind:?}"
            );
            assert_eq!(
                engine.inner.visual_calls(),
                3,
                "duplicate SHA-256 in same batch must be embedded once and reused for {kind:?}"
            );
            assert_eq!(
                engine.batch_text_calls.load(Ordering::Relaxed),
                1,
                "4 assets should execute in a single text GPU batch for {kind:?}"
            );
            let stats = catalog.semantic_stats(engine.model_id()).await.unwrap();
            assert_eq!(stats.visual_count, 4);
            assert_eq!(stats.text_count, 4);
            assert_eq!(stats.pending_assets, 0);

            // 2) Reset and simulate a failing GPU batch call: per-frame fallback must still index all 4 assets!
            catalog
                .reset_semantic(Some(engine.model_id()))
                .await
                .unwrap();
            let fallback_engine = MockBatchedGpuEngine::new(true);
            let processed_fb = catalog.embed_unindexed(&fallback_engine, 16).await.unwrap();
            assert_eq!(processed_fb, 4);
            let stats_fb = catalog
                .semantic_stats(fallback_engine.model_id())
                .await
                .unwrap();
            assert_eq!(stats_fb.visual_count, 4);
            assert_eq!(stats_fb.text_count, 4);
            assert_eq!(stats_fb.pending_assets, 0);

            catalog.close().await.unwrap();
        });
    }
}

#[test]
fn reconcile_drops_text_vectors_whose_fingerprint_matches_cleared_ocr() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let image = fixture.0.join("document.png");
        fs::write(&image, make_solid_png(16, 16, [240, 20, 20, 255])).unwrap();
        let engine = MockSemanticEngine::new("mock-reconcile-ocr");
        block_on(async {
            let path = match kind {
                LibraryKind::Linked => fixture.0.join(CATALOG),
                LibraryKind::Managed => {
                    let pkg = fixture.0.join("ReconcileOcr.assetcraft");
                    fs::create_dir(&pkg).unwrap();
                    pkg.join(CATALOG)
                }
            };
            let mut catalog =
                Catalog::create_with_kind(&path, "Reconcile OCR", &Appearance::default(), kind)
                    .await
                    .unwrap();
            let added = catalog.add(std::slice::from_ref(&image)).await.unwrap();
            let id = match &added[0] {
                Added::Imported(a) => a.id,
                other => panic!("unexpected {other:?}"),
            };
            catalog.index_unindexed(10).await.unwrap();
            catalog
                .set_asset_ocr_text(id, "Fattura 2026 documento fiscale")
                .await
                .unwrap();
            catalog.mark_ocr_stale().await.unwrap();
            catalog.embed_unindexed(&engine, 10).await.unwrap();
            assert_eq!(
                catalog
                    .semantic_stats(engine.model_id())
                    .await
                    .unwrap()
                    .text_count,
                1
            );

            // Change the file and rebuild semantic stages so their fingerprint matches the new
            // file while their text vectors still encode the old OCR text.
            let stored_path = catalog.asset(id).await.unwrap().unwrap().0.path;
            fs::write(&stored_path, make_solid_png(24, 24, [240, 20, 20, 255])).unwrap();
            catalog
                .reset_semantic(Some(engine.model_id()))
                .await
                .unwrap();
            catalog.embed_unindexed(&engine, 10).await.unwrap();

            let report = catalog.reconcile_library().await.unwrap();
            assert_eq!(report.stale_ocr, 1);
            assert_eq!(
                report.stale_semantic, 1,
                "invalidation must report the dropped text vector even with a matching fingerprint"
            );
            assert_eq!(
                catalog
                    .semantic_stats(engine.model_id())
                    .await
                    .unwrap()
                    .text_count,
                0,
                "text vectors derived from cleared OCR must not remain searchable"
            );
            catalog.close().await.unwrap();
        });
    }
}

#[test]
fn format_rules_scope_the_relative_cutoff_before_ranking() {
    let fixture = Fixture::new();
    let bmp = fixture.0.join("strong.bmp");
    let png = fixture.0.join("mild.png");
    fs::write(&bmp, make_solid_bmp(64, 64, [255, 0, 0])).unwrap();
    fs::write(&png, make_solid_png(64, 64, [120, 120, 120, 255])).unwrap();
    let engine = MockSemanticEngine::new("mock-format-scope");

    block_on(async {
        let mut catalog = Catalog::create(&fixture.0.join(CATALOG), "FormatScope")
            .await
            .unwrap();
        let added = catalog.add(&[bmp, png]).await.unwrap();
        let bmp_id = match &added[0] {
            Added::Imported(a) => a.id,
            other => panic!("unexpected {other:?}"),
        };
        let png_id = match &added[1] {
            Added::Imported(a) => a.id,
            other => panic!("unexpected {other:?}"),
        };
        catalog.embed_unindexed(&engine, 10).await.unwrap();

        let query = engine.embed_text_query("red").unwrap();
        let tight = SemanticThresholds {
            min_visual: 0.5,
            // Ignore the weak text embeddings so only the visual scores define the cutoff.
            min_text: 0.9,
            min_audio: 0.9,
            relative_cutoff: 0.95,
        };
        let mut rules = SmartFolderRules {
            query: "red".to_owned(),
            ..SmartFolderRules::default()
        };

        // The high-scoring BMP sets the cutoff when it is eligible, so the milder PNG is
        // filtered out before the browse format filter would ever see it.
        let all = catalog
            .find_hybrid_in_view_with_thresholds(
                AssetView::All,
                true,
                &rules,
                SearchMode::Semantic,
                Some(&query),
                Some(engine.model_id()),
                tight,
            )
            .await
            .unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].0.id, bmp_id);

        // Restricting candidates to PNG removes the excluded BMP before ranking, so the PNG's
        // own score defines the cutoff and it survives.
        rules.formats = vec![Format::Png.as_str().to_owned()];
        let png_only = catalog
            .find_hybrid_in_view_with_thresholds(
                AssetView::All,
                true,
                &rules,
                SearchMode::Semantic,
                Some(&query),
                Some(engine.model_id()),
                tight,
            )
            .await
            .unwrap();
        assert_eq!(png_only.len(), 1);
        assert_eq!(png_only[0].0.id, png_id);

        catalog.close().await.unwrap();
    });
}
