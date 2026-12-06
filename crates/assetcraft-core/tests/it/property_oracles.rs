use crate::common::{CATALOG, Fixture, JPEG, PNG};
use assetcraft::palette::{
    extract_palette_rgba, extract_svg_palette, format_hex, oklab_distance, oklab_distance_sq,
    oklab_to_srgb, palette_to_css, palette_to_gpl, parse_hex_color, srgb_to_oklab,
};
use assetcraft::phash::{compute_dhash_rgba, hamming_distance};
use assetcraft::search::{
    ColorFilter, DEFAULT_COLOR_TOLERANCE, OrientationFilter, ParsedQuery, SearchMode,
    parse_search_query,
};
use assetcraft::{
    Added, Appearance, AssetView, Catalog, EmbeddingModality, InMemoryVectorIndex, LibraryKind,
    MetadataEdit, QuantizedEmbedding, StoredEmbedding, chunk_text_segments,
    cosine_similarity_f32_i8, cosine_similarity_i8_pair, l2_normalize,
};
use futures_executor::block_on;
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use uuid::Uuid;

// ============================================================================
// Area A: Search & Query Parsing (`search.rs` + SQLite FTS5)
// ============================================================================

fn hostile_search_string() -> impl Strategy<Value = String> {
    prop_oneof![
        any::<String>(),
        // Targeted mix of operators, FTS5 syntax, quotes, and multi-byte UTF-8.
        proptest::collection::vec(
            prop_oneof![
                Just("\"".to_owned()),
                Just("-".to_owned()),
                Just(":".to_owned()),
                Just("*".to_owned()),
                Just("%".to_owned()),
                Just("?".to_owned()),
                Just("(".to_owned()),
                Just(")".to_owned()),
                Just("^".to_owned()),
                Just("AND".to_owned()),
                Just("OR".to_owned()),
                Just("NOT".to_owned()),
                Just("NEAR".to_owned()),
                Just(" ".to_owned()),
                Just("\t".to_owned()),
                Just("color:".to_owned()),
                Just("color:€".to_owned()),
                Just("color:èèè".to_owned()),
                Just("color:#abc".to_owned()),
                Just("tag:".to_owned()),
                Just("-tag:".to_owned()),
                Just("TAG:".to_owned()),
                Just("-TAG:".to_owned()),
                Just("format:".to_owned()),
                Just("ext:".to_owned()),
                Just("rating:".to_owned()),
                Just("rating:>=4".to_owned()),
                Just("orient:".to_owned()),
                Just("has:alpha".to_owned()),
                Just("untagged".to_owned()),
                Just("città".to_owned()),
                Just("🎨".to_owned()),
                "[a-zA-Z0-9_#>=:'\"\\-\\*\\?%]{1,8}",
            ],
            0..12
        )
        .prop_map(|parts| parts.join("")),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn parse_search_query_never_panics_on_arbitrary_unicode(input in hostile_search_string()) {
        let parsed = parse_search_query(&input);
        let _ = parsed.is_empty();
        let _ = parsed.has_structured_filters();
        let _ = parsed.fts_match_expr();
        let _ = parsed.fts_exclude_expr();
    }

    #[test]
    fn parse_search_query_structured_operator_oracle(
        inc_tags in proptest::collection::vec("[a-zA-Z0-9_]{1,8}", 0..3),
        exc_tags in proptest::collection::vec("[a-zA-Z0-9_]{1,8}", 0..3),
        formats in proptest::collection::vec("[a-zA-Z0-9]{1,5}", 0..3),
        color_rgb in prop::option::of(any::<[u8; 3]>()),
        rating in prop::option::of(0u8..=5),
        orient_idx in prop::option::of(0usize..6),
        alpha_flag in prop::option::of(any::<bool>()),
        text_flag in prop::option::of(any::<bool>()),
        animated in any::<bool>(),
        hdr in any::<bool>(),
        untagged in any::<bool>(),
        inc_words in proptest::collection::vec("[a-zA-Z0-9]{2,8}", 0..3),
        exc_words in proptest::collection::vec("[a-zA-Z0-9]{2,8}", 0..3),
        phrase in prop::option::of("[a-zA-Z0-9]{2,6} [a-zA-Z0-9]{2,6}"),
    ) {
        let mut tokens = Vec::new();
        let mut expected = ParsedQuery::default();

        for (i, t) in inc_tags.iter().enumerate() {
            let prefix = if i % 2 == 0 { "tag:" } else { "TAG:" };
            tokens.push(format!("{prefix}{t}"));
            expected.include_tags.push(t.clone());
        }
        for (i, t) in exc_tags.iter().enumerate() {
            let prefix = if i % 2 == 0 { "-tag:" } else { "-TAG:" };
            tokens.push(format!("{prefix}{t}"));
            expected.exclude_tags.push(t.clone());
        }
        for (i, f) in formats.iter().enumerate() {
            if i % 2 == 0 {
                tokens.push(format!("format:{f}"));
                expected.formats.push(f.to_ascii_lowercase());
            } else {
                tokens.push(format!("EXT:{f}"));
                expected.extensions.push(f.to_ascii_lowercase());
            }
        }
        if let Some(rgb) = color_rgb {
            let hex = format_hex(rgb);
            tokens.push(format!("color:{hex}"));
            expected
                .colors
                .push(ColorFilter::from_hex(&hex, DEFAULT_COLOR_TOLERANCE).unwrap());
        }
        if let Some(r) = rating {
            let prefix = match r % 3 {
                0 => "rating:",
                1 => "rating:>=",
                _ => "RATING:>",
            };
            tokens.push(format!("{prefix}{r}"));
            expected.min_rating = Some(r);
        }
        if let Some(idx) = orient_idx {
            let (tok, exp) = match idx {
                0 => ("orient:landscape", OrientationFilter::Landscape),
                1 => ("orientation:horizontal", OrientationFilter::Landscape),
                2 => ("orient:portrait", OrientationFilter::Portrait),
                3 => ("orientation:vertical", OrientationFilter::Portrait),
                4 => ("orient:square", OrientationFilter::Square),
                _ => ("ORIENT:SQUARE", OrientationFilter::Square),
            };
            tokens.push(tok.to_owned());
            expected.orientation = Some(exp);
        }
        if let Some(a) = alpha_flag {
            tokens.push(if a { "has:alpha" } else { "no:alpha" }.to_owned());
            expected.has_alpha = Some(a);
        }
        if let Some(t) = text_flag {
            tokens.push(if t { "has:ocr" } else { "-has:text" }.to_owned());
            expected.has_text = Some(t);
        }
        if animated {
            tokens.push("is:animated".to_owned());
            expected.is_animated = Some(true);
        }
        if hdr {
            tokens.push("is:hdr".to_owned());
            expected.is_hdr = Some(true);
        }
        if untagged {
            tokens.push("untagged".to_owned());
            expected.untagged_only = true;
        }
        for w in &inc_words {
            // Avoid colliding with standalone operator keyword "untagged".
            if !w.eq_ignore_ascii_case("untagged") {
                tokens.push(w.clone());
                expected.include_terms.push(w.clone());
            }
        }
        for w in &exc_words {
            if !w.eq_ignore_ascii_case("has:alpha") && !w.eq_ignore_ascii_case("has:text") {
                tokens.push(format!("-{w}"));
                expected.exclude_terms.push(w.clone());
            }
        }
        if let Some(p) = &phrase {
            tokens.push(format!("\"{p}\""));
            expected.include_terms.push(p.clone());
        }

        let query = tokens.join(" ");
        let actual = parse_search_query(&query);

        prop_assert_eq!(&actual.include_terms, &expected.include_terms);
        prop_assert_eq!(&actual.exclude_terms, &expected.exclude_terms);
        prop_assert_eq!(&actual.include_tags, &expected.include_tags);
        prop_assert_eq!(&actual.exclude_tags, &expected.exclude_tags);
        prop_assert_eq!(&actual.formats, &expected.formats);
        prop_assert_eq!(&actual.extensions, &expected.extensions);
        prop_assert_eq!(&actual.colors, &expected.colors);
        prop_assert_eq!(actual.min_rating, expected.min_rating);
        prop_assert_eq!(actual.orientation, expected.orientation);
        prop_assert_eq!(actual.has_alpha, expected.has_alpha);
        prop_assert_eq!(actual.has_text, expected.has_text);
        prop_assert_eq!(actual.is_animated, expected.is_animated);
        prop_assert_eq!(actual.is_hdr, expected.is_hdr);
        prop_assert_eq!(actual.untagged_only, expected.untagged_only);

        let expected_structured = !expected.exclude_terms.is_empty()
            || !expected.include_tags.is_empty()
            || !expected.exclude_tags.is_empty()
            || !expected.formats.is_empty()
            || !expected.extensions.is_empty()
            || !expected.colors.is_empty()
            || expected.untagged_only
            || expected.has_alpha.is_some()
            || expected.is_animated.is_some()
            || expected.is_hdr.is_some()
            || expected.has_text.is_some()
            || expected.min_rating.is_some()
            || expected.orientation.is_some();
        prop_assert_eq!(actual.has_structured_filters(), expected_structured);
        prop_assert_eq!(
            actual.is_empty(),
            expected.include_terms.is_empty() && !expected_structured
        );
    }

    #[test]
    fn color_filter_clamping_and_round_trip(
        rgb in any::<[u8; 3]>(),
        tolerance in prop_oneof![-10.0f32..10.0f32, Just(f32::NAN), Just(f32::INFINITY), Just(0.0f32)],
    ) {
        let hex = format_hex(rgb);
        let cf = ColorFilter::from_hex(&hex, tolerance).expect("valid hex must parse");
        prop_assert_eq!(cf.hex.as_str(), hex.as_str());
        prop_assert_eq!(cf.oklab(), Some(srgb_to_oklab(rgb)));
        let expected_tol = if tolerance.is_finite() && tolerance > 0.0 {
            tolerance.clamp(0.01, 1.0)
        } else {
            DEFAULT_COLOR_TOLERANCE
        };
        prop_assert_eq!(cf.tolerance, expected_tol);
        prop_assert!(cf.tolerance >= 0.01 && cf.tolerance <= 1.0);
    }

    #[test]
    fn search_mode_cli_parsing_invariants(
        raw in prop_oneof![
            any::<String>(),
            Just("hybrid".to_owned()),
            Just("  HYBRID  ".to_owned()),
            Just("keyword".to_owned()),
            Just("EXACT".to_owned()),
            Just(" fts ".to_owned()),
            Just("semantic".to_owned()),
            Just("Vector".to_owned()),
        ]
    ) {
        let parsed = SearchMode::from_cli_name(&raw);
        let lower = raw.trim().to_ascii_lowercase();
        let expected = match lower.as_str() {
            "hybrid" => Some(SearchMode::Hybrid),
            "keyword" | "exact" | "fts" => Some(SearchMode::Keyword),
            "semantic" | "vector" => Some(SearchMode::Semantic),
            _ => None,
        };
        prop_assert_eq!(parsed, expected);
    }
}

#[test]
fn search_predicates_and_serde_defaults_oracle() {
    // 1. Serde default tolerance for ColorFilter when omitted in JSON
    let cf: ColorFilter = serde_json::from_str(r##"{"hex":"#112233"}"##).unwrap();
    assert_eq!(cf.hex, "#112233");
    assert_eq!(cf.tolerance, DEFAULT_COLOR_TOLERANCE);

    // 2. Empty query invariants
    let empty = parse_search_query("   ");
    assert!(empty.is_empty());
    assert!(!empty.has_structured_filters());
    assert_eq!(empty.fts_match_expr(), None);
    assert_eq!(empty.fts_exclude_expr(), None);

    // 3. Plain include term is non-empty and non-structured; verify FTS5 prefix rules
    let plain = parse_search_query("icon");
    assert!(!plain.is_empty());
    assert!(!plain.has_structured_filters());
    assert_eq!(plain.fts_match_expr().as_deref(), Some("\"icon\"*"));
    assert_eq!(
        parse_search_query("hero_icon").fts_match_expr().as_deref(),
        Some("\"hero_icon\"*")
    );
    assert_eq!(
        parse_search_query("v1.2").fts_match_expr().as_deref(),
        Some("\"v1.2\"")
    );
    assert_eq!(
        parse_search_query("\"exact phrase\"")
            .fts_match_expr()
            .as_deref(),
        Some("\"exact phrase\"")
    );
    assert_eq!(parse_search_query("Icon%").fts_match_expr(), None);

    // 4. Every individual structured filter in isolation makes has_structured_filters() == true
    let single_filter_queries = [
        "-draft",
        "tag:ui",
        "-tag:old",
        "format:png",
        "color:#ff0000",
        "untagged",
        "has:alpha",
        "is:animated",
        "is:hdr",
        "has:text",
        "rating:4",
        "orient:landscape",
    ];
    for q in single_filter_queries {
        let parsed = parse_search_query(q);
        assert!(!parsed.is_empty(), "query {q:?} must not be empty");
        assert!(
            parsed.has_structured_filters(),
            "query {q:?} must report has_structured_filters() == true"
        );
    }

    // 5. Regression: multi-byte UTF-8 after color: must never panic
    assert!(parse_search_query("color:€").colors.is_empty());
    assert!(parse_search_query("color:èèè").colors.is_empty());
    assert_eq!(parse_hex_color("ে 0A"), None);
    assert_eq!(parse_hex_color("€"), None);
}

#[test]
fn fts5_arbitrary_queries_never_error_on_linked_or_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let catalog_path = if kind == LibraryKind::Managed {
            let pkg = fixture.0.join("FtsOracle.assetcraft");
            fs::create_dir(&pkg).unwrap();
            pkg.join(CATALOG)
        } else {
            fixture.0.join(CATALOG)
        };
        let png_path = fixture.0.join("hero_icon.png");
        let svg_path = fixture.0.join("citta_moderna.svg");
        fs::write(&png_path, PNG).unwrap();
        fs::write(
            &svg_path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect fill="#ff00aa"/><text>Architettura</text></svg>"##,
        )
        .unwrap();

        block_on(async {
            let mut catalog = Catalog::create_with_kind(
                &catalog_path,
                "FTS Oracle",
                &Appearance::default(),
                kind,
            )
            .await
            .unwrap();
            catalog.add(&[png_path, svg_path]).await.unwrap();
            catalog.index_unindexed(10).await.unwrap();

            let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig::with_cases(64));
            let strategy = hostile_search_string();
            for _ in 0..64 {
                let query = strategy.new_tree(&mut runner).unwrap().current();
                let res = catalog
                    .find_filtered(AssetView::All, &query, None, false)
                    .await;
                assert!(
                    res.is_ok(),
                    "FTS5 query failed for kind={kind:?} query={query:?}: {res:?}"
                );
            }
            catalog.close().await.unwrap();
        });
    }
}

// ============================================================================
// Area B: Semantic Pipeline (`semantic.rs`)
// ============================================================================

fn finite_non_zero_vec(dim: usize) -> impl Strategy<Value = Vec<f32>> {
    proptest::collection::vec(-100.0f32..100.0f32, dim)
        .prop_filter("must have non-trivial L2 norm", |v| {
            v.iter().map(|x| x * x).sum::<f32>() > 1e-4
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn chunk_text_segments_invariants(
        text in any::<String>(),
        max_chars in 0usize..=64,
        overlap_chars in 0usize..=96,
        max_segments in 0usize..=12,
    ) {
        let chunks = chunk_text_segments(&text, max_chars, overlap_chars, max_segments);
        let trimmed = text.trim();

        if trimmed.is_empty() || max_chars == 0 || max_segments == 0 {
            prop_assert!(chunks.is_empty());
        } else {
            prop_assert!(!chunks.is_empty());
            prop_assert!(chunks.len() <= max_segments);
            for chunk in &chunks {
                prop_assert!(!chunk.is_empty());
                prop_assert_eq!(chunk, chunk.trim());
                prop_assert!(chunk.chars().count() <= max_chars);
            }
            let total_chars = trimmed.chars().count();
            if total_chars <= max_chars {
                prop_assert_eq!(chunks.len(), 1);
                prop_assert_eq!(&chunks[0], trimmed);
            }
            // First chunk must start at the beginning of the trimmed text.
            prop_assert!(trimmed.starts_with(&chunks[0]));
        }
    }

    #[test]
    fn quantized_embedding_handles_arbitrary_floats_safely(
        raw in proptest::collection::vec(
            prop_oneof![
                -1e6f32..1e6f32,
                Just(0.0f32),
                Just(-0.0f32),
                Just(f32::NAN),
                Just(f32::INFINITY),
                Just(f32::NEG_INFINITY),
            ],
            0..32
        )
    ) {
        let q = QuantizedEmbedding::from_f32(&raw);
        prop_assert_eq!(q.dim(), raw.len());
        prop_assert!(q.scale.is_finite());
        prop_assert!(q.scale > 0.0);
        let self_sim = cosine_similarity_i8_pair(&q.bytes, q.scale, &q.bytes, q.scale);
        prop_assert!(self_sim.is_finite());
    }

    #[test]
    fn cosine_similarity_metric_and_quantization_accuracy(
        (a, b) in (4usize..=64).prop_flat_map(|d| (finite_non_zero_vec(d), finite_non_zero_vec(d)))
    ) {
        let mut a_unit = a.clone();
        let mut b_unit = b.clone();
        l2_normalize(&mut a_unit);
        l2_normalize(&mut b_unit);

        let a_norm: f32 = a_unit.iter().map(|x| x * x).sum::<f32>().sqrt();
        let b_norm: f32 = b_unit.iter().map(|x| x * x).sum::<f32>().sqrt();
        prop_assert!((a_norm - 1.0).abs() < 1e-4);
        prop_assert!((b_norm - 1.0).abs() < 1e-4);

        let exact_cos: f32 = a_unit.iter().zip(&b_unit).map(|(x, y)| x * y).sum();

        let qa = QuantizedEmbedding::from_f32(&a);
        let qb = QuantizedEmbedding::from_f32(&b);

        // Self-similarity close to 1.0
        let self_i8 = cosine_similarity_i8_pair(&qa.bytes, qa.scale, &qa.bytes, qa.scale);
        let self_f32_i8 = cosine_similarity_f32_i8(&a_unit, &qa.bytes, qa.scale);
        prop_assert!((self_i8 - 1.0).abs() < 0.04, "self_i8={self_i8}");
        prop_assert!((self_f32_i8 - 1.0).abs() < 0.03, "self_f32_i8={self_f32_i8}");

        // Symmetry of i8 pair cosine
        let sim_ab = cosine_similarity_i8_pair(&qa.bytes, qa.scale, &qb.bytes, qb.scale);
        let sim_ba = cosine_similarity_i8_pair(&qb.bytes, qb.scale, &qa.bytes, qa.scale);
        prop_assert!((sim_ab - sim_ba).abs() < 1e-6);

        // Bounds and accuracy vs exact f32 cosine
        let sim_f32_ab = cosine_similarity_f32_i8(&a_unit, &qb.bytes, qb.scale);
        prop_assert!((-1.05..=1.05).contains(&sim_ab));
        prop_assert!((-1.05..=1.05).contains(&sim_f32_ab));
        prop_assert!((sim_ab - exact_cos).abs() < 0.05, "sim_ab={sim_ab} exact={exact_cos}");
        prop_assert!((sim_f32_ab - exact_cos).abs() < 0.04, "sim_f32_ab={sim_f32_ab} exact={exact_cos}");

        // Length mismatch returns 0.0
        prop_assert_eq!(cosine_similarity_f32_i8(&a_unit[..a_unit.len() - 1], &qa.bytes, qa.scale), 0.0);
        prop_assert_eq!(cosine_similarity_i8_pair(&qa.bytes[..qa.bytes.len() - 1], qa.scale, &qb.bytes, qb.scale), 0.0);
    }
}

#[test]
fn semantic_l2_normalize_and_chunking_behavioral_oracle() {
    // 1. l2_normalize leaves zero and non-finite vectors untouched (guards `is_finite() && norm > 1e-12`).
    let mut zeros = [0.0f32, 0.0, 0.0];
    l2_normalize(&mut zeros);
    assert_eq!(zeros, [0.0, 0.0, 0.0]);

    let mut non_finite = [f32::INFINITY, 1.0, 0.0];
    l2_normalize(&mut non_finite);
    assert_eq!(non_finite[1], 1.0);

    // 2. chunk_text_segments respects word/newline boundaries, overlap clamping, and max_segments == 1.
    let sentence = "alpha beta gamma delta epsilon zeta";
    // max_chars = 16 -> ideal_end=16 falls inside "gamma" ("alpha beta gamma"),
    // word-boundary break backs up to space after "beta" (idx 10 >= min_break 8).
    let chunks = chunk_text_segments(sentence, 16, 4, 8);
    assert_eq!(chunks[0], "alpha beta");
    // With overlap = 4, chunk 1 starts 4 chars before break (so it overlaps "beta"!).
    assert!(
        chunks[1].starts_with("beta "),
        "expected overlap to include 'beta ', got {:?}",
        chunks
    );
    // Final chunk must cover the tail word "zeta".
    assert!(chunks.last().unwrap().ends_with("zeta"));

    // Explicit overlap > max_chars/2 is clamped to max_chars/2 (so progress still advances cleanly).
    let clamped = chunk_text_segments("abcdefghij klmnopqrst uvwxyz", 10, 99, 10);
    assert!(clamped.len() >= 3);
    assert_eq!(clamped[0], "abcdefghij");
    assert!(clamped[1].starts_with("fghij"));

    // max_segments == 1 slices at max_chars directly without looping.
    let single = chunk_text_segments("hello world extra", 5, 2, 1);
    assert_eq!(single, vec!["hello"]);

    // Newline-only break inside [min_break..ideal_end] splits on newline.
    let lines = "01234567\nabcdefghij";
    let line_chunks = chunk_text_segments(lines, 12, 0, 4);
    assert_eq!(line_chunks, vec!["01234567", "abcdefghij"]);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn vector_index_matches_bruteforce_reference_oracle(
        query_raw in finite_non_zero_vec(8),
        entries_spec in proptest::collection::vec(
            (0usize..6, 0usize..3, finite_non_zero_vec(8)),
            0..20
        ),
        modality_filter in prop::option::of(0usize..3),
        exclude_idx in prop::option::of(0usize..6),
        min_score in -1.0f32..1.0f32,
        limit in 0usize..10,
    ) {
        let modalities = [
            EmbeddingModality::Visual,
            EmbeddingModality::Text,
            EmbeddingModality::Audio,
        ];
        let ids: Vec<Uuid> = (1u128..=6).map(Uuid::from_u128).collect();
        let entries: Vec<StoredEmbedding> = entries_spec
            .iter()
            .enumerate()
            .map(|(seg_idx, (asset_i, mod_i, vec_raw))| {
                let q = QuantizedEmbedding::from_f32(vec_raw);
                StoredEmbedding {
                    asset_id: ids[*asset_i],
                    modality: modalities[*mod_i],
                    segment_index: seg_idx as i64,
                    segment_ref: format!("seg-{seg_idx}"),
                    vector: q.bytes,
                    scale: q.scale,
                }
            })
            .collect();

        let index = InMemoryVectorIndex::new("oracle-model".to_owned(), entries.clone());
        prop_assert_eq!(index.is_empty(), entries.is_empty());

        let mut query_unit = query_raw.clone();
        l2_normalize(&mut query_unit);
        let q_quant = QuantizedEmbedding::from_f32(&query_raw);
        let mod_filter = modality_filter.map(|i| modalities[i]);
        let exclude = exclude_idx.map(|i| ids[i]);

        // Verify search_f32 against independent brute-force oracle
        let actual_f32 = index.search_f32(&query_unit, mod_filter, min_score, limit);
        let mut expected_map: HashMap<Uuid, f32> = HashMap::new();
        for e in &entries {
            if mod_filter.is_some_and(|m| e.modality != m) {
                continue;
            }
            let s = cosine_similarity_f32_i8(&query_unit, &e.vector, e.scale);
            if s >= min_score {
                expected_map
                    .entry(e.asset_id)
                    .and_modify(|prev| *prev = prev.max(s))
                    .or_insert(s);
            }
        }
        let mut expected_f32: Vec<(Uuid, f32)> = expected_map.into_iter().collect();
        expected_f32.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if limit > 0 {
            expected_f32.truncate(limit);
        }
        prop_assert_eq!(&actual_f32, &expected_f32);

        // Verify search_i8 against independent brute-force oracle
        let actual_i8 = index.search_i8(&q_quant.bytes, q_quant.scale, mod_filter, exclude, min_score, limit);
        let mut expected_i8_map: HashMap<Uuid, f32> = HashMap::new();
        for e in &entries {
            if exclude == Some(e.asset_id) || mod_filter.is_some_and(|m| e.modality != m) {
                continue;
            }
            let s = cosine_similarity_i8_pair(&q_quant.bytes, q_quant.scale, &e.vector, e.scale);
            if s >= min_score {
                expected_i8_map
                    .entry(e.asset_id)
                    .and_modify(|prev| *prev = prev.max(s))
                    .or_insert(s);
            }
        }
        let mut expected_i8: Vec<(Uuid, f32)> = expected_i8_map.into_iter().collect();
        expected_i8.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if limit > 0 {
            expected_i8.truncate(limit);
        }
        prop_assert_eq!(&actual_i8, &expected_i8);
        if let Some(ex) = exclude {
            prop_assert!(actual_i8.iter().all(|(id, _)| *id != ex));
        }
    }
}

// ============================================================================
// Area C: Palette, pHash & Stateful `Linked == Managed` Differential Oracle
// ============================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn parse_hex_color_never_panics_on_arbitrary_unicode(input in any::<String>()) {
        // Explicit multi-byte edge cases with byte length 3 or 6 are also covered by arbitrary UTF-8.
        let _ = parse_hex_color(&input);
    }

    #[test]
    fn palette_hex_and_oklab_round_trip_and_metric_laws(
        a in any::<[u8; 3]>(),
        b in any::<[u8; 3]>(),
        c in any::<[u8; 3]>(),
        nibbles in (0u8..16, 0u8..16, 0u8..16),
    ) {
        // 6-digit hex round-trip (lowercase, uppercase, trimmed, without '#')
        let hex = format_hex(a);
        prop_assert_eq!(parse_hex_color(&hex), Some(a));
        prop_assert_eq!(parse_hex_color(&format!("  {}  ", hex.to_uppercase())), Some(a));
        prop_assert_eq!(parse_hex_color(&hex[1..]), Some(a));

        // 3-digit shorthand expansion
        let short = format!("#{:x}{:x}{:x}", nibbles.0, nibbles.1, nibbles.2);
        prop_assert_eq!(
            parse_hex_color(&short),
            Some([nibbles.0 * 17, nibbles.1 * 17, nibbles.2 * 17])
        );

        // sRGB <-> OkLab round-trip within ±1 per channel
        let lab_a = srgb_to_oklab(a);
        let lab_b = srgb_to_oklab(b);
        let lab_c = srgb_to_oklab(c);
        for v in lab_a {
            prop_assert!(v.is_finite());
        }
        let back = oklab_to_srgb(lab_a);
        for ch in 0..3 {
            prop_assert!(a[ch].abs_diff(back[ch]) <= 1, "a={a:?} back={back:?}");
        }

        // Euclidean metric axioms in OkLab
        let d_aa = oklab_distance(lab_a, lab_a);
        let d_ab = oklab_distance(lab_a, lab_b);
        let d_ba = oklab_distance(lab_b, lab_a);
        let d_bc = oklab_distance(lab_b, lab_c);
        let d_ac = oklab_distance(lab_a, lab_c);

        prop_assert_eq!(d_aa, 0.0);
        prop_assert_eq!(oklab_distance_sq(lab_a, lab_a), 0.0);
        prop_assert!((d_ab - d_ba).abs() < 1e-6);
        prop_assert!((d_ab * d_ab - oklab_distance_sq(lab_a, lab_b)).abs() < 1e-5);
        if a != b {
            prop_assert!(d_ab > 0.0, "distinct sRGB colors must have positive OkLab distance");
        }
        prop_assert!(d_ac <= d_ab + d_bc + 1e-5);
    }

    #[test]
    fn extract_palette_rgba_invariants(
        w in 1u32..=24,
        h in 1u32..=24,
        palette_seed in proptest::collection::vec(any::<[u8; 3]>(), 1..=6),
        max_colors in 0usize..=10,
    ) {
        let pixel_count = (w as usize) * (h as usize);
        let mut rgba = Vec::with_capacity(pixel_count * 4);
        for i in 0..pixel_count {
            let rgb = palette_seed[i % palette_seed.len()];
            rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }

        let summary = extract_palette_rgba(w, h, &rgba, max_colors);
        if max_colors == 0 {
            prop_assert!(summary.colors.is_empty());
            prop_assert!(summary.avg_luma.is_none());
        } else {
            prop_assert!(!summary.colors.is_empty());
            prop_assert!(summary.colors.len() <= max_colors.min(12));
            let weight_sum: f32 = summary.colors.iter().map(|c| c.weight).sum();
            prop_assert!((weight_sum - 1.0).abs() < 1e-3, "weight_sum={weight_sum}");

            for win in summary.colors.windows(2) {
                prop_assert!(win[0].weight >= win[1].weight - 1e-6);
            }
            for c in &summary.colors {
                prop_assert_eq!(&c.hex, &format_hex(c.rgb));
                prop_assert_eq!(c.oklab, srgb_to_oklab(c.rgb));
            }
            let luma = summary.avg_luma.expect("opaque image has avg_luma");
            prop_assert!(luma.is_finite() && (-1e-4..=1.001).contains(&luma));
            if let Some(cct) = summary.avg_cct {
                prop_assert!(cct.is_finite() && cct > 500.0 && cct < 50_000.0);
            }

            // Export format invariants (GPL & CSS)
            let gpl = palette_to_gpl("  Test Palette  ", &summary.colors);
            prop_assert!(gpl.starts_with("GIMP Palette\nName: Test Palette\n#\n"));
            let css = palette_to_css(&summary.colors);
            let css_valid = css.starts_with(":root {\n") && css.ends_with('}');
            prop_assert!(css_valid, "unexpected css export: {css:?}");
            for c in &summary.colors {
                prop_assert!(gpl.contains(&c.hex));
                prop_assert!(css.contains(&c.hex));
            }
        }

        // Solid single-color image collapses to 1 swatch close to that color
        let solid_rgb = palette_seed[0];
        let mut solid = Vec::with_capacity(pixel_count * 4);
        for _ in 0..pixel_count {
            solid.extend_from_slice(&[solid_rgb[0], solid_rgb[1], solid_rgb[2], 255]);
        }
        let solid_summary = extract_palette_rgba(w, h, &solid, 6);
        prop_assert_eq!(solid_summary.colors.len(), 1);
        for (actual_ch, expected_ch) in solid_summary.colors[0].rgb.iter().zip(solid_rgb) {
            prop_assert!(actual_ch.abs_diff(expected_ch) <= 1);
        }

        // Short buffer returns default empty summary
        if !rgba.is_empty() {
            let short = extract_palette_rgba(w, h, &rgba[..rgba.len() - 1], 6);
            prop_assert!(short.colors.is_empty());
        }
    }

    #[test]
    fn extract_svg_palette_invariants(
        colors in proptest::collection::vec(any::<[u8; 3]>(), 0..8),
        max_colors in 0usize..=8,
    ) {
        let mut svg = String::from("<svg>");
        for (idx, rgb) in colors.iter().enumerate() {
            if idx % 2 == 0 {
                svg.push_str(&format!(r#"<rect fill="{}"/>"#, format_hex(*rgb)));
            } else {
                svg.push_str(&format!(r#"<circle fill="rgb({}, {}, {})"/>"#, rgb[0], rgb[1], rgb[2]));
            }
        }
        svg.push_str("</svg>");

        let extracted = extract_svg_palette(&svg, max_colors);
        if max_colors == 0 || colors.is_empty() {
            prop_assert!(extracted.is_empty());
        } else {
            let unique: BTreeSet<[u8; 3]> = colors.iter().copied().collect();
            prop_assert_eq!(extracted.len(), unique.len().min(max_colors));
            let sum: f32 = extracted.iter().map(|c| c.weight).sum();
            prop_assert!((sum - 1.0).abs() < 1e-3);
            for c in &extracted {
                prop_assert!(unique.contains(&c.rgb));
            }
        }
    }
}

#[test]
fn extract_svg_palette_edge_cases_oracle() {
    // Shorthand 3-digit hex, repeated rgb() weighting, adjacent token after ')', and 8-digit hex ignored.
    let svg = r##"<svg>
        <rect fill="#0f0"/>
        <circle fill="rgb(10, 20, 30)"/><path fill="rgb(10,20,30)"/><rect fill="#112233"/>
        <line stroke="#12345678"/>
    </svg>"##;
    let extracted = extract_svg_palette(svg, 6);
    assert_eq!(extracted.len(), 3);
    // rgb(10, 20, 30) occurred twice (weight 0.5), #00ff00 and #112233 once each (weight 0.25).
    assert_eq!(extracted[0].rgb, [10, 20, 30]);
    assert!((extracted[0].weight - 0.5).abs() < 1e-4);
    let rgbs: BTreeSet<[u8; 3]> = extracted.iter().map(|c| c.rgb).collect();
    assert!(rgbs.contains(&[0, 255, 0]));
    assert!(rgbs.contains(&[0x11, 0x22, 0x33]));
    assert!(!rgbs.contains(&[0x12, 0x34, 0x56]));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn hamming_distance_metric_axioms(a in any::<u64>(), b in any::<u64>(), c in any::<u64>()) {
        prop_assert_eq!(hamming_distance(a, a), 0);
        prop_assert_eq!(hamming_distance(a, b), hamming_distance(b, a));
        prop_assert!(hamming_distance(a, b) <= 64);
        prop_assert_eq!(hamming_distance(a, !a), 64);
        prop_assert!(hamming_distance(a, c) <= hamming_distance(a, b) + hamming_distance(b, c));
    }

    #[test]
    fn compute_dhash_rgba_invariants(
        w in 1u32..=40,
        h in 1u32..=40,
        solid in any::<[u8; 4]>(),
    ) {
        let n = (w as usize) * (h as usize);
        let mut rgba = Vec::with_capacity(n * 4);
        for _ in 0..n {
            rgba.extend_from_slice(&solid);
        }
        // Solid color always hashes to 0 because every adjacent horizontal sample has equal luma.
        prop_assert_eq!(compute_dhash_rgba(w, h, &rgba), Some(0));
        // Short buffer or zero dimensions return None.
        prop_assert_eq!(compute_dhash_rgba(w, h, &rgba[..rgba.len() - 1]), None);
        prop_assert_eq!(compute_dhash_rgba(0, h, &rgba), None);
        prop_assert_eq!(compute_dhash_rgba(w, 0, &rgba), None);
    }

    #[test]
    fn compute_dhash_horizontal_ramp_scale_invariant(
        w in 18u32..=96,
        h in 16u32..=64,
    ) {
        // Strictly increasing left-to-right luminance ramp -> every left < right bit is 0,
        // wait: dHash sets bit when left > right! So a bright-to-dark ramp sets all 64 bits.
        let mut bright_to_dark = Vec::with_capacity((w as usize) * (h as usize) * 4);
        let mut dark_to_bright = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for _y in 0..h {
            for x in 0..w {
                let v = ((x * 255) / (w - 1)) as u8;
                dark_to_bright.extend_from_slice(&[v, v, v, 255]);
                let inv = 255 - v;
                bright_to_dark.extend_from_slice(&[inv, inv, inv, 255]);
            }
        }
        prop_assert_eq!(compute_dhash_rgba(w, h, &dark_to_bright), Some(0));
        prop_assert_eq!(compute_dhash_rgba(w, h, &bright_to_dark), Some(u64::MAX));
    }
}

#[test]
fn compute_dhash_regression_and_channel_sensitivity() {
    // Regression caught by proptest: 10x17 solid image previously flipped bit 63 from f64 ULP drift.
    let solid = [250u8, 49, 18, 221].repeat(10 * 17);
    assert_eq!(compute_dhash_rgba(10, 17, &solid), Some(0));

    // Exact 9x8 single-cell-per-pixel luminance check: left half brighter than right half
    // on row 0 only (bit 3 set, all other bits 0).
    let mut row0_step = vec![0u8; 9 * 8 * 4];
    for y in 0..8 {
        for x in 0..9 {
            let idx = (y * 9 + x) * 4;
            let v = if y == 0 && x <= 3 { 200 } else { 50 };
            row0_step[idx..idx + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    assert_eq!(compute_dhash_rgba(9, 8, &row0_step), Some(1u64 << 3));

    // Alpha compositing over mid-gray (128): transparent left (luma 128) > black right (luma 0).
    let mut alpha_vs_black = vec![0u8; 9 * 8 * 4];
    for y in 0..8 {
        for x in 0..9 {
            let idx = (y * 9 + x) * 4;
            if x < 5 {
                alpha_vs_black[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
            } else {
                alpha_vs_black[idx..idx + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
    let h_alpha = compute_dhash_rgba(9, 8, &alpha_vs_black).unwrap();
    // Column transition is at gx = 4 -> bit 4 on every one of the 8 rows.
    let expected_col4: u64 = (0..8).fold(0u64, |acc, r| acc | (1u64 << (r * 8 + 4)));
    assert_eq!(h_alpha, expected_col4);

    // Channel luminance ordering (Rec.709): green (0.7152) > red (0.2126) > blue (0.0722).
    let mut rgb_order = vec![0u8; 9 * 8 * 4];
    for y in 0..8 {
        for x in 0..9 {
            let idx = (y * 9 + x) * 4;
            let px = if x < 3 {
                [0, 255, 0, 255] // green
            } else if x < 6 {
                [255, 0, 0, 255] // red
            } else {
                [0, 0, 255, 255] // blue
            };
            rgb_order[idx..idx + 4].copy_from_slice(&px);
        }
    }
    let h_rgb = compute_dhash_rgba(9, 8, &rgb_order).unwrap();
    // Transitions at gx = 2 (green > red) and gx = 5 (red > blue) on all 8 rows.
    let expected_rgb: u64 = (0..8).fold(0u64, |acc, r| {
        acc | (1u64 << (r * 8 + 2)) | (1u64 << (r * 8 + 5))
    });
    assert_eq!(h_rgb, expected_rgb);

    // Pure blue > pure black verifies blue channel luminance weight (722 * cb).
    let mut blue_vs_black = vec![0u8; 9 * 8 * 4];
    for y in 0..8 {
        for x in 0..9 {
            let idx = (y * 9 + x) * 4;
            let px = if x == 0 {
                [0, 0, 255, 255]
            } else {
                [0, 0, 0, 255]
            };
            blue_vs_black[idx..idx + 4].copy_from_slice(&px);
        }
    }
    let expected_col0: u64 = (0..8).fold(0u64, |acc, r| acc | (1u64 << (r * 8)));
    assert_eq!(
        compute_dhash_rgba(9, 8, &blue_vs_black),
        Some(expected_col0)
    );

    // Semi-transparent (a=128) white pixel composited over mid-gray (128) is brighter than
    // opaque mid-gray [180, 180, 180, 255] -> ~192 > 180, while semi-transparent black (~64) < 80.
    // Also test per-channel semi-transparent pixels against exact opaque luminance equivalents.
    let mut semi_alpha = vec![0u8; 9 * 8 * 4];
    for y in 0..8 {
        for x in 0..9 {
            let idx = (y * 9 + x) * 4;
            let px = match x {
                // a=128 on [255,0,0] -> cr≈192, cg≈64, cb≈64 -> luma≈91.1 > [85,85,85,255]
                0 => [255, 0, 0, 128],
                1 => [85, 85, 85, 255],
                // a=128 on [0,255,0] -> cr≈64, cg≈192, cb≈64 -> luma≈155.5 > [150,150,150,255]
                2 => [0, 255, 0, 128],
                3 => [150, 150, 150, 255],
                // a=128 on [0,0,255] -> cr≈64, cg≈64, cb≈192 -> luma≈73.2 > [70,70,70,255]
                4 => [0, 0, 255, 128],
                5 => [70, 70, 70, 255],
                // a=128 on [0,0,0] -> cr≈64, cg≈64, cb≈64 -> luma≈64.0 > [60,60,60,255]
                6 => [0, 0, 0, 128],
                _ => [60, 60, 60, 255],
            };
            semi_alpha[idx..idx + 4].copy_from_slice(&px);
        }
    }
    let h_semi = compute_dhash_rgba(9, 8, &semi_alpha).unwrap();
    // gx=0>1, gx=2>3, gx=3>4, gx=4>5, gx=5>6, gx=6>7 (bits 0, 2, 3, 4, 5, 6 on every row)
    let expected_semi: u64 = (0..8).fold(0u64, |acc, r| acc | ((0b0111_1101u64) << (r * 8)));
    assert_eq!(h_semi, expected_semi);

    // 18x16 (2x2 pixels per cell): place a single bright pixel in the bottom-right corner
    // (x=7, y=9) of cell (gx=3, gy=4). Only exact cell bounds [x0..x1, y0..y1] pick it up.
    let mut cell_2x2 = vec![0u8; 18 * 16 * 4];
    for px in cell_2x2.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&[40, 40, 40, 255]);
    }
    let hot = (9 * 18 + 7) * 4;
    cell_2x2[hot..hot + 4].copy_from_slice(&[255, 255, 255, 255]);
    assert_eq!(
        compute_dhash_rgba(18, 16, &cell_2x2),
        Some(1u64 << (4 * 8 + 3))
    );

    // Sub-grid dimensions (4x4 < 9x8): ensures .max(y0 + 1) / .max(x0 + 1) keeps cells non-empty.
    let mut small = vec![0u8; 4 * 4 * 4];
    for y in 0..4 {
        for x in 0..4 {
            let idx = (y * 4 + x) * 4;
            let v = if x < 2 { 220 } else { 20 };
            small[idx..idx + 4].copy_from_slice(&[v, v, v, 255]);
        }
    }
    let h_small = compute_dhash_rgba(4, 4, &small).unwrap();
    assert_ne!(h_small, 0);
}

// ============================================================================
// Area C2: Stateful Differential Oracle (`LibraryKind::Linked` == `Managed`)
// ============================================================================

#[derive(Debug, Clone)]
enum CatalogOp {
    AddTag {
        asset: usize,
        tag_idx: usize,
    },
    RemoveTag {
        asset: usize,
        tag_idx: usize,
    },
    SetRating {
        asset: usize,
        rating: u8,
    },
    SetNotes {
        asset: usize,
        note_idx: usize,
    },
    SetFavorite {
        asset: usize,
        value: bool,
    },
    SetTrashed {
        asset: usize,
        value: bool,
    },
    AddComment {
        asset: usize,
        x: f64,
        y: f64,
        body_idx: usize,
    },
    EditComment {
        asset: usize,
        comment_slot: usize,
        body_idx: usize,
    },
    MoveComment {
        asset: usize,
        comment_slot: usize,
        x: f64,
        y: f64,
    },
    DeleteComment {
        asset: usize,
        comment_slot: usize,
    },
    Query {
        view_idx: usize,
        needle_idx: usize,
    },
}

fn catalog_op_strategy() -> impl Strategy<Value = CatalogOp> {
    prop_oneof![
        (0usize..3, 0usize..3).prop_map(|(asset, tag_idx)| CatalogOp::AddTag { asset, tag_idx }),
        (0usize..3, 0usize..3).prop_map(|(asset, tag_idx)| CatalogOp::RemoveTag { asset, tag_idx }),
        (0usize..3, 0u8..=6).prop_map(|(asset, rating)| CatalogOp::SetRating { asset, rating }),
        (0usize..3, 0usize..4)
            .prop_map(|(asset, note_idx)| CatalogOp::SetNotes { asset, note_idx }),
        (0usize..3, any::<bool>())
            .prop_map(|(asset, value)| CatalogOp::SetFavorite { asset, value }),
        (0usize..3, any::<bool>())
            .prop_map(|(asset, value)| CatalogOp::SetTrashed { asset, value }),
        (0usize..3, 0.0f64..=1.0, 0.0f64..=1.0, 0usize..4).prop_map(|(asset, x, y, body_idx)| {
            CatalogOp::AddComment {
                asset,
                x,
                y,
                body_idx,
            }
        }),
        (0usize..3, 0usize..3, 0usize..4).prop_map(|(asset, comment_slot, body_idx)| {
            CatalogOp::EditComment {
                asset,
                comment_slot,
                body_idx,
            }
        }),
        (0usize..3, 0usize..3, 0.0f64..=1.0, 0.0f64..=1.0).prop_map(
            |(asset, comment_slot, x, y)| CatalogOp::MoveComment {
                asset,
                comment_slot,
                x,
                y,
            }
        ),
        (0usize..3, 0usize..3).prop_map(|(asset, comment_slot)| CatalogOp::DeleteComment {
            asset,
            comment_slot
        }),
        (0usize..3, 0usize..8).prop_map(|(view_idx, needle_idx)| CatalogOp::Query {
            view_idx,
            needle_idx
        }),
    ]
}

const TAGS: [&str; 3] = ["ui", "hero", "draft"];
const NOTES: [&str; 4] = ["", "Landing page", "Città moderna", "Updated v2"];
const COMMENTS: [&str; 4] = ["Fix contrast", "Looks great", "Check padding", ""];
const QUERIES: [&str; 8] = [
    "",
    "tag:ui",
    "-tag:draft",
    "untagged",
    "rating:>=3",
    "format:png",
    "città",
    "hero",
];

#[derive(Debug, PartialEq)]
struct NormalizedAssetSnapshot {
    name: String,
    favorite: bool,
    trashed: bool,
    rating: u8,
    notes: String,
    tags: Vec<String>,
    comments: Vec<([i64; 2], String)>,
}

async fn snapshot_catalog(
    catalog: &mut Catalog,
    ids: &[Uuid],
) -> BTreeMap<usize, NormalizedAssetSnapshot> {
    let org = catalog.organization().await.unwrap();
    let all = catalog
        .find_filtered(AssetView::All, "", None, false)
        .await
        .unwrap();
    let trash = catalog
        .find_filtered(AssetView::Trash, "", None, false)
        .await
        .unwrap();

    let mut states = HashMap::new();
    let mut names = HashMap::new();
    for (asset, state) in all.into_iter().chain(trash) {
        states.insert(asset.id, state);
        names.insert(asset.id, asset.display_name);
    }

    let mut out = BTreeMap::new();
    for (idx, &id) in ids.iter().enumerate() {
        let details = org.assets.get(&id);
        let state = states.get(&id).copied().unwrap_or_default();
        let comments = catalog
            .point_comments(id)
            .await
            .unwrap()
            .into_iter()
            .map(|c| {
                (
                    [
                        (c.point[0] * 1e6).round() as i64,
                        (c.point[1] * 1e6).round() as i64,
                    ],
                    c.body,
                )
            })
            .collect();
        out.insert(
            idx,
            NormalizedAssetSnapshot {
                name: names.get(&id).cloned().unwrap_or_default(),
                favorite: state.favorite,
                trashed: state.trashed,
                rating: details.map_or(0, |d| d.rating),
                notes: details.map_or_else(String::new, |d| d.notes.clone()),
                tags: details.map_or_else(Vec::new, |d| d.tags.clone()),
                comments,
            },
        );
    }
    out
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn linked_and_managed_catalogs_behave_identically(
        ops in proptest::collection::vec(catalog_op_strategy(), 1..=16)
    ) {
        let fixture = Fixture::new();
        let src_dir = fixture.0.join("src");
        fs::create_dir(&src_dir).unwrap();
        let f0 = src_dir.join("alpha_hero.png");
        let f1 = src_dir.join("beta_photo.jpg");
        let f2 = src_dir.join("gamma_citta.svg");
        fs::write(&f0, PNG).unwrap();
        fs::write(&f1, JPEG).unwrap();
        fs::write(
            &f2,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect fill="#2244ff"/><text>Città</text></svg>"##,
        ).unwrap();

        let linked_path = fixture.0.join("linked.sqlite");
        let managed_pkg = fixture.0.join("Managed.assetcraft");
        fs::create_dir(&managed_pkg).unwrap();
        let managed_path = managed_pkg.join(CATALOG);

        block_on(async {
            let mut linked = Catalog::create_with_kind(
                &linked_path,
                "Oracle",
                &Appearance::default(),
                LibraryKind::Linked,
            )
            .await
            .unwrap();
            let mut managed = Catalog::create_with_kind(
                &managed_path,
                "Oracle",
                &Appearance::default(),
                LibraryKind::Managed,
            )
            .await
            .unwrap();

            for tag in TAGS {
                linked.create_tag(tag).await.unwrap();
                managed.create_tag(tag).await.unwrap();
            }

            let inputs = vec![f0, f1, f2];
            let linked_ids: Vec<Uuid> = linked
                .add(&inputs)
                .await
                .unwrap()
                .into_iter()
                .map(|a| match a {
                    Added::Imported(asset) => asset.id,
                    other => panic!("unexpected linked add: {other:?}"),
                })
                .collect();
            let managed_ids: Vec<Uuid> = managed
                .add(&inputs)
                .await
                .unwrap()
                .into_iter()
                .map(|a| match a {
                    Added::Imported(asset) => asset.id,
                    other => panic!("unexpected managed add: {other:?}"),
                })
                .collect();

            linked.index_unindexed(10).await.unwrap();
            managed.index_unindexed(10).await.unwrap();

            let mut linked_comments: [Vec<i64>; 3] = Default::default();
            let mut managed_comments: [Vec<i64>; 3] = Default::default();

            for op in &ops {
                match *op {
                    CatalogOp::AddTag { asset, tag_idx } => {
                        let edit = MetadataEdit::Tags {
                            add: vec![TAGS[tag_idx].to_owned()],
                            remove: Vec::new(),
                        };
                        let rl = linked.edit_metadata(&[linked_ids[asset]], &edit).await;
                        let rm = managed.edit_metadata(&[managed_ids[asset]], &edit).await;
                        assert_eq!(rl.is_ok(), rm.is_ok(), "AddTag mismatch: {rl:?} vs {rm:?}");
                    }
                    CatalogOp::RemoveTag { asset, tag_idx } => {
                        let edit = MetadataEdit::Tags {
                            add: Vec::new(),
                            remove: vec![TAGS[tag_idx].to_owned()],
                        };
                        let rl = linked.edit_metadata(&[linked_ids[asset]], &edit).await;
                        let rm = managed.edit_metadata(&[managed_ids[asset]], &edit).await;
                        assert_eq!(rl.is_ok(), rm.is_ok(), "RemoveTag mismatch: {rl:?} vs {rm:?}");
                    }
                    CatalogOp::SetRating { asset, rating } => {
                        let edit = MetadataEdit::Rating(rating);
                        let rl = linked.edit_metadata(&[linked_ids[asset]], &edit).await;
                        let rm = managed.edit_metadata(&[managed_ids[asset]], &edit).await;
                        assert_eq!(rl.is_ok(), rm.is_ok(), "SetRating mismatch: {rl:?} vs {rm:?}");
                    }
                    CatalogOp::SetNotes { asset, note_idx } => {
                        let edit = MetadataEdit::Notes(NOTES[note_idx].to_owned());
                        let rl = linked.edit_metadata(&[linked_ids[asset]], &edit).await;
                        let rm = managed.edit_metadata(&[managed_ids[asset]], &edit).await;
                        assert_eq!(rl.is_ok(), rm.is_ok(), "SetNotes mismatch: {rl:?} vs {rm:?}");
                    }
                    CatalogOp::SetFavorite { asset, value } => {
                        let rl = linked.set_favorite(linked_ids[asset], value).await;
                        let rm = managed.set_favorite(managed_ids[asset], value).await;
                        assert_eq!(rl.is_ok(), rm.is_ok(), "SetFavorite mismatch: {rl:?} vs {rm:?}");
                    }
                    CatalogOp::SetTrashed { asset, value } => {
                        let rl = linked.set_trashed(linked_ids[asset], value).await;
                        let rm = managed.set_trashed(managed_ids[asset], value).await;
                        assert_eq!(rl.is_ok(), rm.is_ok(), "SetTrashed mismatch: {rl:?} vs {rm:?}");
                    }
                    CatalogOp::AddComment { asset, x, y, body_idx } => {
                        let rl = linked
                            .add_point_comment(linked_ids[asset], [x, y], COMMENTS[body_idx])
                            .await;
                        let rm = managed
                            .add_point_comment(managed_ids[asset], [x, y], COMMENTS[body_idx])
                            .await;
                        assert_eq!(rl.is_ok(), rm.is_ok(), "AddComment mismatch: {rl:?} vs {rm:?}");
                        if let (Ok(cl), Ok(cm)) = (rl, rm) {
                            linked_comments[asset].push(cl.id);
                            managed_comments[asset].push(cm.id);
                        }
                    }
                    CatalogOp::EditComment { asset, comment_slot, body_idx } => {
                        let lid = linked_comments[asset]
                            .get(comment_slot)
                            .copied()
                            .unwrap_or(999_999);
                        let mid = managed_comments[asset]
                            .get(comment_slot)
                            .copied()
                            .unwrap_or(999_999);
                        let rl = linked
                            .edit_point_comment(linked_ids[asset], lid, COMMENTS[body_idx])
                            .await;
                        let rm = managed
                            .edit_point_comment(managed_ids[asset], mid, COMMENTS[body_idx])
                            .await;
                        assert_eq!(rl.is_ok(), rm.is_ok(), "EditComment mismatch: {rl:?} vs {rm:?}");
                    }
                    CatalogOp::MoveComment { asset, comment_slot, x, y } => {
                        let lid = linked_comments[asset]
                            .get(comment_slot)
                            .copied()
                            .unwrap_or(999_999);
                        let mid = managed_comments[asset]
                            .get(comment_slot)
                            .copied()
                            .unwrap_or(999_999);
                        let rl = linked
                            .move_point_comment(linked_ids[asset], lid, [x, y])
                            .await;
                        let rm = managed
                            .move_point_comment(managed_ids[asset], mid, [x, y])
                            .await;
                        assert_eq!(rl.is_ok(), rm.is_ok(), "MoveComment mismatch: {rl:?} vs {rm:?}");
                    }
                    CatalogOp::DeleteComment { asset, comment_slot } => {
                        let lid = linked_comments[asset]
                            .get(comment_slot)
                            .copied()
                            .unwrap_or(999_999);
                        let mid = managed_comments[asset]
                            .get(comment_slot)
                            .copied()
                            .unwrap_or(999_999);
                        let rl = linked.delete_point_comment(linked_ids[asset], lid).await;
                        let rm = managed.delete_point_comment(managed_ids[asset], mid).await;
                        assert_eq!(rl.is_ok(), rm.is_ok(), "DeleteComment mismatch: {rl:?} vs {rm:?}");
                        if rl.is_ok() && comment_slot < linked_comments[asset].len() {
                            linked_comments[asset].remove(comment_slot);
                            managed_comments[asset].remove(comment_slot);
                        }
                    }
                    CatalogOp::Query { view_idx, needle_idx } => {
                        let view = match view_idx {
                            0 => AssetView::All,
                            1 => AssetView::Favorites,
                            _ => AssetView::Trash,
                        };
                        let needle = QUERIES[needle_idx];
                        let rl: Vec<(String, bool, bool)> = linked
                            .find_filtered(view.clone(), needle, None, false)
                            .await
                            .unwrap()
                            .into_iter()
                            .map(|(a, s)| (a.display_name, s.favorite, s.trashed))
                            .collect();
                        let rm: Vec<(String, bool, bool)> = managed
                            .find_filtered(view.clone(), needle, None, false)
                            .await
                            .unwrap()
                            .into_iter()
                            .map(|(a, s)| (a.display_name, s.favorite, s.trashed))
                            .collect();
                        assert_eq!(rl, rm, "Query mismatch for view={view:?} needle={needle:?}");
                    }
                }
            }

            let snap_l = snapshot_catalog(&mut linked, &linked_ids).await;
            let snap_m = snapshot_catalog(&mut managed, &managed_ids).await;
            assert_eq!(snap_l, snap_m, "Linked vs Managed state diverged after ops={ops:?}");

            linked.close().await.unwrap();
            managed.close().await.unwrap();
        });
    }
}
