use crate::common::{CATALOG, Fixture};
use assetcraft::model_folders::parse_shared_model_folders;
use assetcraft::{Added, Appearance, AssetCraftIpcServer, Catalog, LibraryKind, asset_moniker};
use craft::ipc::client::{Client, HelloClient};
use craft::ipc::discovery::{Discovery, RuntimeDir};
use futures_executor::block_on;
use serde_json::json;
use std::fs;
use uuid::Uuid;

#[test]
fn shared_model_folders_parser_accepts_valid_entries_and_rejects_traversal() {
    let abs_root = std::env::temp_dir()
        .join("craft-shared-models")
        .canonicalize()
        .unwrap_or_else(|_| std::env::temp_dir().join("craft-shared-models"));
    let payload = json!({
        "schema_version": 1,
        "model_folders": [
            {
                "id": "main-models",
                "label": "Main",
                "path": abs_root.to_string_lossy(),
                "default": true,
                "origin": "chosen",
                "kinds": {
                    "embeddings": ["", "siglip", "../escape", "/abs/bad", "a\\b"],
                    "clip_vision": ["vision/sub"]
                }
            },
            {
                "id": "relative-ignored",
                "label": "Bad",
                "path": "relative/path",
                "kinds": {}
            }
        ]
    });
    let bytes = serde_json::to_vec(&payload).unwrap();
    let parsed = parse_shared_model_folders(&bytes);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].id, "main-models");
    assert_eq!(parsed[0].path, abs_root);
    assert_eq!(
        parsed[0].kinds.get("embeddings").unwrap(),
        &vec!["".to_owned(), "siglip".to_owned()]
    );
    assert_eq!(
        parsed[0].kinds.get("clip_vision").unwrap(),
        &vec!["vision/sub".to_owned()]
    );
}

fn ipc_asset_provider_roundtrip(kind: LibraryKind) {
    let fixture = Fixture::new();
    let catalog_path = if kind == LibraryKind::Managed {
        let pkg = fixture.0.join("IpcPhase4.assetcraft");
        fs::create_dir(&pkg).unwrap();
        pkg.join(CATALOG)
    } else {
        fixture.0.join(CATALOG)
    };

    let svg_path = fixture.0.join("suite_badge.svg");
    fs::write(
        &svg_path,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="48">
            <rect width="96" height="48" fill="#3366cc"/>
        </svg>"##,
    )
    .unwrap();

    let (library_id, asset) = block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &catalog_path,
            "IPC Suite Test",
            &Appearance::default(),
            kind,
        )
        .await
        .unwrap();
        let lib_id = catalog.library().id;
        let added = catalog.add(std::slice::from_ref(&svg_path)).await.unwrap();
        let asset = match &added[0] {
            Added::Imported(a) => a.clone(),
            other => panic!("expected imported svg, got {other:?}"),
        };
        catalog.index_asset(asset.id).await.unwrap();
        catalog.close().await.unwrap();
        (lib_id, asset)
    });

    let moniker = asset_moniker(library_id, &asset).unwrap();
    assert_eq!(moniker.app(), "assetcraft");
    assert_eq!(moniker.doc(), library_id.to_string());
    assert_eq!(moniker.id(), asset.id.to_string());

    let short_id = &Uuid::new_v4().simple().to_string()[..8];
    #[cfg(unix)]
    let rt_dir = std::path::PathBuf::from(format!("/tmp/ac-ipc-{short_id}"));
    #[cfg(not(unix))]
    let rt_dir = fixture.0.join(format!("ipc-{short_id}"));
    struct DirCleanup(std::path::PathBuf);
    impl Drop for DirCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _rt_cleanup = DirCleanup(rt_dir.clone());
    let runtime = RuntimeDir::at(rt_dir).unwrap();

    let server = AssetCraftIpcServer::start(Some(runtime.clone())).unwrap();
    server.set_active_library(library_id, "IPC Suite Test".to_owned(), kind, catalog_path);

    let discovered = Discovery::scan(&runtime).unwrap();
    assert_eq!(discovered.len(), 1);
    let record = &discovered[0];
    assert_eq!(record.app, "assetcraft");
    assert!(record.caps().iter().any(|c| c == "assets"));
    assert!(record.caps().iter().any(|c| c == "hub"));

    let mut client = Client::connect(record).unwrap();
    let hello = client
        .hello(&HelloClient {
            app: "photocraft".to_owned(),
            app_version: "0.2.0".to_owned(),
            pid: std::process::id(),
            instance: Uuid::new_v4().to_string(),
            protocol_min: 1,
            protocol_max: 1,
        })
        .unwrap();
    assert_eq!(hello["app"], "assetcraft");

    let lib_reply = client.call("assetcraft.library", json!({})).unwrap();
    assert_eq!(lib_reply["open"], true);
    assert_eq!(lib_reply["library_id"], library_id.to_string());

    let described = client
        .call("asset.describe", json!({ "asset": moniker.to_string() }))
        .unwrap();
    assert_eq!(described["name"], "suite_badge.svg");
    assert_eq!(described["kind"], "vector");
    assert_eq!(described["w"], 96);
    assert_eq!(described["h"], 48);
    assert!(described["hash"].as_str().is_some());

    let resolved = client
        .call("link.resolve", json!({ "asset": moniker.to_string() }))
        .unwrap();
    assert_eq!(resolved["asset"], moniker.to_string());
    assert!(resolved["path"].as_str().unwrap().ends_with(".svg") || kind == LibraryKind::Managed);
    assert!(resolved["size"].as_u64().unwrap() > 0);
    assert_eq!(resolved["hash"], described["hash"]);

    let refreshed = client
        .call("link.refresh", json!({ "link_id": asset.id.to_string() }))
        .unwrap();
    assert_eq!(refreshed["state"], "current");
    assert_eq!(refreshed["hash"], resolved["hash"]);

    // Unknown asset ID fails cleanly.
    let bad_moniker = format!("craft://assetcraft/{library_id}/vector/{}", Uuid::new_v4());
    assert!(
        client
            .call("asset.describe", json!({ "asset": bad_moniker }))
            .is_err()
    );

    // For Linked libraries, removing the original file makes `link.refresh` report `missing`.
    if kind == LibraryKind::Linked {
        fs::remove_file(&svg_path).unwrap();
        let missing = client
            .call("link.refresh", json!({ "link_id": asset.id.to_string() }))
            .unwrap();
        assert_eq!(missing["state"], "missing");
    }

    drop(client);
    server.shutdown().unwrap();
    assert!(Discovery::scan(&runtime).unwrap().is_empty());
}

#[test]
fn craft_ipc_asset_provider_works_on_linked_libraries() {
    ipc_asset_provider_roundtrip(LibraryKind::Linked);
}

#[test]
fn craft_ipc_asset_provider_works_on_managed_libraries() {
    ipc_asset_provider_roundtrip(LibraryKind::Managed);
}
