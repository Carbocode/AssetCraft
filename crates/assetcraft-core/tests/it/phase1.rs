use crate::common::{CATALOG, Fixture};
use assetcraft::palette::{palette_to_css, palette_to_gpl};
use assetcraft::{
    Added, Appearance, AssetView, Catalog, ColorFilter, DuplicateKind, Error, LibraryKind,
    MetadataEdit, OrientationFilter, SmartFolderRules,
};
use futures_executor::block_on;
use std::fs;
use std::path::PathBuf;

/// Generate a valid uncompressed RGBA PNG of size `w x h` with a custom pixel generator.
fn make_png(w: u32, h: u32, mut pixel: impl FnMut(u32, u32) -> [u8; 4]) -> Vec<u8> {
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
    for y in 0..h {
        raw.push(0); // filter type None
        for x in 0..w {
            raw.extend_from_slice(&pixel(x, y));
        }
    }

    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut encoder, &raw).unwrap();
    let compressed = encoder.finish().unwrap();

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &compressed);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

fn phase1_full_workflow(kind: LibraryKind) {
    let fixture = Fixture::new();
    let catalog_path = if kind == LibraryKind::Managed {
        let package = fixture.0.join("Phase1.assetcraft");
        fs::create_dir(&package).unwrap();
        package.join(CATALOG)
    } else {
        fixture.0.join(CATALOG)
    };

    // 1. Landscape red+blue PNG (opaque)
    let red_blue_path = fixture.0.join("hero_banner.png");
    let red_blue_bytes = make_png(40, 20, |x, _| {
        if x < 20 {
            [220, 30, 30, 255]
        } else {
            [25, 70, 220, 255]
        }
    });
    fs::write(&red_blue_path, &red_blue_bytes).unwrap();

    // 2. Portrait green PNG with real transparency
    let green_alpha_path = fixture.0.join("icon_leaf.png");
    let green_alpha_bytes = make_png(20, 40, |x, y| {
        if x < 4 && y < 4 {
            [0, 0, 0, 0]
        } else {
            [30, 190, 60, 255]
        }
    });
    fs::write(&green_alpha_path, &green_alpha_bytes).unwrap();

    // 3. SVG with exact vector colors + native text (including Italian accents)
    let svg_path = fixture.0.join("poster_citta.svg");
    let svg_content = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
        <title>Manifesto Città Moderna</title>
        <rect width="100" height="100" fill="#ffaa00"/>
        <circle cx="50" cy="50" r="30" fill="#112233"/>
        <text x="10" y="20">Architettura creativa</text>
    </svg>"##;
    fs::write(&svg_path, svg_content).unwrap();

    block_on(async {
        let mut catalog =
            Catalog::create_with_kind(&catalog_path, "Phase 1 Test", &Appearance::default(), kind)
                .await
                .unwrap();

        let added = catalog
            .add(&[
                red_blue_path.clone(),
                green_alpha_path.clone(),
                svg_path.clone(),
            ])
            .await
            .unwrap();
        let ids: Vec<_> = added
            .into_iter()
            .map(|item| match item {
                Added::Imported(asset) => asset.id,
                other => panic!("expected imported asset, got {other:?}"),
            })
            .collect();
        let (hero_id, leaf_id, svg_id) = (ids[0], ids[1], ids[2]);

        // Index all unindexed assets
        assert_eq!(catalog.unindexed_count().await.unwrap(), 3);
        let indexed = catalog.index_unindexed(10).await.unwrap();
        assert_eq!(indexed, 3);
        assert_eq!(catalog.unindexed_count().await.unwrap(), 0);

        // Verify metadata & dimensions & alpha
        let hero_meta = catalog.asset_meta(hero_id).await.unwrap().unwrap();
        assert_eq!((hero_meta.width, hero_meta.height), (Some(40), Some(20)));
        assert!(!hero_meta.has_alpha);
        assert!(hero_meta.phash.is_some());

        let leaf_meta = catalog.asset_meta(leaf_id).await.unwrap().unwrap();
        assert_eq!((leaf_meta.width, leaf_meta.height), (Some(20), Some(40)));
        assert!(leaf_meta.has_alpha);

        let svg_meta = catalog.asset_meta(svg_id).await.unwrap().unwrap();
        assert_eq!((svg_meta.width, svg_meta.height), (Some(100), Some(100)));
        assert!(svg_meta.has_alpha);

        // Verify OkLab palette & GPL/CSS export
        let hero_colors = catalog.asset_colors(hero_id).await.unwrap();
        assert!(hero_colors.len() >= 2);
        assert!(palette_to_gpl("Hero", &hero_colors).starts_with("GIMP Palette"));
        assert!(palette_to_css(&hero_colors).contains("--palette-1:"));

        let svg_colors = catalog.asset_colors(svg_id).await.unwrap();
        let svg_hexes: Vec<&str> = svg_colors.iter().map(|c| c.hex.as_str()).collect();
        assert!(svg_hexes.contains(&"#ffaa00"));
        assert!(svg_hexes.contains(&"#112233"));

        // Multi-color perceptual OkLab search: red + blue matches ONLY hero_banner
        let red = ColorFilter::from_hex("#dc1e1e", 0.12).unwrap();
        let blue = ColorFilter::from_hex("#1946dc", 0.12).unwrap();
        let multi = catalog.find_by_colors(&[red, blue]).await.unwrap();
        assert_eq!(multi.len(), 1);
        assert_eq!(multi[0].0.id, hero_id);

        // Query string color + orientation + alpha filters
        let query_hits = catalog
            .find("color:#1ebe3c has:alpha orient:portrait")
            .await
            .unwrap();
        assert_eq!(query_hits.len(), 1);
        assert_eq!(query_hits[0].id, leaf_id);

        // Native SVG text + diacritic-insensitive FTS5 search ("citta" matches "Città")
        let svg_text = catalog.asset_text(svg_id).await.unwrap();
        assert!(svg_text.native_text.contains("Architettura creativa"));
        let fts_hits = catalog.find("citta moderna").await.unwrap();
        assert_eq!(fts_hits.len(), 1);
        assert_eq!(fts_hits[0].id, svg_id);

        // Source URL & Notes & Exclusion operator
        catalog
            .edit_metadata(
                &[hero_id],
                &MetadataEdit::SourceUrl("https://example.com/design-system".to_owned()),
            )
            .await
            .unwrap();
        catalog
            .edit_metadata(&[hero_id], &MetadataEdit::Rating(5))
            .await
            .unwrap();
        let org = catalog.organization().await.unwrap();
        assert_eq!(
            org.assets[&hero_id].source_url,
            "https://example.com/design-system"
        );
        let url_hits = catalog.find("design-system").await.unwrap();
        assert_eq!(url_hits.len(), 1);
        assert_eq!(url_hits[0].id, hero_id);

        let excluded = catalog.find("architettura -creativa").await.unwrap();
        assert!(excluded.is_empty());

        // Tag hierarchy (Design -> UI) + Alias (interfaccia -> UI) + Cycle prevention
        catalog.create_tag("Design").await.unwrap();
        catalog.create_tag("UI").await.unwrap();
        catalog
            .set_tag_metadata("UI", Some("#3b82f6"), Some("Design"))
            .await
            .unwrap();
        assert!(matches!(
            catalog.set_tag_metadata("Design", None, Some("UI")).await,
            Err(Error::InvalidRecord("tag parent cycle"))
        ));
        catalog.add_tag_alias("UI", "interfaccia").await.unwrap();
        catalog
            .edit_metadata(
                &[leaf_id],
                &MetadataEdit::Tags {
                    add: vec!["UI".to_owned()],
                    remove: Vec::new(),
                },
            )
            .await
            .unwrap();

        // Searching parent tag "Design" or alias "interfaccia" finds asset tagged "UI"
        let by_parent = catalog
            .find_in(AssetView::Tag("Design".to_owned()), "")
            .await
            .unwrap();
        assert_eq!(by_parent.len(), 1);
        assert_eq!(by_parent[0].0.id, leaf_id);

        let by_alias = catalog.find("interfaccia").await.unwrap();
        assert_eq!(by_alias.len(), 1);
        assert_eq!(by_alias[0].id, leaf_id);

        let tags_info = catalog.tags_info().await.unwrap();
        let ui_tag = tags_info.iter().find(|t| t.name == "UI").unwrap();
        assert_eq!(ui_tag.parent.as_deref(), Some("Design"));
        assert_eq!(ui_tag.color.as_deref(), Some("#3b82f6"));
        assert_eq!(ui_tag.aliases, vec!["interfaccia"]);

        // Smart Folder CRUD & evaluation
        let sf_rules = SmartFolderRules {
            formats: vec!["png".to_owned()],
            min_rating: Some(4),
            orientation: Some(OrientationFilter::Landscape),
            ..SmartFolderRules::default()
        };
        let sf = catalog
            .create_smart_folder("Top Banners", Appearance::default(), &sf_rules)
            .await
            .unwrap();
        let sf_hits = catalog
            .find_in(AssetView::SmartFolder(sf.id), "")
            .await
            .unwrap();
        assert_eq!(sf_hits.len(), 1);
        assert_eq!(sf_hits[0].0.id, hero_id);
        assert_eq!(catalog.smart_folders().await.unwrap().len(), 1);
        catalog.delete_smart_folder(sf.id).await.unwrap();
        assert!(catalog.smart_folders().await.unwrap().is_empty());

        catalog.close().await.unwrap();
    });
}

#[test]
fn phase1_intelligence_works_identically_on_linked_and_managed_libraries() {
    phase1_full_workflow(LibraryKind::Linked);
    phase1_full_workflow(LibraryKind::Managed);
}

#[test]
fn perceptual_duplicates_and_metadata_merge_work_on_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let catalog_path = if kind == LibraryKind::Managed {
            let package = fixture.0.join("Dupes.assetcraft");
            fs::create_dir(&package).unwrap();
            package.join(CATALOG)
        } else {
            fixture.0.join(CATALOG)
        };

        // Two visually identical gradient PNGs at different resolutions (different SHA-256, same dHash!)
        let grad_a: PathBuf = fixture.0.join("grad_large.png");
        let grad_b: PathBuf = fixture.0.join("grad_small.png");
        fs::write(
            &grad_a,
            make_png(36, 32, |x, y| {
                let v = ((x * 255) / 35) as u8;
                let g = ((y * 255) / 31) as u8;
                [v, g, 100, 255]
            }),
        )
        .unwrap();
        fs::write(
            &grad_b,
            make_png(18, 16, |x, y| {
                let v = ((x * 255) / 17) as u8;
                let g = ((y * 255) / 15) as u8;
                [v, g, 100, 255]
            }),
        )
        .unwrap();

        block_on(async {
            let mut catalog = Catalog::create_with_kind(
                &catalog_path,
                "Dupes Test",
                &Appearance::default(),
                kind,
            )
            .await
            .unwrap();

            let added = catalog
                .add(&[grad_a.clone(), grad_b.clone()])
                .await
                .unwrap();
            let id_a = match &added[0] {
                Added::Imported(a) => a.id,
                other => panic!("unexpected {other:?}"),
            };
            let id_b = match &added[1] {
                Added::Imported(a) => a.id,
                other => panic!("unexpected {other:?}"),
            };
            catalog.index_unindexed(10).await.unwrap();

            let groups = catalog.find_duplicates(4).await.unwrap();
            assert_eq!(groups.len(), 1);
            assert!(matches!(
                groups[0].kind,
                DuplicateKind::VisualPerceptual { .. }
            ));
            assert_eq!(groups[0].assets.len(), 2);

            // Attach distinct metadata to grad_b and merge into grad_a
            catalog.create_tag("Gradient").await.unwrap();
            let cat = catalog.create_category(None, "Backgrounds").await.unwrap();
            catalog
                .edit_metadata(
                    &[id_b],
                    &MetadataEdit::Tags {
                        add: vec!["Gradient".to_owned()],
                        remove: Vec::new(),
                    },
                )
                .await
                .unwrap();
            catalog
                .edit_metadata(
                    &[id_b],
                    &MetadataEdit::Category {
                        id: cat,
                        linked: true,
                    },
                )
                .await
                .unwrap();
            catalog
                .edit_metadata(&[id_b], &MetadataEdit::Notes("From duplicate".to_owned()))
                .await
                .unwrap();
            catalog
                .edit_metadata(
                    &[id_b],
                    &MetadataEdit::SourceUrl("https://example.com/grad".to_owned()),
                )
                .await
                .unwrap();
            catalog
                .edit_metadata(&[id_b], &MetadataEdit::Rating(4))
                .await
                .unwrap();
            catalog.set_favorite(id_b, true).await.unwrap();
            catalog
                .add_point_comment(id_b, [0.5, 0.5], "Nice highlight")
                .await
                .unwrap();

            // Repeat metadata-only merge first to verify point comments & notes are idempotent.
            catalog
                .merge_duplicates(id_a, &[id_b], false)
                .await
                .unwrap();
            assert_eq!(catalog.point_comments(id_a).await.unwrap().len(), 1);
            catalog.merge_duplicates(id_a, &[id_b], true).await.unwrap();

            let org = catalog.organization().await.unwrap();
            let kept = &org.assets[&id_a];
            assert_eq!(kept.tags, vec!["Gradient"]);
            assert_eq!(kept.categories, vec![cat]);
            assert_eq!(kept.rating, 4);
            assert!(kept.notes.contains("From duplicate"));
            assert_eq!(kept.source_url, "https://example.com/grad");
            assert_eq!(catalog.point_comments(id_a).await.unwrap().len(), 1);
            // Kept asset must inherit favorite state from the merged duplicate.
            let favorites = catalog.find_in(AssetView::Favorites, "").await.unwrap();
            assert!(
                favorites.iter().any(|(asset, _)| asset.id == id_a),
                "kept asset should be in Favorites after merging a favorited duplicate"
            );

            // Duplicate is trashed and no longer appears in duplicate groups
            let trashed = catalog.find_in(AssetView::Trash, "").await.unwrap();
            assert_eq!(trashed.len(), 1);
            assert_eq!(trashed[0].0.id, id_b);
            assert!(catalog.find_duplicates(4).await.unwrap().is_empty());

            catalog.close().await.unwrap();
        });
    }
}

#[test]
fn regressions_svg_search_duplicates_and_atomic_tags_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let catalog_path = if kind == LibraryKind::Managed {
            let package = fixture.0.join("Regressions.assetcraft");
            fs::create_dir(&package).unwrap();
            package.join(CATALOG)
        } else {
            fixture.0.join(CATALOG)
        };

        // 1. SVG with XML entities, href="#abcdef" (must NOT count as a paint color),
        //    fractional viewBox width/height (must NOT round to 0), and a real fill color.
        let svg_path = fixture.0.join("entities_and_href.svg");
        fs::write(
            &svg_path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 0.4 0.3">
                <defs><linearGradient id="abcdef"/></defs>
                <use href="#abcdef"/>
                <rect width="1" height="1" fill="#22aa55"/>
                <text>Alpha &amp; Omega &lt;Studio&gt;</text>
            </svg>"##,
        )
        .unwrap();

        // 2. Two flat/ramp images (low-info dHash = 0 on flat vs subtle ramp) must NOT collide.
        let flat_path = fixture.0.join("flat_gray.png");
        let ramp_path = fixture.0.join("vertical_ramp.png");
        fs::write(&flat_path, make_png(32, 32, |_, _| [120, 120, 120, 255])).unwrap();
        fs::write(
            &ramp_path,
            make_png(32, 32, |_, y| {
                let v = ((y * 255) / 31) as u8;
                [v, v, v, 255]
            }),
        )
        .unwrap();

        // 3. Exact 2x lossless copy of a checkerboard pattern produces identical dHash (dist == 0).
        let img_1x = fixture.0.join("pattern_1x.png");
        let img_2x = fixture.0.join("pattern_2x.png");
        fs::write(
            &img_1x,
            make_png(16, 16, |x, y| {
                let v = if ((x / 2) + (y / 2)) % 2 == 0 {
                    220
                } else {
                    30
                };
                [v, (x * 15) as u8, (y * 15) as u8, 255]
            }),
        )
        .unwrap();
        fs::write(
            &img_2x,
            make_png(32, 32, |x, y| {
                let sx = x / 2;
                let sy = y / 2;
                let v = if ((sx / 2) + (sy / 2)) % 2 == 0 {
                    220
                } else {
                    30
                };
                [v, (sx * 15) as u8, (sy * 15) as u8, 255]
            }),
        )
        .unwrap();

        // 4. Portrait vs Landscape PNGs to test SmartFolder + conflicting interactive orientation.
        let wide_path = fixture.0.join("banner_wide.png");
        fs::write(&wide_path, make_png(40, 20, |_, _| [200, 50, 50, 255])).unwrap();

        block_on(async {
            let mut catalog = Catalog::create_with_kind(
                &catalog_path,
                "Regressions",
                &Appearance::default(),
                kind,
            )
            .await
            .unwrap();
            let added = catalog
                .add(&[
                    svg_path.clone(),
                    flat_path.clone(),
                    ramp_path.clone(),
                    img_1x.clone(),
                    img_2x.clone(),
                    wide_path.clone(),
                ])
                .await
                .unwrap();
            let ids: Vec<_> = added
                .iter()
                .map(|a| match a {
                    Added::Imported(asset) => asset.id,
                    other => panic!("unexpected {other:?}"),
                })
                .collect();
            let svg_id = ids[0];
            let flat_id = ids[1];
            let ramp_id = ids[2];
            let p1_id = ids[3];
            let p2_id = ids[4];

            catalog.index_unindexed(20).await.unwrap();

            // SVG checks: fractional dims clamped to >= 1, XML entities decoded, href="#abcdef" ignored.
            let svg_meta = catalog.asset_meta(svg_id).await.unwrap().unwrap();
            assert_eq!(svg_meta.width, Some(1));
            assert_eq!(svg_meta.height, Some(1));
            let svg_text = catalog.asset_text(svg_id).await.unwrap();
            assert!(svg_text.native_text.contains("Alpha & Omega <Studio>"));
            let svg_colors = catalog.asset_colors(svg_id).await.unwrap();
            assert_eq!(svg_colors.len(), 1);
            assert_eq!(svg_colors[0].hex, "#22aa55");

            // Visual duplicates: 1x and 2x copies match with distance 0; flat gray vs vertical ramp do NOT!
            let dupes = catalog.find_duplicates(0).await.unwrap();
            assert!(
                dupes.iter().any(|g| {
                    let g_ids: Vec<_> = g.assets.iter().map(|a| a.id).collect();
                    g_ids.contains(&p1_id) && g_ids.contains(&p2_id)
                }),
                "2x exact lossless copy must match 1x at Hamming distance 0"
            );
            assert!(
                !dupes.iter().any(|g| {
                    let g_ids: Vec<_> = g.assets.iter().map(|a| a.id).collect();
                    g_ids.contains(&flat_id) && g_ids.contains(&ramp_id)
                }),
                "flat gray and vertical ramp must NOT be grouped as duplicates"
            );

            // SmartFolder + conflicting interactive orientation must intersect (return 0), never overwrite.
            let sf = catalog
                .create_smart_folder(
                    "Landscape Only",
                    Appearance::default(),
                    &SmartFolderRules {
                        orientation: Some(OrientationFilter::Landscape),
                        ..SmartFolderRules::default()
                    },
                )
                .await
                .unwrap();
            let conflicting = SmartFolderRules {
                orientation: Some(OrientationFilter::Portrait),
                ..SmartFolderRules::default()
            };
            let (hits, _, _) = catalog
                .browse_snapshot_with_rules(
                    AssetView::SmartFolder(sf.id),
                    "",
                    None,
                    true,
                    Some(&conflicting),
                )
                .await
                .unwrap();
            assert!(
                hits.is_empty(),
                "Landscape smart folder + Portrait filter must intersect to empty"
            );

            // `ext:` filters by filename extension while `format:` filters by canonical Format.
            let ext_svg = catalog.find("ext:svg").await.unwrap();
            assert_eq!(ext_svg.len(), 1);
            assert_eq!(ext_svg[0].id, svg_id);
            assert!(catalog.find("ext:jpeg").await.unwrap().is_empty());

            // Atomic `create_tag_with_config`: conflicting alias rolls back tag creation completely.
            catalog
                .create_tag_with_config("Primary", Some("#112233"), None, &["SharedAlias".into()])
                .await
                .unwrap();
            let err = catalog
                .create_tag_with_config("Secondary", Some("#445566"), None, &["sharedalias".into()])
                .await;
            assert!(
                err.is_err(),
                "case-insensitive duplicate alias must fail atomically"
            );
            let tags_after = catalog.tags_info().await.unwrap();
            assert!(
                !tags_after.iter().any(|t| t.name == "Secondary"),
                "failed create_tag_with_config must roll back the new tag"
            );

            // Linked-only modified-file ExactSha256 regression: editing one of two identical files
            // must immediately stop reporting them as exact duplicates.
            if kind == LibraryKind::Linked {
                let copy_a = fixture.0.join("exact_a.svg");
                let copy_b = fixture.0.join("exact_b.svg");
                let same = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##;
                fs::write(&copy_a, same).unwrap();
                fs::write(&copy_b, same).unwrap();
                let added_exact = catalog
                    .add(&[copy_a.clone(), copy_b.clone()])
                    .await
                    .unwrap();
                let ea = match &added_exact[0] {
                    Added::Imported(a) => a.id,
                    other => panic!("{other:?}"),
                };
                let eb = match &added_exact[1] {
                    Added::Imported(a) => a.id,
                    other => panic!("{other:?}"),
                };
                assert!(catalog.find_duplicates(0).await.unwrap().iter().any(|g| {
                    matches!(g.kind, DuplicateKind::ExactSha256)
                        && g.assets.iter().any(|a| a.id == ea)
                        && g.assets.iter().any(|a| a.id == eb)
                }));
                fs::write(
                    &copy_b,
                    r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#0000ff"/></svg>"##,
                )
                .unwrap();
                assert!(
                    !catalog.find_duplicates(0).await.unwrap().iter().any(|g| {
                        matches!(g.kind, DuplicateKind::ExactSha256)
                            && g.assets.iter().any(|a| a.id == ea)
                            && g.assets.iter().any(|a| a.id == eb)
                    }),
                    "modified on-disk file must not be reported as an ExactSha256 duplicate"
                );
            }

            catalog.close().await.unwrap();
        });
    }
}
