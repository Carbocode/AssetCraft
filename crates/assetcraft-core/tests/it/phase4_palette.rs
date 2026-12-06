use crate::common::{CATALOG, Fixture};
use assetcraft::{
    Added, Appearance, Catalog, LibraryKind, PaletteColor, PaletteExportFormat, format_palette,
    palette_slug, palette_to_css, palette_to_gpl, palette_to_json, palette_to_tailwind,
};
use futures_executor::block_on;
use std::fs;

fn sample_colors() -> Vec<PaletteColor> {
    vec![
        PaletteColor {
            rgb: [255, 170, 0],
            hex: "#ffaa00".to_owned(),
            oklab: [0.79, 0.06, 0.16],
            weight: 0.65,
        },
        PaletteColor {
            rgb: [17, 34, 51],
            hex: "#112233".to_owned(),
            oklab: [0.25, -0.01, -0.04],
            weight: 0.35,
        },
    ]
}

#[test]
fn palette_export_formats_cover_gpl_css_tailwind_and_json() {
    let colors = sample_colors();

    assert_eq!(
        palette_slug("Hero Banner 2026!.png"),
        "hero-banner-2026-png"
    );
    assert_eq!(palette_slug("123_icon"), "c-123-icon");
    assert_eq!(palette_slug("   !!!  "), "palette");

    // GPL sanitizes embedded newlines so asset names cannot forge header lines.
    let gpl = palette_to_gpl("Poster\nName: Fake\rHeader", &colors);
    assert!(gpl.starts_with("GIMP Palette\nName: Poster Name: Fake Header\n#\n"));
    assert!(gpl.contains("255 170   0\t#ffaa00\n"));
    assert!(gpl.contains(" 17  34  51\t#112233\n"));

    let css = palette_to_css(&colors);
    assert!(css.contains(":root {"));
    assert!(css.contains("--palette-1: #ffaa00;"));
    assert!(css.contains("--palette-2: #112233;"));

    let tailwind = palette_to_tailwind("Brand Kit", &colors);
    assert!(tailwind.starts_with("@theme {\n"));
    assert!(tailwind.contains("--color-brand-kit-1: #ffaa00;"));
    assert!(tailwind.contains("--color-brand-kit-2: #112233;"));

    let json_text = palette_to_json("Brand Kit", &colors);
    let parsed: serde_json::Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(parsed["version"], 1);
    assert_eq!(parsed["name"], "Brand Kit");
    assert_eq!(parsed["colors"].as_array().unwrap().len(), 2);
    assert_eq!(parsed["colors"][0]["hex"], "#ffaa00");
    assert_eq!(parsed["colors"][0]["rgb"], serde_json::json!([255, 170, 0]));
    let oklab0 = parsed["colors"][0]["oklab"].as_array().unwrap();
    assert_eq!(oklab0.len(), 3);
    assert!((oklab0[0].as_f64().unwrap() - 0.79).abs() < 1e-4);
    assert!((oklab0[1].as_f64().unwrap() - 0.06).abs() < 1e-4);
    assert!((oklab0[2].as_f64().unwrap() - 0.16).abs() < 1e-4);
    assert!((parsed["colors"][0]["weight"].as_f64().unwrap() - 0.65).abs() < 1e-4);
    assert!((parsed["colors"][1]["weight"].as_f64().unwrap() - 0.35).abs() < 1e-4);

    for fmt in PaletteExportFormat::ALL {
        let out = format_palette(fmt, "Brand Kit", &colors);
        let expected = match fmt {
            PaletteExportFormat::Gpl => palette_to_gpl("Brand Kit", &colors),
            PaletteExportFormat::Css => palette_to_css(&colors),
            PaletteExportFormat::Tailwind => palette_to_tailwind("Brand Kit", &colors),
            PaletteExportFormat::Json => palette_to_json("Brand Kit", &colors),
        };
        assert_eq!(out, expected);
        assert_eq!(
            PaletteExportFormat::from_cli_name(fmt.cli_name()),
            Some(fmt)
        );
    }
}

fn palette_export_catalog_roundtrip(kind: LibraryKind) {
    let fixture = Fixture::new();
    let catalog_path = if kind == LibraryKind::Managed {
        let pkg = fixture.0.join("Phase4.assetcraft");
        fs::create_dir(&pkg).unwrap();
        pkg.join(CATALOG)
    } else {
        fixture.0.join(CATALOG)
    };

    let svg_path = fixture.0.join("brand_card.svg");
    fs::write(
        &svg_path,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="80">
            <rect width="80" height="40" fill="#ffaa00"/>
            <rect y="40" width="80" height="40" fill="#112233"/>
        </svg>"##,
    )
    .unwrap();

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &catalog_path,
            "Phase 4 Palette",
            &Appearance::default(),
            kind,
        )
        .await
        .unwrap();
        let added = catalog.add(std::slice::from_ref(&svg_path)).await.unwrap();
        let asset_id = match &added[0] {
            Added::Imported(asset) => asset.id,
            other => panic!("expected imported svg, got {other:?}"),
        };
        catalog.index_asset(asset_id).await.unwrap();

        let (asset, state) = catalog.asset(asset_id).await.unwrap().unwrap();
        assert_eq!(asset.id, asset_id);
        assert_eq!(asset.display_name, "brand_card.svg");
        assert!(!state.favorite);
        assert!(!state.trashed);

        let colors = catalog.asset_colors(asset_id).await.unwrap();
        assert_eq!(colors.len(), 2);

        let tw = format_palette(PaletteExportFormat::Tailwind, &asset.display_name, &colors);
        assert!(tw.contains("--color-brand-card-svg-1:"));
        let json_str = format_palette(PaletteExportFormat::Json, &asset.display_name, &colors);
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["colors"].as_array().unwrap().len(), 2);

        catalog.close().await.unwrap();
    });
}

#[test]
fn palette_export_and_asset_lookup_work_on_linked_libraries() {
    palette_export_catalog_roundtrip(LibraryKind::Linked);
}

#[test]
fn palette_export_and_asset_lookup_work_on_managed_libraries() {
    palette_export_catalog_roundtrip(LibraryKind::Managed);
}
