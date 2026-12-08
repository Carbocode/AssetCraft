use assetcraft::{
    Added, Catalog, ExtensionError, LibraryKind, discover_extensions_with_state_path,
    extension_source_search, import_from_extension_source, load_manifest_from_dir,
    run_extension_action_on_catalog, validate_api_version,
};
use futures_executor::block_on;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tempfile::TempDir;

const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3a, 0x7e, 0x9b,
    0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x70, 0x03, 0x00, 0x00,
    0x48, 0x00, 0x47, 0xe6, 0xdf, 0xdc, 0x2f, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

fn starter_kit_source_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("examples/extensions/starter-kit")
}

fn install_starter_kit(extensions_root: &Path) -> PathBuf {
    let dest = extensions_root.join("starter-kit");
    fs::create_dir_all(&dest).expect("create starter-kit dir");
    let src = starter_kit_source_dir();
    fs::copy(src.join("manifest.json"), dest.join("manifest.json")).expect("copy manifest");
    fs::copy(src.join("extension.py"), dest.join("extension.py")).expect("copy extension.py");
    dest
}

#[test]
fn api_version_validation_checks_major_and_minor() {
    assert_eq!(validate_api_version("1.0"), Ok((1, 0)));
    assert_eq!(validate_api_version("1.0.0"), Ok((1, 0)));
    assert_eq!(validate_api_version("v1.0"), Ok((1, 0)));
    assert!(validate_api_version("1.2").is_err());
    assert!(validate_api_version("2.0").is_err());
    assert!(validate_api_version("invalid").is_err());
}

#[test]
fn manifest_rejects_traversal_and_incompatible_api_version() {
    let dir = TempDir::new().expect("tempdir");
    let bad_api = dir.path().join("bad-api");
    fs::create_dir_all(&bad_api).expect("mkdir");
    fs::write(
        bad_api.join("manifest.json"),
        serde_json::to_vec(&json!({
            "api_version": "2.0",
            "id": "com.test.bad-api",
            "name": "Bad API",
            "version": "1.0.0",
            "entrypoint": { "command": "python3", "args": [] },
            "actions": [{ "id": "noop", "label": "Noop" }]
        }))
        .expect("json"),
    )
    .expect("write");
    assert!(load_manifest_from_dir(&bad_api).is_err());

    let bad_cmd = dir.path().join("bad-cmd");
    fs::create_dir_all(&bad_cmd).expect("mkdir");
    fs::write(
        bad_cmd.join("manifest.json"),
        serde_json::to_vec(&json!({
            "api_version": "1.0",
            "id": "com.test.bad-cmd",
            "name": "Bad Cmd",
            "version": "1.0.0",
            "entrypoint": { "command": "../escape.sh", "args": [] },
            "actions": [{ "id": "noop", "label": "Noop" }]
        }))
        .expect("json"),
    )
    .expect("write");
    assert!(load_manifest_from_dir(&bad_cmd).is_err());
}

#[test]
fn starter_kit_actions_and_sources_work_on_linked_and_managed_libraries() {
    block_on(async {
        for kind in [LibraryKind::Linked, LibraryKind::Managed] {
            let root = TempDir::new().expect("tempdir");
            let ext_root = root.path().join("extensions");
            install_starter_kit(&ext_root);

            let state_path = root.path().join("extensions-state.json");
            let registry = discover_extensions_with_state_path(&ext_root, &state_path);
            assert!(
                registry.errors.is_empty(),
                "unexpected load errors: {:?}",
                registry.errors
            );
            let mut ext = registry
                .find("com.assetcraft.starter-kit")
                .expect("starter kit discovered")
                .clone();
            // Opt-in: discovered extensions start disabled until explicitly enabled.
            assert!(!ext.enabled);
            ext.enabled = true;

            let catalog_path = match kind {
                LibraryKind::Linked => root.path().join("linked.assetcraft.sqlite"),
                LibraryKind::Managed => {
                    let pkg = root.path().join("managed.assetcraft");
                    fs::create_dir_all(&pkg).expect("mkdir managed pkg");
                    pkg.join("catalog.sqlite")
                }
            };
            let mut catalog = Catalog::create_with_kind(
                &catalog_path,
                "Ext Test",
                &assetcraft::Appearance::default(),
                kind,
            )
            .await
            .expect("create catalog");

            let assets_dir = root.path().join("originals");
            fs::create_dir_all(&assets_dir).expect("mkdir originals");
            let img_path = assets_dir.join("sample.png");
            fs::write(&img_path, PNG_1X1).expect("write png");

            let added = catalog
                .add(std::slice::from_ref(&img_path))
                .await
                .expect("add png");
            let asset_id = match &added[0] {
                Added::Imported(asset) => asset.id,
                other => panic!("expected Imported, got {other:?}"),
            };

            // 1. Enrich action (`auto_tag_format`): updates metadata in place.
            let mut opts = BTreeMap::new();
            opts.insert("extra_tag".to_owned(), Value::String("reviewed".to_owned()));
            let cancel = Arc::new(AtomicBool::new(false));
            let mut progress_seen = 0usize;
            let enrich_report = run_extension_action_on_catalog(
                &mut catalog,
                &ext,
                "auto_tag_format",
                &[asset_id],
                opts,
                None,
                None,
                None,
                cancel.clone(),
                &mut |_| progress_seen += 1,
            )
            .await
            .expect("run auto_tag_format");
            assert_eq!(enrich_report.updated_asset_ids, vec![asset_id]);
            assert!(progress_seen >= 1);

            let org = catalog.organization().await.expect("org");
            let details = org.assets.get(&asset_id).expect("details");
            assert!(details.tags.iter().any(|t| t == "starter-png"));
            assert!(details.tags.iter().any(|t| t == "reviewed"));
            assert!(details.notes.contains("Starter Kit"));

            // 2. Export/Transform action (`create_svg_card`): saves alongside original on Linked,
            //    or imports straight into package on Managed.
            let card_report = run_extension_action_on_catalog(
                &mut catalog,
                &ext,
                "create_svg_card",
                &[asset_id],
                BTreeMap::new(),
                None,
                None,
                None,
                cancel.clone(),
                &mut |_| {},
            )
            .await
            .expect("run create_svg_card");
            assert_eq!(card_report.imported_asset_ids.len(), 1);
            if kind == LibraryKind::Linked {
                assert_eq!(card_report.saved_paths.len(), 1);
                let saved_canon = fs::canonicalize(&card_report.saved_paths[0]).expect("canon");
                let expected_dir = fs::canonicalize(&assets_dir).expect("canon assets_dir");
                assert_eq!(saved_canon.parent(), Some(expected_dir.as_path()));
                assert!(card_report.saved_paths[0].is_file());
            } else {
                assert!(card_report.saved_paths.is_empty());
            }
            let card_id = card_report.imported_asset_ids[0];
            let org_after = catalog.organization().await.expect("org after");
            let card_details = org_after.assets.get(&card_id).expect("card details");
            assert!(card_details.tags.iter().any(|t| t == "reference-card"));
            assert_eq!(card_details.license.license_id, "CC0-1.0");

            // 3. Source search & download (`starter_svgs`).
            let search =
                extension_source_search(&ext, "starter_svgs", "grid", BTreeMap::new(), None, 10)
                    .expect("source search");
            assert_eq!(search.items.len(), 1);
            assert_eq!(search.items[0].id, "grid-4x4");

            // Linked requires a destination folder; Managed does not.
            if kind == LibraryKind::Linked {
                let err = import_from_extension_source(
                    &mut catalog,
                    &ext,
                    "starter_svgs",
                    "grid-4x4",
                    Some("dark"),
                    None,
                    cancel.clone(),
                    &mut |_| {},
                )
                .await
                .expect_err("Linked source import must require destination folder");
                assert!(matches!(err, ExtensionError::Io(_)));
            }

            let linked_dest = root.path().join("source-downloads");
            let dest_arg = if kind == LibraryKind::Linked {
                Some(linked_dest.as_path())
            } else {
                None
            };
            let import_report = import_from_extension_source(
                &mut catalog,
                &ext,
                "starter_svgs",
                "grid-4x4",
                Some("dark"),
                dest_arg,
                cancel,
                &mut |_| {},
            )
            .await
            .expect("source import");
            assert_eq!(import_report.imported_asset_ids.len(), 1);
            if kind == LibraryKind::Linked {
                assert_eq!(import_report.saved_paths.len(), 1);
                let saved_canon = fs::canonicalize(&import_report.saved_paths[0]).expect("canon");
                let expected_dest = fs::canonicalize(&linked_dest).expect("canon dest");
                assert!(saved_canon.starts_with(&expected_dest));
                assert!(import_report.saved_paths[0].is_file());
            }

            catalog.close().await.expect("close catalog");
        }
    });
}
