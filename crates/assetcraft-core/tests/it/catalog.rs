#![allow(unused_imports)]
use crate::common::{CATALOG, Fixture, JPEG, PNG};
use assetcraft::{AssetView, Catalog, Format};
use futures_executor::block_on;
use sha2::{Digest, Sha256};
use sqlx::Connection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use std::ffi::OsString;
use std::fs;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::thread;
use uuid::Uuid;

#[test]
fn upgrade_probe_recovers_an_interrupted_transaction_without_migrating() {
    const CHILD: &str = "ASSETCRAFT_TEST_HOT_JOURNAL";
    if let Some(path) = std::env::var_os(CHILD) {
        block_on(async {
            let options = SqliteConnectOptions::new().filename(path);
            let mut db = SqliteConnection::connect_with(&options).await.unwrap();
            sqlx::raw_sql("PRAGMA cache_size=5; BEGIN IMMEDIATE; UPDATE library SET name='uncommitted'; CREATE TABLE spill AS SELECT zeroblob(2097152) AS payload;")
                .execute(&mut db).await.unwrap();
            // Leave a real rollback journal, bypassing connection destructors.
            std::process::exit(0);
        });
    }
    let fixture = Fixture::new();
    let path = fixture.0.join(CATALOG);
    block_on(async {
        Catalog::create(&path, "Original")
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
        fixture.execute_sql("PRAGMA user_version=18").await;
    });
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "catalog::upgrade_probe_recovers_an_interrupted_transaction_without_migrating",
        ])
        .env(CHILD, &path)
        .status()
        .unwrap();
    assert!(child.success());
    assert!(fixture.0.join(format!("{CATALOG}-journal")).is_file());
    block_on(async {
        assert!(Catalog::needs_upgrade(&path).await.unwrap());
        let mut db = SqliteConnection::connect_with(
            &SqliteConnectOptions::new().filename(path).read_only(true),
        )
        .await
        .unwrap();
        let name: String = sqlx::query_scalar("SELECT name FROM library")
            .fetch_one(&mut db)
            .await
            .unwrap();
        let schema: u32 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut db)
            .await
            .unwrap();
        assert_eq!((name.as_str(), schema), ("Original", 18));
        db.close().await.unwrap();
    });
}

#[test]
fn migrating_version_eight_preserves_asset_associations_and_delete_cascades() {
    let fixture = Fixture::new();
    let baseline = fixture.0.join("version8.sqlite");
    let original = fixture.0.join("legacy.png");
    fixture.write("legacy.png", PNG);
    let asset = Uuid::new_v4();
    let category = Uuid::new_v4();
    block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(&baseline)
            .create_if_missing(true);
        let mut db = SqliteConnection::connect_with(&options).await.unwrap();
        for schema in [
            include_str!("../../migrations/schema.sql"),
            include_str!("../../migrations/schema_7.sql"),
            include_str!("../../migrations/schema_8.sql"),
        ] {
            sqlx::raw_sql(schema).execute(&mut db).await.unwrap();
        }
        sqlx::query("INSERT INTO library VALUES (1, ?, 'Legacy catalog', 0, 'category', NULL)")
            .bind(Uuid::new_v4().as_bytes().as_slice())
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO asset VALUES (?, ?, 'legacy.png', 'png', ?, 0)")
            .bind(asset.as_bytes().as_slice())
            .bind(assetcraft::local_file::encode_path(&original))
            .bind(Sha256::digest(PNG).as_slice())
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO folder (id, name) VALUES (?, 'Textures')")
            .bind(category.as_bytes().as_slice())
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO folder_asset VALUES (?, ?)")
            .bind(category.as_bytes().as_slice())
            .bind(asset.as_bytes().as_slice())
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO library_tag VALUES ('Approved')")
            .execute(&mut db)
            .await
            .unwrap();
        for query in [
            "INSERT INTO asset_state VALUES (?, 1, 1)",
            "INSERT INTO asset_details VALUES (?, 4, 'Keep this')",
            "INSERT INTO asset_tag VALUES (?, 'Approved')",
            "INSERT INTO asset_comment VALUES (42, ?, 0.25, 0.75, 'Existing comment')",
        ] {
            sqlx::query(query)
                .bind(asset.as_bytes().as_slice())
                .execute(&mut db)
                .await
                .unwrap();
        }
        db.close().await.unwrap();
    });
    let baseline_bytes = fs::read(&baseline).unwrap();
    block_on(async {
        Catalog::find_at(&baseline, "legacy").await.unwrap();
        assert_eq!(
            Catalog::point_comments_at(&baseline, asset).await.unwrap()[0].body,
            "Existing comment"
        );
    });
    assert_eq!(fs::read(&baseline).unwrap(), baseline_bytes);
    let upgraded = fixture.0.join(CATALOG);
    fs::copy(&baseline, &upgraded).unwrap();
    block_on(async {
        let mut catalog = Catalog::open(&upgraded).await.unwrap();
        let organization = catalog.organization().await.unwrap();
        let details = &organization.assets[&asset];
        assert_eq!(details.categories, [category]);
        assert_eq!(details.tags, ["Approved"]);
        assert_eq!(details.rating, 4);
        assert_eq!(details.notes, "Keep this");
        let trash = catalog
            .find_filtered(AssetView::Trash, "", None, false)
            .await
            .unwrap();
        assert_eq!(trash[0].0.id, asset);
        assert!(trash[0].1.favorite);
        assert_eq!(catalog.point_comments(asset).await.unwrap()[0].id, 42);
        catalog.close().await.unwrap();

        let mut db = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(upgraded)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let version: u32 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut db)
            .await
            .unwrap();
        assert_eq!(version, 30);
        let cursor_index: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = 'asset_cursor_order'",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(
            cursor_index, 1,
            "migration must add the keyset cursor index"
        );
        sqlx::query("DELETE FROM asset WHERE id = ?")
            .bind(asset.as_bytes().as_slice())
            .execute(&mut db)
            .await
            .unwrap();
        let rows: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM folder_asset) + (SELECT count(*) FROM asset_state)
             + (SELECT count(*) FROM asset_details) + (SELECT count(*) FROM asset_tag)
             + (SELECT count(*) FROM asset_comment)",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();
        assert_eq!(rows, 0);
        db.close().await.unwrap();
    });
    assert_eq!(fs::read(baseline).unwrap(), baseline_bytes);
    assert_eq!(fs::read(original).unwrap(), PNG);
}

#[test]
fn concurrent_catalog_creation_keeps_the_winner() {
    let fixture = Fixture::new();
    let path = fixture.0.join(CATALOG);
    let barrier = std::sync::Barrier::new(2);
    let results = thread::scope(|scope| {
        ["First library", "Second library"]
            .map(|name| {
                let path = &path;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    block_on(async {
                        let catalog = Catalog::create(path, name).await?;
                        catalog.close().await?;
                        Ok::<_, assetcraft::Error>(name)
                    })
                })
            })
            .map(|thread| thread.join().unwrap())
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let winner = results.into_iter().find_map(Result::ok).unwrap();
    block_on(async {
        let catalog = Catalog::open(&path).await.unwrap();
        assert_eq!(catalog.library().name, winner);
        catalog.close().await.unwrap();
    });
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn an_invalid_catalog_directory_leaves_no_destination_file() {
    let fixture = Fixture::new();
    let directory = fixture.0.join(OsString::from_vec(b"catalog-\xff".to_vec()));
    fs::create_dir(&directory).unwrap();
    let path = directory.join(CATALOG);
    assert!(block_on(Catalog::create(&path, "Library")).is_err());
    assert!(fs::read_dir(directory).unwrap().next().is_none());
}

#[test]
fn jpeg_with_large_leading_metadata_imports_with_its_full_digest() {
    use sha2::{Digest, Sha256};
    let fixture = Fixture::new();
    let mut bytes = JPEG[..2].to_vec();
    for _ in 0..17 {
        bytes.extend_from_slice(&[0xff, 0xfe, 0xff, 0xff]);
        bytes.resize(bytes.len() + 65533, b' ');
    }
    bytes.extend_from_slice(&JPEG[2..]);
    fixture.write("metadata.jpg", &bytes);
    block_on(async {
        let mut catalog = Catalog::create(&fixture.0.join(CATALOG), "Metadata")
            .await
            .unwrap();
        let outcomes = catalog
            .add(&[fixture.0.join("metadata.jpg")])
            .await
            .unwrap();
        let [assetcraft::Added::Imported(asset)] = outcomes.as_slice() else {
            panic!("{outcomes:?}");
        };
        assert_eq!(asset.format, assetcraft::Format::Jpeg);
        assert_eq!(
            asset.sha256_at_import,
            <[u8; 32]>::from(Sha256::digest(&bytes))
        );
    });
}

#[test]
fn truncated_unknown_file_is_rejected_instead_of_misclassified_as_jpeg() {
    let fixture = Fixture::new();
    // 2 bytes starting with RIFF prefix (incomplete header that asks for more bytes).
    fixture.write("truncated.bin", b"RI");
    let source = fixture.0.join("truncated.bin");
    let catalog_path = fixture.0.join(CATALOG);

    block_on(async {
        let mut catalog = Catalog::create(&catalog_path, "Detect").await.unwrap();
        let outcomes = catalog.add(std::slice::from_ref(&source)).await.unwrap();
        assert!(
            matches!(&outcomes[..], [assetcraft::Added::Rejected { .. }]),
            "truncated file must be rejected, got: {outcomes:?}"
        );
        catalog.close().await.unwrap();
    });
}

#[test]
fn find_by_formats_filters_using_indexed_formats_and_excludes_trashed() {
    let fixture = Fixture::new();
    fixture.write("a.png", PNG);
    fixture.write("b.jpg", JPEG);
    let png = fixture.0.join("a.png");
    let jpg = fixture.0.join("b.jpg");
    let catalog_path = fixture.0.join(CATALOG);

    block_on(async {
        let mut catalog = Catalog::create(&catalog_path, "Formats").await.unwrap();
        let outcomes = catalog.add(&[png, jpg]).await.unwrap();
        assert_eq!(outcomes.len(), 2);

        let pngs = catalog.find_by_formats(&[Format::Png]).await.unwrap();
        assert_eq!(pngs.len(), 1);
        assert_eq!(pngs[0].format, Format::Png);

        catalog.set_trashed(pngs[0].id, true).await.unwrap();
        assert!(
            catalog
                .find_by_formats(&[Format::Png])
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            catalog
                .find_by_formats(&[Format::Jpeg])
                .await
                .unwrap()
                .len(),
            1
        );
        catalog.close().await.unwrap();
    });
}

#[test]
fn copy_before_upgrade_removes_destination_catalog_when_file_copy_fails() {
    let fixture = Fixture::new();
    let source = fixture.0.join(CATALOG);
    let destination = fixture.0.join("backup.sqlite");

    block_on(async {
        let catalog = Catalog::create(&source, "Backup").await.unwrap();
        catalog.close().await.unwrap();

        let err = Catalog::copy_before_upgrade(&source, &destination, || {
            Err(std::io::Error::other("simulated package copy failure"))
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("simulated package copy failure"));
        assert!(!destination.exists());
    });
}

#[test]
fn schema_25_preserves_schema_24_forced_ocr_markers() {
    let fixture = Fixture::new();
    fixture.write("scan.png", PNG);
    block_on(async {
        let path = fixture.0.join(CATALOG);
        let mut catalog = Catalog::create(&path, "Forced markers").await.unwrap();
        let added = catalog.add(&[fixture.0.join("scan.png")]).await.unwrap();
        let id = match &added[0] {
            assetcraft::Added::Imported(a) => a.id,
            other => panic!("unexpected {other:?}"),
        };
        catalog.close().await.unwrap();

        // Recreate the schema-24 representation: an OCR stage row carrying the forced marker
        // and no separate refresh table.
        let mut db = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
        sqlx::query("DROP TABLE asset_ocr_refresh")
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO asset_stage_state
             (asset_id, stage, file_size, file_mtime_ms, engine, updated_at_unix_ms)
             VALUES (?, 'ocr', 0, 0, 'forced-refresh', 0)",
        )
        .bind(id.as_bytes().as_slice())
        .execute(&mut db)
        .await
        .unwrap();
        sqlx::query("PRAGMA user_version = 24")
            .execute(&mut db)
            .await
            .unwrap();
        db.close().await.unwrap();

        let mut catalog = Catalog::open(&path).await.unwrap();
        assert_eq!(
            catalog.ocr_pending_count().await.unwrap(),
            1,
            "schema 25 must copy the schema-24 forced-refresh marker"
        );
        catalog.close().await.unwrap();
    });
}

#[cfg(unix)]
#[test]
fn catalog_root_pin_rejects_symlink_escapes_for_linked_and_managed() {
    use assetcraft::{Appearance, CatalogRootPin, LibraryKind};
    use std::os::unix::fs::symlink;

    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let authorized_root = fixture.0.join("authorized");
        let outside_root = fixture.0.join("outside");
        fs::create_dir_all(&authorized_root).unwrap();
        fs::create_dir_all(&outside_root).unwrap();

        let inside_dir = match kind {
            LibraryKind::Linked => authorized_root.join("sub"),
            LibraryKind::Managed => authorized_root.join("Inside.assetcraft"),
        };
        let outside_dir = match kind {
            LibraryKind::Linked => outside_root.join("secret"),
            LibraryKind::Managed => outside_root.join("Outside.assetcraft"),
        };
        fs::create_dir_all(&inside_dir).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        let inside_catalog = inside_dir.join(CATALOG);
        let outside_catalog = outside_dir.join(CATALOG);

        block_on(async {
            Catalog::create_with_kind(&inside_catalog, "Inside", &Appearance::default(), kind)
                .await
                .unwrap()
                .close()
                .await
                .unwrap();
            Catalog::create_with_kind(&outside_catalog, "Outside", &Appearance::default(), kind)
                .await
                .unwrap()
                .close()
                .await
                .unwrap();
        });

        let root_pin = CatalogRootPin::open(&authorized_root).unwrap();
        let canonical_inside = fs::canonicalize(&inside_catalog).unwrap();
        let captured = root_pin.capture_catalog(&canonical_inside).unwrap();
        assert_eq!(captured.path(), canonical_inside.as_path());
        drop(captured);

        // Replace leaf catalog file with a symlink pointing outside the authorized root.
        fs::remove_file(&inside_catalog).unwrap();
        symlink(&outside_catalog, &inside_catalog).unwrap();
        assert!(
            root_pin.capture_catalog(&canonical_inside).is_err(),
            "leaf symlink escape must be rejected for {kind:?}"
        );

        // Replace intermediate directory with a symlink pointing outside the authorized root.
        fs::remove_file(&inside_catalog).unwrap();
        fs::remove_dir_all(&inside_dir).unwrap();
        symlink(&outside_dir, &inside_dir).unwrap();
        assert!(
            root_pin.capture_catalog(&canonical_inside).is_err(),
            "intermediate directory symlink escape must be rejected for {kind:?}"
        );
    }
}

#[test]
fn recover_hot_journal_pinned_recovers_without_migrating_schema() {
    use assetcraft::{Appearance, CatalogFilePin, LibraryKind};

    const CHILD: &str = "ASSETCRAFT_TEST_PINNED_HOT_JOURNAL";
    if let Some(path) = std::env::var_os(CHILD) {
        block_on(async {
            let options = SqliteConnectOptions::new().filename(path);
            let mut db = SqliteConnection::connect_with(&options).await.unwrap();
            sqlx::raw_sql(
                "PRAGMA cache_size=5; BEGIN IMMEDIATE; UPDATE library SET name='uncommitted'; CREATE TABLE spill AS SELECT zeroblob(2097152) AS payload;",
            )
            .execute(&mut db)
            .await
            .unwrap();
            std::process::exit(0);
        });
    }

    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let path = match kind {
            LibraryKind::Linked => fixture.0.join(CATALOG),
            LibraryKind::Managed => {
                let pkg = fixture.0.join("HotJournal.assetcraft");
                fs::create_dir(&pkg).unwrap();
                pkg.join(CATALOG)
            }
        };
        block_on(async {
            Catalog::create_with_kind(&path, "Original", &Appearance::default(), kind)
                .await
                .unwrap()
                .close()
                .await
                .unwrap();
            let mut db =
                SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
                    .await
                    .unwrap();
            sqlx::query("PRAGMA user_version = 25")
                .execute(&mut db)
                .await
                .unwrap();
            db.close().await.unwrap();
        });

        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "catalog::recover_hot_journal_pinned_recovers_without_migrating_schema",
            ])
            .env(CHILD, &path)
            .status()
            .unwrap();
        assert!(child.success());

        block_on(async {
            let pin = CatalogFilePin::capture(&path).unwrap();
            let err = match Catalog::open_read_only_pinned(&pin).await {
                Ok(_) => panic!("expected hot-journal read-only failure for {kind:?}"),
                Err(err) => err,
            };
            assert!(
                err.is_hot_journal(),
                "expected SQLITE_READONLY_ROLLBACK, got: {err}"
            );

            Catalog::recover_hot_journal_pinned(&pin).await.unwrap();

            let ro = Catalog::open_read_only_pinned(&pin).await.unwrap();
            assert_eq!(ro.library().name, "Original");
            ro.close().await.unwrap();

            let mut db = SqliteConnection::connect_with(
                &SqliteConnectOptions::new().filename(&path).read_only(true),
            )
            .await
            .unwrap();
            let schema: u32 = sqlx::query_scalar("PRAGMA user_version")
                .fetch_one(&mut db)
                .await
                .unwrap();
            assert_eq!(
                schema, 25,
                "hot-journal recovery must not persist a schema upgrade"
            );
            db.close().await.unwrap();
        });
    }
}

#[test]
fn category_recursive_counts_deduplicate_and_exclude_trashed_for_linked_and_managed() {
    use assetcraft::{Appearance, AssetView, LibraryKind, MetadataEdit};

    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        fixture.write("a.png", PNG);
        fixture.write("b.jpg", JPEG);
        fixture.write("c.png", PNG);
        let path = match kind {
            LibraryKind::Linked => fixture.0.join(CATALOG),
            LibraryKind::Managed => {
                let pkg = fixture.0.join("Counts.assetcraft");
                fs::create_dir(&pkg).unwrap();
                pkg.join(CATALOG)
            }
        };

        block_on(async {
            let mut catalog =
                Catalog::create_with_kind(&path, "Counts", &Appearance::default(), kind)
                    .await
                    .unwrap();
            let added = catalog
                .add(&[
                    fixture.0.join("a.png"),
                    fixture.0.join("b.jpg"),
                    fixture.0.join("c.png"),
                ])
                .await
                .unwrap();
            let ids: Vec<_> = added
                .into_iter()
                .map(|item| match item {
                    assetcraft::Added::Imported(asset) => asset.id,
                    other => panic!("unexpected {other:?}"),
                })
                .collect();

            let parent = catalog.create_category(None, "Parent").await.unwrap();
            let child = catalog
                .create_category(Some(parent), "Child")
                .await
                .unwrap();
            let grandchild = catalog
                .create_category(Some(child), "Grandchild")
                .await
                .unwrap();

            // Asset 0 in both parent and grandchild (must only count once in parent).
            catalog
                .edit_metadata(
                    &[ids[0]],
                    &MetadataEdit::Category {
                        id: parent,
                        linked: true,
                    },
                )
                .await
                .unwrap();
            catalog
                .edit_metadata(
                    &[ids[0]],
                    &MetadataEdit::Category {
                        id: grandchild,
                        linked: true,
                    },
                )
                .await
                .unwrap();
            // Asset 1 in child only.
            catalog
                .edit_metadata(
                    &[ids[1]],
                    &MetadataEdit::Category {
                        id: child,
                        linked: true,
                    },
                )
                .await
                .unwrap();
            // Asset 2 in grandchild, then trashed (must be excluded from all counts).
            catalog
                .edit_metadata(
                    &[ids[2]],
                    &MetadataEdit::Category {
                        id: grandchild,
                        linked: true,
                    },
                )
                .await
                .unwrap();
            catalog.set_trashed(ids[2], true).await.unwrap();

            let org = catalog.organization().await.unwrap();
            assert_eq!(org.counts[&AssetView::Category(grandchild)], 1);
            assert_eq!(org.counts[&AssetView::Category(child)], 2);
            assert_eq!(org.counts[&AssetView::Category(parent)], 2);
            catalog.close().await.unwrap();
        });
    }
}

#[test]
fn move_category_reorders_reparents_and_rejects_cycles_for_linked_and_managed() {
    use assetcraft::{Appearance, LibraryKind};

    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let fixture = Fixture::new();
        let path = match kind {
            LibraryKind::Linked => fixture.0.join(CATALOG),
            LibraryKind::Managed => {
                let pkg = fixture.0.join("Order.assetcraft");
                fs::create_dir(&pkg).unwrap();
                pkg.join(CATALOG)
            }
        };

        block_on(async {
            let mut catalog =
                Catalog::create_with_kind(&path, "Order", &Appearance::default(), kind)
                    .await
                    .unwrap();
            let a = catalog.create_category(None, "Alpha").await.unwrap();
            let b = catalog.create_category(None, "Beta").await.unwrap();
            let c = catalog.create_category(None, "Gamma").await.unwrap();

            let names: Vec<_> = catalog
                .categories()
                .await
                .unwrap()
                .into_iter()
                .map(|cat| cat.name)
                .collect();
            assert_eq!(names, ["Alpha", "Beta", "Gamma"]);

            // Reorder Gamma to index 0 at root.
            catalog.move_category(c, None, Some(0)).await.unwrap();
            let names: Vec<_> = catalog
                .categories()
                .await
                .unwrap()
                .into_iter()
                .map(|cat| cat.name)
                .collect();
            assert_eq!(names, ["Gamma", "Alpha", "Beta"]);

            // Reparent Beta under Gamma, then Alpha under Beta.
            catalog.move_category(b, Some(c), Some(0)).await.unwrap();
            catalog.move_category(a, Some(b), Some(0)).await.unwrap();

            // Cycle detection: Gamma cannot move under itself or its descendant Alpha.
            assert!(matches!(
                catalog.move_category(c, Some(c), None).await,
                Err(assetcraft::Error::InvalidCategoryParent)
            ));
            assert!(matches!(
                catalog.move_category(c, Some(a), None).await,
                Err(assetcraft::Error::InvalidCategoryParent)
            ));

            // Persistence across close/reopen.
            catalog.close().await.unwrap();
            let mut reopened = Catalog::open(&path).await.unwrap();
            let cats = reopened.categories().await.unwrap();
            let gamma = cats.iter().find(|cat| cat.id == c).unwrap();
            let beta = cats.iter().find(|cat| cat.id == b).unwrap();
            let alpha = cats.iter().find(|cat| cat.id == a).unwrap();
            assert_eq!(gamma.parent, None);
            assert_eq!(beta.parent, Some(c));
            assert_eq!(alpha.parent, Some(b));
            reopened.close().await.unwrap();
        });
    }
}
