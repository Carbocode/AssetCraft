use crate::common::{CATALOG, Fixture, JPEG, PNG};
use assetcraft::{
    Appearance, AssetView, Catalog, EagleImportOptions, LibraryKind, OrientationFilter,
};
use craft::zip::{Compression, Writer};
use futures_executor::block_on;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn create_catalog(dir: &Path, kind: LibraryKind) -> (PathBuf, Catalog) {
    let path = match kind {
        LibraryKind::Linked => dir.join(CATALOG),
        LibraryKind::Managed => {
            let pkg = dir.join("managed.assetcraft");
            fs::create_dir_all(&pkg).unwrap();
            pkg.join(CATALOG)
        }
    };
    let catalog = block_on(Catalog::create_with_kind(
        &path,
        "Eagle Test Library",
        &Appearance::default(),
        kind,
    ))
    .unwrap();
    (path, catalog)
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path.strip_prefix(base).unwrap().to_path_buf();
            let sym = fs::symlink_metadata(&path).unwrap();
            if sym.file_type().is_symlink() {
                continue;
            }
            if sym.is_dir() {
                walk(base, &path, out);
            } else if sym.is_file() {
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn build_eagle_v1_v2_minimal_library(root: &Path) -> PathBuf {
    let lib_dir = root.join("LegacyV2.library");
    let info_dir = lib_dir.join("images").join("ITEM001.info");
    fs::create_dir_all(&info_dir).unwrap();

    // UTF-8 BOM + minimal Eagle 1.x/2.x root metadata (no applicationVersion, no smartFolders, no tagsGroups).
    let root_json = "\u{FEFF}{\"folders\":[{\"id\":\"F1\",\"name\":\"Legacy\",\"children\":[]}]}";
    fs::write(lib_dir.join("metadata.json"), root_json.as_bytes()).unwrap();

    // Minimal Eagle 1.x/2.x item metadata (missing star, isDeleted, palettes, comments, tags, url, annotation).
    let item_json =
        "\u{FEFF}{\"id\":\"ITEM001\",\"name\":\"retro\",\"ext\":\"png\",\"folders\":[\"F1\"]}";
    fs::write(info_dir.join("metadata.json"), item_json.as_bytes()).unwrap();
    fs::write(info_dir.join("retro.png"), PNG).unwrap();
    fs::write(info_dir.join("retro_thumbnail.png"), PNG).unwrap();
    lib_dir
}

fn build_eagle_v4_rich_library(root: &Path) -> PathBuf {
    let lib_dir = root.join("StudioV4.library");
    let images_dir = lib_dir.join("images");
    fs::create_dir_all(&images_dir).unwrap();

    let root_json = r##"{
        "applicationVersion": "4.0.0",
        "folders": [
            {
                "id": "FOLD_ROOT",
                "name": "Design",
                "iconColor": "blue",
                "description": "Design references",
                "tags": ["design-default"],
                "children": [
                    {
                        "id": "FOLD_CHILD",
                        "name": "UI Kits",
                        "iconColor": "#22c55e",
                        "children": []
                    }
                ]
            }
        ],
        "tagsGroups": [
            {
                "id": "TG1",
                "name": "Brand",
                "color": "red",
                "tags": ["hero", "ui"]
            }
        ],
        "smartFolders": [
            {
                "id": "SF1",
                "name": "Top UI PNGs",
                "iconColor": "purple",
                "conditions": [
                    {
                        "match": "AND",
                        "rules": [
                            { "property": "tags", "method": "contain", "value": ["ui"] },
                            { "property": "ext", "method": "equal", "value": "png" },
                            { "property": "rating", "method": "greaterThanOrEqual", "value": 4 },
                            { "property": "url", "method": "contain", "value": "example.com" },
                            { "property": "color", "method": "similar", "value": "#3b82f6" },
                            { "property": "shape", "method": "equal", "value": "landscape" },
                            { "property": "btime", "method": "greaterThan", "value": 1700000000 }
                        ]
                    }
                ]
            },
            {
                "id": "SF2",
                "name": "Only Unsupported",
                "conditions": [
                    {
                        "match": "AND",
                        "rules": [
                            { "property": "bpm", "method": "greaterThan", "value": 120 }
                        ]
                    }
                ]
            }
        ]
    }"##;
    fs::write(lib_dir.join("metadata.json"), root_json).unwrap();

    // Item 1: full metadata, nested folder, tags, 5 stars, notes, URL, pixel & normalized comments.
    let item1 = images_dir.join("ITEM_HERO.info");
    fs::create_dir_all(&item1).unwrap();
    fs::write(
        item1.join("metadata.json"),
        r#"{
            "id": "ITEM_HERO",
            "name": "HeroBanner",
            "ext": "png",
            "width": 200,
            "height": 100,
            "tags": ["hero", "ui"],
            "folders": ["FOLD_CHILD"],
            "isDeleted": false,
            "url": "https://example.com/hero",
            "annotation": "Primary landing banner",
            "star": 5,
            "comments": [
                { "id": "C1", "x": 100, "y": 25, "annotation": "Pixel midpoint" },
                { "id": "C2", "x": 0.75, "y": 0.5, "annotation": "Normalized note" },
                { "id": "C3", "x": 500, "y": -10, "annotation": "Clamped point" }
            ]
        }"#,
    )
    .unwrap();
    // Case-insensitive fallback: file on disk has different case than metadata name.
    fs::write(item1.join("herobanner.PNG"), PNG).unwrap();
    fs::write(item1.join("herobanner_thumbnail.png"), PNG).unwrap();
    fs::write(item1.join(".DS_Store"), b"junk").unwrap();
    fs::write(item1.join("HeroBanner.png.bak"), b"backup").unwrap();

    // Item 2: trashed item with star=0 (should be ignored) and directory-scan fallback.
    let item2 = images_dir.join("ITEM_TRASH.info");
    fs::create_dir_all(&item2).unwrap();
    fs::write(
        item2.join("metadata.json"),
        r#"{
            "id": "ITEM_TRASH",
            "name": "RenamedOriginal",
            "ext": "jpg",
            "tags": ["archive"],
            "folders": ["FOLD_ROOT"],
            "isDeleted": true,
            "star": 0
        }"#,
    )
    .unwrap();
    fs::write(item2.join("actual_photo.jpg"), JPEG).unwrap();
    fs::write(item2.join("actual_photo_thumbnail.jpg"), JPEG).unwrap();

    // Item 3: malformed JSON (should be rejected gracefully without aborting import).
    let item3 = images_dir.join("ITEM_BAD_JSON.info");
    fs::create_dir_all(&item3).unwrap();
    fs::write(item3.join("metadata.json"), b"{ not valid json").unwrap();
    fs::write(item3.join("broken.png"), PNG).unwrap();

    // Item 4: missing original file (only metadata + thumbnail -> rejected gracefully).
    let item4 = images_dir.join("ITEM_MISSING_FILE.info");
    fs::create_dir_all(&item4).unwrap();
    fs::write(
        item4.join("metadata.json"),
        r#"{"id":"ITEM_MISSING_FILE","name":"ghost","ext":"png"}"#,
    )
    .unwrap();
    fs::write(item4.join("ghost_thumbnail.png"), PNG).unwrap();

    lib_dir
}

fn build_valid_eaglepack(pack_path: &Path) {
    let mut writer = Writer::new();
    let pack_json = r##"{
        "applicationVersion": "3.0.0",
        "folders": [
            { "id": "PF1", "name": "Pack Assets", "iconColor": "orange", "children": [] }
        ],
        "images": [
            {
                "id": "PACK_IMG_1",
                "name": "sprite",
                "ext": "png",
                "width": 100,
                "height": 100,
                "tags": ["pack-tag"],
                "folders": ["PF1"],
                "star": 4,
                "annotation": "From pack.json",
                "url": "https://pack.example/sprite",
                "comments": [{ "x": 50, "y": 50, "annotation": "Center" }]
            }
        ]
    }"##;
    writer
        .add("pack.json", pack_json.as_bytes(), Compression::Deflated)
        .unwrap();
    writer
        .add(
            "images/PACK_IMG_1.info/sprite.png",
            PNG,
            Compression::Stored,
        )
        .unwrap();
    writer
        .add(
            "images/PACK_IMG_1.info/sprite_thumbnail.png",
            PNG,
            Compression::Stored,
        )
        .unwrap();
    // Second item at root `<id>.info/` with its own `metadata.json`
    writer
        .add(
            "PACK_IMG_2.info/metadata.json",
            br#"{"id":"PACK_IMG_2","name":"photo","ext":"jpg","tags":["root-pack"],"star":3}"#,
            Compression::Deflated,
        )
        .unwrap();
    writer
        .add("PACK_IMG_2.info/photo.jpg", JPEG, Compression::Stored)
        .unwrap();

    let bytes = writer.finish().unwrap();
    fs::write(pack_path, bytes).unwrap();
}

fn build_zip_slip_eaglepack(pack_path: &Path) {
    // craft::zip::Writer now rejects `..` components itself, so write an equal-length
    // placeholder path and patch the filename bytes in-place to craft a malicious archive.
    let mut writer = Writer::new();
    writer.add("xx/evil.png", PNG, Compression::Stored).unwrap();
    let mut bytes = writer.finish().unwrap();
    let needle = b"xx/evil.png";
    let replacement = b"../evil.png";
    let mut patched = 0usize;
    for i in 0..=bytes.len().saturating_sub(needle.len()) {
        if &bytes[i..i + needle.len()] == needle {
            bytes[i..i + needle.len()].copy_from_slice(replacement);
            patched += 1;
        }
    }
    assert_eq!(patched, 2, "expected local and central directory filenames");
    fs::write(pack_path, bytes).unwrap();
}

#[test]
fn eagle_v1_v2_minimal_library_imports_into_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let eagle_dir = build_eagle_v1_v2_minimal_library(&fixture.0);
        let before = snapshot_tree(&eagle_dir);

        let (_path, mut catalog) = create_catalog(&fixture.0, kind);
        let report =
            block_on(catalog.import_eagle(&eagle_dir, &EagleImportOptions::default())).unwrap();

        assert_eq!(report.source_version, None);
        assert_eq!(report.imported, 1, "kind={kind:?}");
        assert_eq!(report.skipped_existing, 0);
        assert_eq!(report.categories_created, 1);
        assert!(report.rejected.is_empty(), "{:?}", report.rejected);

        // Source .library must remain completely untouched.
        assert_eq!(before, snapshot_tree(&eagle_dir));

        let assets = block_on(catalog.find("")).unwrap();
        assert_eq!(assets.len(), 1);
        let asset = &assets[0];
        if kind == LibraryKind::Linked {
            assert_eq!(asset.path, eagle_dir.join("images/ITEM001.info/retro.png"));
        } else {
            assert_ne!(asset.path, eagle_dir.join("images/ITEM001.info/retro.png"));
            assert!(asset.path.is_file());
        }

        // Immediate index_asset verification
        let meta = block_on(catalog.asset_meta(asset.id)).unwrap();
        assert!(meta.is_some());

        block_on(catalog.close()).unwrap();
    }
}

#[test]
fn eagle_v4_rich_library_imports_all_metadata_for_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let eagle_dir = build_eagle_v4_rich_library(&fixture.0);
        let before = snapshot_tree(&eagle_dir);

        let (_path, mut catalog) = create_catalog(&fixture.0, kind);
        let report =
            block_on(catalog.import_eagle(&eagle_dir, &EagleImportOptions::default())).unwrap();

        assert_eq!(report.source_version.as_deref(), Some("4.0.0"));
        assert_eq!(report.imported, 2, "kind={kind:?}");
        assert_eq!(report.trashed, 1);
        assert_eq!(report.categories_created, 2);
        assert_eq!(report.smart_folders_created, 1);
        assert_eq!(report.comments_imported, 3);
        assert_eq!(report.rejected.len(), 2);
        assert!(
            report.warnings.iter().any(|w| w.contains("btime")),
            "expected warning for unsupported btime rule: {:?}",
            report.warnings
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("Only Unsupported")),
            "expected warning for skipped smart folder: {:?}",
            report.warnings
        );

        // Source .library strictly read-only.
        assert_eq!(before, snapshot_tree(&eagle_dir));

        // Categories hierarchy
        let cats = block_on(catalog.categories()).unwrap();
        let design = cats.iter().find(|c| c.name == "Design").unwrap();
        let ui_kits = cats.iter().find(|c| c.name == "UI Kits").unwrap();
        assert_eq!(design.parent, None);
        assert_eq!(design.appearance.color.as_deref(), Some("#3b82f6"));
        assert_eq!(ui_kits.parent, Some(design.id));
        assert_eq!(ui_kits.appearance.color.as_deref(), Some("#22c55e"));

        // Smart folder rules
        let sfs = block_on(catalog.smart_folders()).unwrap();
        assert_eq!(sfs.len(), 1);
        let sf = &sfs[0];
        assert_eq!(sf.name, "Top UI PNGs");
        assert_eq!(sf.rules.include_tags, vec!["ui"]);
        assert_eq!(sf.rules.formats, vec!["png"]);
        assert_eq!(sf.rules.min_rating, Some(4));
        assert_eq!(sf.rules.source_url_contains, "example.com");
        assert_eq!(sf.rules.colors.len(), 1);
        assert_eq!(sf.rules.orientation, Some(OrientationFilter::Landscape));

        // Tag group color applied
        let tags_info = block_on(catalog.tags_info()).unwrap();
        let hero_tag = tags_info.iter().find(|t| t.name == "hero").unwrap();
        assert_eq!(hero_tag.color.as_deref(), Some("#ef4444"));

        // Active item (HeroBanner) metadata + comments + FTS
        let active = block_on(catalog.find("Primary landing")).unwrap();
        assert_eq!(active.len(), 1);
        let hero = &active[0];
        let org = block_on(catalog.organization()).unwrap();
        let hero_details = org.assets.get(&hero.id).unwrap();
        assert_eq!(hero_details.rating, 5);
        assert_eq!(hero_details.notes, "Primary landing banner");
        assert_eq!(hero_details.source_url, "https://example.com/hero");
        assert!(hero_details.tags.contains(&"hero".to_owned()));
        assert!(hero_details.tags.contains(&"ui".to_owned()));
        assert!(hero_details.categories.contains(&ui_kits.id));

        let comments = block_on(catalog.point_comments(hero.id)).unwrap();
        assert_eq!(comments.len(), 3);
        let px = comments
            .iter()
            .find(|c| c.body == "Pixel midpoint")
            .unwrap();
        assert!((px.point[0] - 0.5).abs() < 1e-6);
        assert!((px.point[1] - 0.25).abs() < 1e-6);
        let norm = comments
            .iter()
            .find(|c| c.body == "Normalized note")
            .unwrap();
        assert!((norm.point[0] - 0.75).abs() < 1e-6);
        assert!((norm.point[1] - 0.5).abs() < 1e-6);
        let clamped = comments.iter().find(|c| c.body == "Clamped point").unwrap();
        assert!((clamped.point[0] - 1.0).abs() < 1e-6);
        assert!((clamped.point[1] - 0.0).abs() < 1e-6);

        // Trashed item is in Trash with star=0 ignored
        let trashed = block_on(catalog.find_in(AssetView::Trash, "")).unwrap();
        assert_eq!(trashed.len(), 1);
        let trash_details = org.assets.get(&trashed[0].0.id).unwrap();
        assert_eq!(trash_details.rating, 0);

        // Re-importing the same library skips existing assets idempotently (Linked)
        if kind == LibraryKind::Linked {
            let reimport =
                block_on(catalog.import_eagle(&eagle_dir, &EagleImportOptions::default())).unwrap();
            assert_eq!(reimport.imported, 0);
            assert_eq!(reimport.skipped_existing, 2);
            assert_eq!(reimport.categories_created, 0);
        }

        block_on(catalog.close()).unwrap();
    }
}

#[test]
fn eagle_import_respects_skip_trashed_and_skip_smart_folders() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let eagle_dir = build_eagle_v4_rich_library(&fixture.0);
        let (_path, mut catalog) = create_catalog(&fixture.0, kind);

        let options = EagleImportOptions {
            extract_dir: None,
            skip_trashed: true,
            skip_smart_folders: true,
        };
        let report = block_on(catalog.import_eagle(&eagle_dir, &options)).unwrap();
        assert_eq!(report.imported, 1);
        assert_eq!(report.trashed, 0);
        assert_eq!(report.smart_folders_created, 0);

        let trashed = block_on(catalog.find_in(AssetView::Trash, "")).unwrap();
        assert!(trashed.is_empty());
        assert!(block_on(catalog.smart_folders()).unwrap().is_empty());

        block_on(catalog.close()).unwrap();
    }
}

#[test]
fn eaglepack_imports_into_managed_and_linked_and_enforces_extract_dir() {
    let fixture = Fixture::new();
    let pack_path = fixture.0.join("bundle.eaglepack");
    build_valid_eaglepack(&pack_path);
    let pack_bytes_before = fs::read(&pack_path).unwrap();

    // 1. Linked without extract_dir must fail with a clear validation error.
    let (_linked_path, mut linked_catalog) = create_catalog(&fixture.0, LibraryKind::Linked);
    let err = block_on(linked_catalog.import_eagle(&pack_path, &EagleImportOptions::default()))
        .unwrap_err();
    assert!(
        err.to_string().contains("extract_dir"),
        "expected extract_dir error, got: {err}"
    );

    // 2. Linked with extract_dir unpacks cleanly and links originals.
    let extract_dir = fixture.0.join("unpacked");
    let linked_opts = EagleImportOptions {
        extract_dir: Some(extract_dir.clone()),
        ..EagleImportOptions::default()
    };
    let linked_report = block_on(linked_catalog.import_eagle(&pack_path, &linked_opts)).unwrap();
    assert_eq!(linked_report.source_version.as_deref(), Some("3.0.0"));
    assert_eq!(linked_report.imported, 2);
    assert_eq!(linked_report.categories_created, 1);
    assert_eq!(linked_report.comments_imported, 1);
    assert!(extract_dir.join("PACK_IMG_1/sprite.png").is_file());
    assert!(extract_dir.join("PACK_IMG_2/photo.jpg").is_file());
    block_on(linked_catalog.close()).unwrap();

    // 3. Managed without extract_dir unpacks to a TempDir and ingests into content/sha256.
    let (_managed_path, mut managed_catalog) = create_catalog(&fixture.0, LibraryKind::Managed);
    let managed_report =
        block_on(managed_catalog.import_eagle(&pack_path, &EagleImportOptions::default())).unwrap();
    assert_eq!(managed_report.imported, 2);
    assert_eq!(managed_report.categories_created, 1);
    assert_eq!(managed_report.comments_imported, 1);
    let managed_assets = block_on(managed_catalog.find("")).unwrap();
    assert_eq!(managed_assets.len(), 2);
    for asset in &managed_assets {
        assert!(asset.path.is_file());
    }
    block_on(managed_catalog.close()).unwrap();

    // Source .eaglepack untouched.
    assert_eq!(pack_bytes_before, fs::read(&pack_path).unwrap());
}

#[test]
fn eaglepack_rejects_zip_slip_on_both_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let evil_pack = fixture.0.join("evil.eaglepack");
        build_zip_slip_eaglepack(&evil_pack);

        let (_path, mut catalog) = create_catalog(&fixture.0, kind);
        let opts = EagleImportOptions {
            extract_dir: (kind == LibraryKind::Linked).then(|| fixture.0.join("out")),
            ..EagleImportOptions::default()
        };
        let err = block_on(catalog.import_eagle(&evil_pack, &opts)).unwrap_err();
        assert!(
            err.to_string().contains("traversal") || err.to_string().contains("unsafe path"),
            "expected zip-slip error, got: {err}"
        );
        assert!(!fixture.0.join("evil.png").exists());
        block_on(catalog.close()).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn eagle_library_rejects_escaping_symlink_in_info_dir() {
    use std::os::unix::fs::symlink;

    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let outside = fixture.0.join("outside_secret.png");
        fs::write(&outside, PNG).unwrap();

        let lib_dir = fixture.0.join("Symlink.library");
        let info_dir = lib_dir.join("images").join("ITEM_SYM.info");
        fs::create_dir_all(&info_dir).unwrap();
        fs::write(lib_dir.join("metadata.json"), r#"{"folders":[]}"#).unwrap();
        fs::write(
            info_dir.join("metadata.json"),
            r#"{"id":"ITEM_SYM","name":"leak","ext":"png"}"#,
        )
        .unwrap();
        symlink(&outside, info_dir.join("leak.png")).unwrap();

        let (_path, mut catalog) = create_catalog(&fixture.0, kind);
        let report =
            block_on(catalog.import_eagle(&lib_dir, &EagleImportOptions::default())).unwrap();
        assert_eq!(report.imported, 0);
        assert_eq!(report.rejected.len(), 1);
        block_on(catalog.close()).unwrap();
    }
}
