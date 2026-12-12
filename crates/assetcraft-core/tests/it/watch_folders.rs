use crate::common::{JPEG, PNG};
use assetcraft::{Appearance, AssetView, Catalog, Error, LibraryKind};
use futures_executor::block_on;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

async fn create_catalog(dir: &TempDir, kind: LibraryKind) -> (PathBuf, Catalog) {
    let path = match kind {
        LibraryKind::Linked => dir.path().join("linked.sqlite"),
        LibraryKind::Managed => {
            let pkg = dir.path().join("Managed.assetcraft");
            fs::create_dir_all(&pkg).unwrap();
            pkg.join("catalog.sqlite")
        }
    };
    let catalog = Catalog::create_with_kind(&path, "Watch Test", &Appearance::default(), kind)
        .await
        .unwrap();
    (path, catalog)
}

#[test]
fn watched_folders_recursive_category_and_idempotency_work_for_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let dir = tempfile::tempdir().unwrap();
        let watch_root = dir.path().join("incoming");
        let nested = watch_root.join("sub");
        fs::create_dir_all(&nested).unwrap();
        fs::write(watch_root.join("top.png"), PNG).unwrap();
        fs::write(watch_root.join("notes.txt"), b"plain text").unwrap();
        fs::write(watch_root.join("ignore.txt"), b"binary\0data").unwrap();
        fs::write(watch_root.join(".hidden.png"), PNG).unwrap();
        fs::write(watch_root.join("partial.png.tmp"), PNG).unwrap();
        fs::write(nested.join("deep.jpg"), JPEG).unwrap();

        block_on(async {
            let (_path, mut catalog) = create_catalog(&dir, kind).await;
            let category = catalog.create_category(None, "Inbox").await.unwrap();

            // Non-recursive first: discover the top-level image and text only.
            let watch = catalog
                .add_watch_folder(&watch_root, Some(category), false)
                .await
                .unwrap();
            assert!(watch.enabled);
            assert!(!watch.recursive);
            assert_eq!(watch.category_id, Some(category));
            assert_eq!(catalog.list_watch_folders().await.unwrap().len(), 1);

            let first = catalog.scan_watch_folder(watch.id).await.unwrap();
            assert_eq!(first.discovered, 2, "kind={kind:?}");
            assert_eq!(first.imported, 2, "kind={kind:?}");
            assert_eq!(first.indexed, 2, "kind={kind:?}");
            assert_eq!(first.skipped, 0, "kind={kind:?}");
            assert!(first.errors.is_empty(), "kind={kind:?}");
            assert_eq!(catalog.unindexed_count().await.unwrap(), 0);

            // Second scan skips the two assets already imported.
            let second = catalog.scan_watch_folder(watch.id).await.unwrap();
            assert_eq!(second.imported, 0, "kind={kind:?}");
            assert_eq!(second.skipped, 2, "kind={kind:?}");

            // Verify category assignment
            let in_cat = catalog
                .find_in(AssetView::Category(category), "")
                .await
                .unwrap();
            let names: std::collections::BTreeSet<_> = in_cat
                .iter()
                .map(|(asset, _)| asset.display_name.as_str())
                .collect();
            assert_eq!(
                names,
                ["notes.txt", "top.png"].into_iter().collect(),
                "kind={kind:?}"
            );

            // Disable and verify scan_enabled_watch_folders skips it
            assert!(
                catalog
                    .set_watch_folder_enabled(watch.id, false)
                    .await
                    .unwrap()
            );
            assert!(
                catalog
                    .scan_enabled_watch_folders()
                    .await
                    .unwrap()
                    .is_empty()
            );

            // A recursive scan also imports deep.jpg.
            assert!(catalog.remove_watch_folder(watch.id).await.unwrap());
            assert!(catalog.list_watch_folders().await.unwrap().is_empty());

            let rec_watch = catalog
                .add_watch_folder(&watch_root, Some(category), true)
                .await
                .unwrap();
            let rec_scan = catalog.scan_watch_folder(rec_watch.id).await.unwrap();
            assert_eq!(rec_scan.discovered, 3, "kind={kind:?}");
            assert_eq!(rec_scan.imported, 1, "kind={kind:?}");
            assert_eq!(rec_scan.skipped, 2, "kind={kind:?}");
            assert_eq!(rec_scan.indexed, 1, "kind={kind:?}");
            assert_eq!(catalog.unindexed_count().await.unwrap(), 0);

            let in_cat = catalog
                .find_in(AssetView::Category(category), "")
                .await
                .unwrap();
            assert_eq!(in_cat.len(), 3, "kind={kind:?}");
            catalog.close().await.unwrap();
        });
    }
}

#[test]
fn managed_library_rejects_self_watching_loops_and_skips_package_during_ancestor_scan() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let managed_pkg = workspace.join("Studio.assetcraft");
    fs::create_dir_all(&managed_pkg).unwrap();
    let catalog_path = managed_pkg.join("catalog.sqlite");
    fs::write(workspace.join("outside.png"), PNG).unwrap();

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &catalog_path,
            "Managed Self-Watch Guard",
            &Appearance::default(),
            LibraryKind::Managed,
        )
        .await
        .unwrap();

        // Watching the Managed package root itself must be rejected
        let err = catalog
            .add_watch_folder(&managed_pkg, None, false)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::WatchFolder(_)), "{err:?}");

        // Watching a subdirectory inside the Managed package must also be rejected
        let content_dir = managed_pkg.join("content");
        fs::create_dir_all(&content_dir).unwrap();
        let err = catalog
            .add_watch_folder(&content_dir, None, true)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::WatchFolder(_)), "{err:?}");

        // Watching an ancestor directory recursively must import outside.png and never enter Studio.assetcraft
        let ancestor_watch = catalog
            .add_watch_folder(&workspace, None, true)
            .await
            .unwrap();
        let first = catalog.scan_watch_folder(ancestor_watch.id).await.unwrap();
        assert_eq!(first.imported, 1);
        assert_eq!(first.errors.len(), 0);

        // Re-scanning after Managed copied outside.png into Studio.assetcraft/content/sha256 must still import 0
        let second = catalog.scan_watch_folder(ancestor_watch.id).await.unwrap();
        assert_eq!(second.imported, 0);
        assert_eq!(catalog.find("").await.unwrap().len(), 1);
        catalog.close().await.unwrap();
    });
}

#[cfg(unix)]
#[test]
fn watch_folder_scan_rejects_escaping_symlinks_for_linked_and_managed() {
    use crate::common::{CATALOG, Fixture};
    use std::os::unix::fs::symlink;

    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        for recursive in [false, true] {
            let fixture = Fixture::new();
            let outside_dir = fixture.0.join("outside");
            let inbox = fixture.0.join("inbox");
            let sub = inbox.join("sub");
            fs::create_dir_all(&outside_dir).unwrap();
            fs::create_dir_all(&sub).unwrap();

            let secret = outside_dir.join("secret.png");
            fs::write(&secret, PNG).unwrap();
            let legit = inbox.join("legit.png");
            fs::write(&legit, PNG).unwrap();

            // Direct escaping file symlink + nested escaping file & dir symlinks.
            symlink(&secret, inbox.join("escape_direct.png")).unwrap();
            symlink(&secret, sub.join("escape_nested.png")).unwrap();
            symlink(&outside_dir, sub.join("escape_dir")).unwrap();

            let catalog_path = if kind == LibraryKind::Managed {
                let pkg = fixture.0.join("SymlinkWatch.assetcraft");
                fs::create_dir_all(&pkg).unwrap();
                pkg.join(CATALOG)
            } else {
                fixture.0.join(CATALOG)
            };

            block_on(async {
                let mut catalog = Catalog::create_with_kind(
                    &catalog_path,
                    "Symlink Watch",
                    &Appearance::default(),
                    kind,
                )
                .await
                .unwrap();
                let watch = catalog
                    .add_watch_folder(&inbox, None, recursive)
                    .await
                    .unwrap();
                let summary = catalog.scan_watch_folder(watch.id).await.unwrap();
                assert_eq!(
                    summary.imported, 1,
                    "only legit.png should be imported (kind={kind:?}, recursive={recursive})"
                );
                let assets = catalog.find("").await.unwrap();
                assert_eq!(assets.len(), 1);
                assert_eq!(assets[0].display_name, "legit.png");
                catalog.close().await.unwrap();
            });
        }
    }
}
