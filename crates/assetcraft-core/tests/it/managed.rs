#![allow(unused_imports)]
use crate::common::{CATALOG, Fixture, JPEG, PNG};
use assetcraft::{AssetView, Catalog, Format};
use futures_executor::block_on;
use sha2::{Digest, Sha256};
use sqlx::Connection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[test]
fn managed_library_stores_standalone_bytes_once_and_reopens_after_moving_the_package() {
    use assetcraft::{Added, Appearance, LibraryKind, MetadataEdit};

    let fixture = Fixture::new();
    fixture.write("logo.png", PNG);
    fixture.write("alias.png", PNG);
    let source = fixture.0.join("logo.png");
    let package = fixture.0.join("Design.assetcraft");
    let moved_package = fixture.0.join("Moved.assetcraft");
    fs::create_dir(&package).unwrap();

    block_on(async {
        let path = package.join(CATALOG);
        let mut catalog = Catalog::create_with_kind(
            &path,
            "Design",
            &Appearance::default(),
            LibraryKind::Managed,
        )
        .await
        .unwrap();
        let brand = catalog.create_category(None, "Brand").await.unwrap();
        let review = catalog.create_category(None, "Review").await.unwrap();
        let mut results = catalog
            .add_to_category(std::slice::from_ref(&source), Some(brand))
            .await
            .unwrap();
        let Added::Imported(asset) = results.remove(0) else {
            panic!("expected an imported asset");
        };
        let id = asset.id.simple().to_string();
        let relative = asset.path.strip_prefix(&package).unwrap().to_path_buf();
        assert!(relative.starts_with("content/sha256"));
        assert!(
            !package
                .join(format!("originals/{}/{id}.png", &id[..2]))
                .exists()
        );
        let target = fixture.0.join("portable");
        let exported = catalog
            .materialize_managed_asset(asset.id, &target)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(exported.file_name().unwrap(), "logo.png");
        assert_eq!(fs::read(exported).unwrap(), PNG);
        assert_eq!(fs::read(&asset.path).unwrap(), PNG);
        assert_eq!(fs::read(&source).unwrap(), PNG);
        catalog
            .edit_metadata(
                &[asset.id],
                &MetadataEdit::Category {
                    id: review,
                    linked: true,
                },
            )
            .await
            .unwrap();
        catalog.close().await.unwrap();

        fs::rename(&package, &moved_package).unwrap();
        let mut catalog = Catalog::open(&moved_package.join(CATALOG)).await.unwrap();
        assert_eq!(catalog.library().kind, LibraryKind::Managed);
        for category in [brand, review] {
            let assets = catalog
                .find_in(AssetView::Category(category), "logo.png")
                .await
                .unwrap();
            assert_eq!(assets.len(), 1);
            let restored = &assets[0].0;
            assert_eq!(restored.id, asset.id);
            assert_eq!(restored.path, moved_package.join(&relative));
            assert_eq!(fs::read(&restored.path).unwrap(), PNG);
        }
        let outcomes = catalog.add(&[moved_package.join(relative)]).await.unwrap();
        assert!(matches!(&outcomes[..], [Added::Existing(existing)] if existing.id == asset.id));
        let aliases = catalog.add(&[fixture.0.join("alias.png")]).await.unwrap();
        let [Added::Imported(alias)] = aliases.as_slice() else {
            panic!("expected an independent alias");
        };
        assert_ne!(alias.id, asset.id);
        assert_eq!(
            alias.path,
            moved_package.join(asset.path.strip_prefix(&package).unwrap())
        );
        catalog.set_trashed(alias.id, true).await.unwrap();
        let purge = catalog
            .empty_trash(|_| panic!("the shared blob must stay in the package"))
            .await
            .unwrap();
        assert_eq!(purge.removed, 1);
        assert_eq!(fs::read(&alias.path).unwrap(), PNG);
        catalog.close().await.unwrap();
    });
}

#[test]
fn a_rolled_back_managed_import_removes_its_copies() {
    let fixture = Fixture::new();
    fixture.write("logo.png", PNG);
    let source = fixture.0.join("logo.png");
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &package.join(CATALOG),
            "Design",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        let category = catalog.create_category(None, "Temporary").await.unwrap();
        catalog.delete_category(category).await.unwrap();
        assert!(
            catalog
                .add_to_category(std::slice::from_ref(&source), Some(category))
                .await
                .is_err()
        );
        assert!(catalog.find("").await.unwrap().is_empty());
        for dir in [
            package.join("originals"),
            package.join("content").join("sha256"),
        ] {
            if dir.exists() {
                for shard in fs::read_dir(dir).unwrap() {
                    assert!(
                        fs::read_dir(shard.unwrap().path())
                            .unwrap()
                            .next()
                            .is_none()
                    );
                }
            }
        }
        assert_eq!(fs::read(&source).unwrap(), PNG);
    });
}

#[test]
fn linked_conversion_recovers_after_a_failed_copy_and_commits_all_paths_together() {
    use assetcraft::{Appearance, LibraryKind, MetadataEdit};

    let fixture = Fixture::new();
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    let catalog_path = package.join(CATALOG);
    fixture.write("a.png", PNG);
    fixture.write("z.png", PNG);
    let first = fixture.0.join("a.png");
    let last = fixture.0.join("z.png");

    block_on(async {
        let mut catalog =
            Catalog::create_with_appearance(&catalog_path, "Design", &Appearance::default())
                .await
                .unwrap();
        catalog.add(&[first.clone(), last.clone()]).await.unwrap();
        let before = catalog.find("").await.unwrap();
        let id = before[0].id;
        catalog
            .edit_metadata(&[id], &MetadataEdit::Notes("Keep this note".into()))
            .await
            .unwrap();
        let mut stale = Catalog::open(&catalog_path).await.unwrap();
        fs::remove_file(&last).unwrap();
        assert!(catalog.convert_to_managed().await.is_err());
        catalog.close().await.unwrap();

        let mut catalog = Catalog::open(&catalog_path).await.unwrap();
        assert_eq!(catalog.library().kind, LibraryKind::Linked);
        assert_eq!(catalog.find("").await.unwrap(), before);
        fs::write(&last, PNG).unwrap();
        let mut edited = PNG.to_vec();
        edited.extend_from_slice(b"edited");
        fs::write(&first, &edited).unwrap();
        catalog.convert_to_managed().await.unwrap();
        assert_eq!(catalog.library().kind, LibraryKind::Managed);
        for (converted, original) in catalog.find("").await.unwrap().iter().zip(&before) {
            assert_eq!(converted.id, original.id);
            assert!(converted.path.starts_with(package.join("content/sha256")));
            assert_eq!(
                fs::read(&converted.path).unwrap(),
                fs::read(&original.path).unwrap()
            );
        }
        assert_eq!(
            catalog.organization().await.unwrap().assets[&id].notes,
            "Keep this note"
        );

        assert!(stale.find("").await.is_err());
        assert!(
            stale
                .browse_snapshot(AssetView::All, "", None, false)
                .await
                .is_err()
        );
        fixture.write("later.png", PNG);
        assert!(stale.add(&[fixture.0.join("later.png")]).await.is_err());
        assert_eq!(catalog.find("").await.unwrap().len(), before.len());
        catalog.close().await.unwrap();
    });
}

#[test]
fn emptying_managed_trash_moves_only_managed_files_and_keeps_failures_for_retry() {
    use assetcraft::{Appearance, LibraryKind};

    let fixture = Fixture::new();
    fixture.write("first.png", PNG);
    fixture.write("retry.png", PNG);
    fixture.write("keep.png", PNG);
    let package = fixture.0.join("Design.assetcraft");
    let bin = fixture.0.join("fake-system-trash");
    fs::create_dir(&package).unwrap();
    fs::create_dir(&bin).unwrap();

    block_on(async {
        let path = package.join(CATALOG);
        let mut catalog = Catalog::create_with_kind(
            &path,
            "Design",
            &Appearance::default(),
            LibraryKind::Managed,
        )
        .await
        .unwrap();
        catalog
            .add(&[
                fixture.0.join("first.png"),
                fixture.0.join("retry.png"),
                fixture.0.join("keep.png"),
            ])
            .await
            .unwrap();
        let assets = catalog.find("").await.unwrap();
        catalog.close().await.unwrap();
        let mut db = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
        for asset in assets {
            write_legacy_managed_original(&mut db, &package, &asset).await;
        }
        db.close().await.unwrap();
        let mut catalog = Catalog::open(&path).await.unwrap();
        let first = catalog.find("first").await.unwrap().remove(0);
        let retry = catalog.find("retry").await.unwrap().remove(0);
        catalog.set_trashed(first.id, true).await.unwrap();
        catalog.set_trashed(retry.id, true).await.unwrap();
        let outcome = catalog
            .empty_trash(|path| {
                assert!(path.starts_with(package.join("originals")));
                if path == retry.path {
                    return Err(std::io::Error::other("trash unavailable"));
                }
                assert_eq!(path, first.path);
                fs::rename(path, bin.join(path.file_name().unwrap()))
            })
            .await
            .unwrap();
        assert_eq!(outcome.removed, 1);
        assert_eq!(outcome.failures.len(), 1);
        assert!(retry.path.is_file());
        assert!(!first.path.exists());
        catalog.close().await.unwrap();

        let mut catalog = Catalog::open(&path).await.unwrap();
        assert_eq!(
            catalog.find_in(AssetView::Trash, "").await.unwrap()[0].0,
            retry
        );
        assert_eq!(catalog.find("").await.unwrap()[0].display_name, "keep.png");
        for name in ["first.png", "retry.png", "keep.png"] {
            assert_eq!(fs::read(fixture.0.join(name)).unwrap(), PNG);
        }
        // A system-trash move may succeed before the catalog transaction rolls back.
        fs::rename(&retry.path, bin.join(retry.path.file_name().unwrap())).unwrap();
        assert!(catalog.set_trashed(retry.id, false).await.is_err());
        let outcome = catalog
            .empty_trash(|_| panic!("the managed original was already moved"))
            .await
            .unwrap();
        assert_eq!(outcome.removed, 1);
        assert!(outcome.failures.is_empty());
        assert!(
            catalog
                .find_in(AssetView::Trash, "")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(catalog.find("").await.unwrap()[0].path.is_file());
        assert_eq!(fs::read_dir(&bin).unwrap().count(), 2);
    });
}

#[test]
fn conversion_replaces_its_interrupted_copy_after_the_original_changes() {
    let fixture = Fixture::new();
    fixture.write("logo.png", PNG);
    let source = fixture.0.join("logo.png");
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();

    block_on(async {
        let mut catalog = Catalog::create(&package.join(CATALOG), "Design")
            .await
            .unwrap();
        catalog.add(std::slice::from_ref(&source)).await.unwrap();
        let asset = catalog.find("").await.unwrap().remove(0);
        let id = asset.id.simple().to_string();
        let shard = package.join("originals").join(&id[..2]);
        fs::create_dir_all(&shard).unwrap();
        let copy = shard.join(format!("{id}.png"));
        let marker = copy.with_extension("png.conversion-sha256");
        // On interruption the verified copy and its ownership record survive, but the
        // SQLite transaction rolls back. Recreate that on-disk state.
        fs::write(&copy, PNG).unwrap();
        fs::write(&marker, asset.sha256_at_import).unwrap();
        let mut edited = PNG.to_vec();
        edited.extend_from_slice(b"edited");
        fs::write(&source, &edited).unwrap();

        catalog.convert_to_managed().await.unwrap();
        assert_eq!(catalog.library().kind, assetcraft::LibraryKind::Managed);
        assert!(!copy.exists());
        assert_eq!(fs::read(&source).unwrap(), edited);
        let converted = catalog.find("").await.unwrap().remove(0);
        assert_eq!(fs::read(&converted.path).unwrap(), edited);
        let digest: [u8; 32] = Sha256::digest(&edited).into();
        assert_eq!(converted.sha256_at_import, digest);
        assert!(!marker.exists());
    });
}

#[test]
fn managed_models_copy_available_resources_and_report_incomplete_assets() {
    use assetcraft::Added;

    let fixture = Fixture::new();
    fixture.write(
        "external.gltf",
        br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"geometry.bin","byteLength":4}]}"#,
    );
    fixture.write("embedded.gltf", br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"data:application/octet-stream;base64,AAAAAA==","byteLength":4}]}"#);
    let package = fixture.0.join("Design.assetcraft");
    let managed = fixture.0.join("Managed.assetcraft");
    let staged = fixture.0.join("Incomplete.assetcraft");
    fs::create_dir(&package).unwrap();
    fs::create_dir(&managed).unwrap();
    fs::create_dir(&staged).unwrap();
    block_on(async {
        let external = fixture.0.join("external.gltf");
        let embedded = fixture.0.join("embedded.gltf");
        let mut catalog = Catalog::create(&package.join(CATALOG), "Design")
            .await
            .unwrap();
        let (_, originals) = catalog
            .add_to_category_tracking_originals(std::slice::from_ref(&external), None)
            .await
            .unwrap();
        assert!(originals.into_warnings()[0].contains("geometry.bin"));
        let staged_catalog = staged.join(CATALOG);
        let originals = catalog
            .stage_managed_copy_tracking_originals(&staged_catalog)
            .await
            .unwrap();
        let warnings = originals.trash_verified(&staged_catalog, |_, _verified| {
            panic!("Incomplete originals must be kept")
        });
        assert!(warnings[0].contains("geometry.bin"));
        let staged = Catalog::open(&staged_catalog).await.unwrap();
        assert_eq!(staged.library().kind, assetcraft::LibraryKind::Managed);
        staged.close().await.unwrap();
        assert!(external.is_file());

        let mut target = Catalog::create_with_kind(
            &managed.join(CATALOG),
            "Managed",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        let (outcomes, originals) = target
            .add_to_category_tracking_originals(&[external.clone(), embedded], None)
            .await
            .unwrap();
        assert!(matches!(
            &outcomes[..],
            [Added::Imported(_), Added::Imported(_)]
        ));
        assert!(originals.into_warnings()[0].contains("geometry.bin"));
        assert_eq!(target.find("").await.unwrap().len(), 2);

        fixture.write("geometry.bin", &[0; 4]);
        fixture.write("unreferenced.bin", b"unrelated");
        catalog.convert_to_managed().await.unwrap();
        let asset = catalog.find("").await.unwrap().remove(0);
        let bundle = fixture.0.join("portable");
        materialized(&mut catalog, asset.id, &bundle).await;
        assert_eq!(fs::read(bundle.join("geometry.bin")).unwrap(), [0; 4]);
        assert!(!bundle.join("unreferenced.bin").exists());
        assert_eq!(fs::read(&asset.path).unwrap(), fs::read(&external).unwrap());
        catalog.close().await.unwrap();
        let mut reopened = Catalog::open(&package.join(CATALOG)).await.unwrap();
        let asset = reopened.find("").await.unwrap().remove(0);
        reopened.set_trashed(asset.id, true).await.unwrap();
        let removed = reopened
            .empty_trash(|_| panic!("shared library contents must stay in the package"))
            .await
            .unwrap();
        assert_eq!(removed.removed, 1);
        assert!(asset.path.is_file());
        assert!(external.is_file());
    });
}

#[test]
fn conversion_rejects_an_existing_copy_with_different_bytes_without_overwriting_it() {
    let fixture = Fixture::new();
    fixture.write("logo.png", PNG);
    let source = fixture.0.join("logo.png");
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    let path = package.join(CATALOG);

    block_on(async {
        let mut catalog = Catalog::create(&path, "Design").await.unwrap();
        catalog.add(std::slice::from_ref(&source)).await.unwrap();
        let asset = catalog.find("").await.unwrap().remove(0);
        let id = asset.id.simple().to_string();
        let shard = package.join("originals").join(&id[..2]);
        fs::create_dir_all(&shard).unwrap();
        let collision = shard.join(format!("{id}.png"));
        fs::write(&collision, JPEG).unwrap();

        let error = catalog.convert_to_managed().await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("previous conversion copy differs")
        );
        catalog.close().await.unwrap();
        let mut reopened = Catalog::open(&path).await.unwrap();
        assert_eq!(reopened.library().kind, assetcraft::LibraryKind::Linked);
        assert_eq!(reopened.find("").await.unwrap(), vec![asset]);
        assert_eq!(fs::read(&source).unwrap(), PNG);
        assert_eq!(fs::read(&collision).unwrap(), JPEG);
    });
}

#[test]
fn managed_library_can_retry_an_import_after_a_directory_collision() {
    use assetcraft::{Added, Appearance, LibraryKind};

    let fixture = Fixture::new();
    fixture.write("logo.png", PNG);
    let source = fixture.0.join("logo.png");
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    let path = package.join(CATALOG);
    let originals = package.join("originals");

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &path,
            "Design",
            &Appearance::default(),
            LibraryKind::Managed,
        )
        .await
        .unwrap();
        fs::write(&originals, b"existing content").unwrap();
        let rejected = catalog.add(std::slice::from_ref(&source)).await.unwrap();
        assert!(matches!(&rejected[..], [Added::Rejected { path, .. }] if path == &source));
        assert!(catalog.find("").await.unwrap().is_empty());
        assert_eq!(fs::read(&originals).unwrap(), b"existing content");
        assert_eq!(fs::read(&source).unwrap(), PNG);
        fs::rename(&originals, package.join("saved-content")).unwrap();

        let imported = catalog.add(std::slice::from_ref(&source)).await.unwrap();
        let [Added::Imported(asset)] = &imported[..] else {
            panic!("expected successful retry");
        };
        assert_eq!(fs::read(&asset.path).unwrap(), PNG);
        assert_eq!(catalog.find("").await.unwrap(), vec![asset.clone()]);
        assert_eq!(fs::read(&source).unwrap(), PNG);
    });
}

fn rename_verified_fixture(
    source: &std::path::Path,
    trash: &std::path::Path,
) -> std::io::Result<()> {
    let result = fs::rename(source, trash.join(source.file_name().unwrap()));
    #[cfg(windows)]
    assert_eq!(result.as_ref().unwrap_err().raw_os_error(), Some(32)); // ERROR_SHARING_VIOLATION
    result
}

// A pathname-only backend can rename the open file on Unix. On Windows the
// verification handle intentionally denies delete sharing until the callback returns.
fn assert_verified_cleanup(
    source: &std::path::Path,
    trash: &std::path::Path,
    warnings: &[String],
    other_warnings: usize,
) {
    let destination = trash.join(source.file_name().unwrap());
    if cfg!(windows) {
        assert_eq!(warnings.len(), other_warnings + 1, "{warnings:?}");
        assert!(
            warnings
                .iter()
                .any(|message| message.contains(&source.display().to_string()))
        );
        assert_eq!(fs::read(source).unwrap(), PNG);
        assert!(!destination.exists());
    } else {
        assert_eq!(warnings.len(), other_warnings, "{warnings:?}");
        assert!(!source.exists());
        assert_eq!(fs::read(destination).unwrap(), PNG);
    }
}

#[test]
fn conversion_trashes_only_originals_with_verified_managed_copies() {
    for staged in [false, true] {
        let fixture = Fixture::new();
        let package = fixture.0.join("Design.assetcraft");
        fs::create_dir(&package).unwrap();
        let published = package.join(CATALOG);
        let source = if staged {
            fixture.0.join(CATALOG)
        } else {
            published.clone()
        };
        let matching = fixture.0.join("matching.png");
        let edited = fixture.0.join("edited.png");
        let damaged = fixture.0.join("damaged.png");
        for path in [&matching, &edited, &damaged] {
            fs::write(path, PNG).unwrap();
        }
        let mut damaged_bytes = PNG.to_vec();
        damaged_bytes.extend_from_slice(b"unique payload");
        fs::write(&damaged, &damaged_bytes).unwrap();
        let trash = fixture.0.join("test-trash");
        fs::create_dir(&trash).unwrap();
        block_on(async {
            let mut catalog = Catalog::create(&source, "Design").await.unwrap();
            catalog
                .add(&[matching.clone(), edited.clone(), damaged.clone()])
                .await
                .unwrap();
            let originals = if staged {
                catalog
                    .stage_managed_copy_tracking_originals(&published)
                    .await
                    .unwrap()
            } else {
                catalog
                    .convert_to_managed_tracking_originals()
                    .await
                    .unwrap()
            };
            assert!(matching.exists());
            let mut managed = Catalog::open(&published).await.unwrap();
            let copy = managed
                .find("")
                .await
                .unwrap()
                .into_iter()
                .find(|asset| asset.display_name == "damaged.png")
                .unwrap();
            let files = managed.managed_asset_files(copy.id).await.unwrap();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].digest, Some(copy.sha256_at_import));
            fs::write(&copy.path, JPEG).unwrap();
            fs::write(&edited, JPEG).unwrap();
            let warnings = originals.trash_verified(&published, |original, _verified| {
                rename_verified_fixture(original, &trash)
            });
            assert_verified_cleanup(&matching, &trash, &warnings, 2);
            assert_eq!(fs::read(&edited).unwrap(), JPEG);
            assert_eq!(fs::read(&damaged).unwrap(), damaged_bytes);
        });
    }
}

#[test]
fn managed_import_trashes_only_newly_imported_and_still_verified_originals() {
    let fixture = Fixture::new();
    let package = fixture.0.join("Design.assetcraft");
    let trash = fixture.0.join("test-trash");
    fs::create_dir(&package).unwrap();
    fs::create_dir(&trash).unwrap();
    let path = package.join(CATALOG);
    let unchanged = fixture.0.join("new.png");
    let edited = fixture.0.join("edited.png");
    let kept = fixture.0.join("kept.png");
    let missing = fixture.0.join("missing.png");
    for original in [&unchanged, &edited, &kept] {
        fs::write(original, PNG).unwrap();
    }

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &path,
            "Design",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        let outcomes = catalog.add(std::slice::from_ref(&kept)).await.unwrap();
        let assetcraft::Added::Imported(kept_copy) = &outcomes[0] else {
            panic!("expected managed copy");
        };
        let (outcomes, originals) = catalog
            .add_to_category_tracking_originals(
                &[
                    unchanged.clone(),
                    edited.clone(),
                    missing,
                    kept_copy.path.clone(),
                ],
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            outcomes.as_slice(),
            [
                assetcraft::Added::Imported(_),
                assetcraft::Added::Imported(_),
                assetcraft::Added::Rejected { .. },
                assetcraft::Added::Existing(_),
            ]
        ));
        assert!(unchanged.exists());
        fs::write(&edited, JPEG).unwrap();
        let warnings = originals.trash_verified(&path, |source, _verified| {
            rename_verified_fixture(source, &trash)
        });
        assert_verified_cleanup(&unchanged, &trash, &warnings, 1);
        assert!(
            warnings
                .iter()
                .any(|message| message.contains("edited.png"))
        );
        assert_eq!(fs::read(edited).unwrap(), JPEG);
        assert_eq!(fs::read(kept).unwrap(), PNG);
        assert_eq!(fs::read(&kept_copy.path).unwrap(), PNG);
        assert_eq!(catalog.find("").await.unwrap().len(), 3);
    });
}

#[test]
fn managed_obj_collects_materials_and_referenced_textures() {
    let fixture = Fixture::new();
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    fs::create_dir(fixture.0.join("textures")).unwrap();
    fixture.write("textures/used.png", PNG);
    fixture.write("textures/unrelated.png", PNG);
    fixture.write("material.mtl", b"newmtl base\nmap_Kd textures/used.png\n");
    fixture.write(
        "mesh.obj",
        b"mtllib material.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl base\nf 1 2 3\n",
    );
    let source = fixture.0.join("mesh.obj");
    block_on(async {
        let path = package.join(CATALOG);
        let mut catalog = Catalog::create_with_kind(
            &path,
            "Design",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        let outcomes = catalog.add(&[source]).await.unwrap();
        let assetcraft::Added::Imported(asset) = &outcomes[0] else {
            panic!("{outcomes:?}");
        };
        let folder = fixture.0.join("preview");
        materialized(&mut catalog, asset.id, &folder).await;
        assert_eq!(
            fs::read(folder.join("material.mtl")).unwrap(),
            b"newmtl base\nmap_Kd textures/used.png\n"
        );
        assert_eq!(fs::read(folder.join("textures/used.png")).unwrap(), PNG);
        assert!(!folder.join("textures/unrelated.png").exists());
    });
}

#[test]
fn managed_svg_copies_nested_resources_and_refuses_paths_outside_the_asset() {
    let fixture = Fixture::new();
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    fs::create_dir_all(fixture.0.join("assets/nested")).unwrap();
    fixture.write("assets/nested/image.png", PNG);
    fixture.write("outside.png", PNG);
    fixture.write(
        "assets/example.svg",
        br#"<svg xmlns="http://www.w3.org/2000/svg"><use href="nested/companion.svg#art"/></svg>"#,
    );
    fixture.write(
        "assets/nested/companion.svg",
        br#"<svg xmlns="http://www.w3.org/2000/svg"><image id="art" href="image.png"/></svg>"#,
    );
    fixture.write(
        "assets/escape.svg",
        br#"<svg xmlns="http://www.w3.org/2000/svg"><image href="%2e%2e/outside.png"/></svg>"#,
    );
    block_on(async {
        let path = package.join(CATALOG);
        let mut catalog = Catalog::create_with_kind(
            &path,
            "Design",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        let outcomes = catalog
            .add(&[
                fixture.0.join("assets/example.svg"),
                fixture.0.join("assets/escape.svg"),
            ])
            .await
            .unwrap();
        let [
            assetcraft::Added::Imported(asset),
            assetcraft::Added::Rejected { error, .. },
        ] = outcomes.as_slice()
        else {
            panic!("{outcomes:?}");
        };
        let folder = fixture.0.join("preview");
        materialized(&mut catalog, asset.id, &folder).await;
        assert_eq!(fs::read(folder.join("nested/image.png")).unwrap(), PNG);
        assert!(folder.join("nested/companion.svg").is_file());
        assert!(error.to_string().contains("inside the asset folder"));
        assert!(fixture.0.join("outside.png").is_file());
    });
}

#[test]
fn managed_usda_cad_and_svg_preserve_nested_local_references() {
    let fixture = Fixture::new();
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    fs::create_dir(fixture.0.join("nested")).unwrap();
    fixture.write("nested/texture.png", PNG);
    {
        use craft::usd::scene::{UsdAttr, UsdLayer, UsdPrim, UsdValue, write_usdc};
        let mut shader = UsdPrim::new("Shader", "Shader");
        shader.attrs.push(UsdAttr::new(
            "inputs:file",
            "asset",
            Some(UsdValue::Asset("nested/texture.png".to_owned())),
        ));
        fixture.write("binary.usdc", &write_usdc(&UsdLayer::new(shader)).unwrap());
    }
    fixture.write(
        "nested/child.usda",
        b"#usda 1.0\ndef Shader \"Shader\" { asset inputs:file = @texture.png@ }\n",
    );
    fixture.write(
        "root.usda",
        b"#usda 1.0\n( subLayers = [@nested/child.usda@] )\n# @missing.usda@\n",
    );
    fixture.write(
        "nested/style.css",
        b"/* url(missing.png) */ .asset { fill: url('texture.png'); }",
    );
    fixture.write("style.svg", br#"<?xml-stylesheet type="text/css" href="nested/style.css"?><svg xmlns="http://www.w3.org/2000/svg"><style>@import "nested/style.css";</style></svg>"#);
    fixture.write(
        "drawing.dxf",
        b"0\nSECTION\n2\nOBJECTS\n0\nIMAGEDEF\n1\nnested/texture.png\n0\nENDSEC\n0\nEOF\n",
    );
    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &package.join(CATALOG),
            "Design",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        for input in ["root.usda", "binary.usdc", "drawing.dxf", "style.svg"] {
            let outcomes = catalog.add(&[fixture.0.join(input)]).await.unwrap();
            let [assetcraft::Added::Imported(asset)] = outcomes.as_slice() else {
                panic!("{outcomes:?}");
            };
            let bundle = fixture.0.join(format!("preview-{input}"));
            materialized(&mut catalog, asset.id, &bundle).await;
            assert_eq!(
                fs::read(bundle.join("nested/texture.png")).unwrap(),
                PNG,
                "{input}"
            );
            assert_eq!(
                fs::read(&asset.path).unwrap(),
                fs::read(fixture.0.join(input)).unwrap()
            );
        }
    });
}

#[test]
fn managed_fbx_preserves_local_texture_and_ignores_its_absolute_fallback() {
    let fixture = Fixture::new();
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    fs::create_dir(fixture.0.join("textures")).unwrap();
    fixture.write("textures/color.png", PNG);
    fixture.write(
        "mesh.fbx",
        br#"FBXHeaderExtension: { FBXVersion: 7400 }
Objects: {
    Geometry: 1, "Geometry::Triangle", "Mesh" {
        Vertices: *9 { a: 0,0,0,1,0,0,0,1,0 }
        PolygonVertexIndex: *3 { a: 0,1,-3 }
    }
    Model: 2, "Model::Triangle", "Mesh" {}
    Material: 3, "Material::Paint", "" {}
    Texture: 4, "Texture::Color", "" {
        RelativeFilename: "textures/color.png"
        FileName: "D:/OtherProject/color.png"
    }
}
Connections: {
    C: "OO",1,2
    C: "OO",3,2
    C: "OP",4,3,"DiffuseColor"
}
"#,
    );
    block_on(async {
        let path = package.join(CATALOG);
        let mut catalog = Catalog::create_with_kind(
            &path,
            "Design",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        let outcomes = catalog.add(&[fixture.0.join("mesh.fbx")]).await.unwrap();
        let [assetcraft::Added::Imported(asset)] = outcomes.as_slice() else {
            panic!("{outcomes:?}");
        };
        assert_eq!(
            fs::read(
                materialized(&mut catalog, asset.id, &fixture.0.join("preview"))
                    .await
                    .parent()
                    .unwrap()
                    .join("textures/color.png")
            )
            .unwrap(),
            PNG
        );
    });
}

#[test]
fn managed_after_effects_copies_relative_footage_and_preserves_unresolved_links() {
    let fixture = Fixture::new();
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    fs::create_dir(fixture.0.join("media")).unwrap();
    fixture.write("media/plate.png", PNG);
    let mut footage = [0; 64];
    footage[22..26].copy_from_slice(b"png!");
    footage[30..34].copy_from_slice(&1u32.to_be_bytes());
    footage[34..38].copy_from_slice(&1u32.to_be_bytes());
    let hex = footage
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    for (name, source) in [
        ("relative.aepx", "media/plate.png"),
        ("absolute.aepx", "C:/media/plate.png"),
    ] {
        let project = format!(
            r#"<AfterEffectsProject><Fold><Item><idta bdata="0007"/><Pin><sspc bdata="{hex}"/><opti bdata="00000000"/><Als2><fileReference fullpath="{source}" target_is_folder="false"/></Als2></Pin></Item></Fold></AfterEffectsProject>"#
        );
        fixture.write(name, project.as_bytes());
    }
    block_on(async {
        let path = package.join(CATALOG);
        let mut catalog = Catalog::create(&path, "Design").await.unwrap();
        let sources = [
            fixture.0.join("relative.aepx"),
            fixture.0.join("absolute.aepx"),
        ];
        let (_, linked) = catalog
            .add_to_category_tracking_originals(&sources, None)
            .await
            .unwrap();
        assert!(
            linked
                .into_warnings()
                .iter()
                .any(|message| message.contains("C:/media/plate.png"))
        );

        let originals = catalog
            .convert_to_managed_tracking_originals()
            .await
            .unwrap();
        let warnings = originals.trash_verified(&path, |source, _verified| {
            assert_ne!(source, sources[1]);
            Ok(())
        });
        assert!(
            warnings
                .iter()
                .any(|message| message.contains("C:/media/plate.png")
                    && message.contains("Original kept"))
        );
        let assets = catalog.find("").await.unwrap();
        let portable = assets
            .iter()
            .find(|asset| asset.display_name == "relative.aepx")
            .unwrap();
        let unresolved = assets
            .iter()
            .find(|asset| asset.display_name == "absolute.aepx")
            .unwrap();
        assert_eq!(
            fs::read(
                materialized(&mut catalog, portable.id, &fixture.0.join("preview"))
                    .await
                    .parent()
                    .unwrap()
                    .join("media/plate.png")
            )
            .unwrap(),
            PNG
        );
        assert_eq!(
            fs::read(&unresolved.path).unwrap(),
            fs::read(&sources[1]).unwrap()
        );
        assert!(
            catalog
                .managed_asset_files(unresolved.id)
                .await
                .unwrap()
                .iter()
                .any(|file| {
                    file.digest.is_none() && file.relative_path == Path::new("C:/media/plate.png")
                })
        );
        let destination = fixture.0.join("materialized");
        assert!(
            catalog
                .materialize_managed_asset(unresolved.id, &destination)
                .await
                .is_err()
        );
        assert!(!destination.exists());
    });
}

#[test]
fn managed_content_shares_bytes_and_keeps_models_pinned_to_the_imported_version() {
    let fixture = Fixture::new();
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    let path = package.join(CATALOG);
    fixture.write("texture.png", PNG);
    let source =
        br#"{"asset":{"version":"2.0"},"images":[{"uri":"texture.png"},{"uri":"missing.png"}]}"#;
    fixture.write("one.gltf", source);
    fixture.write("two.gltf", source);

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &path,
            "Design",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        let outcomes = catalog
            .add(&[
                fixture.0.join("one.gltf"),
                fixture.0.join("two.gltf"),
                fixture.0.join("texture.png"),
            ])
            .await
            .unwrap();
        let [
            assetcraft::Added::Imported(one),
            assetcraft::Added::Imported(two),
            assetcraft::Added::Imported(texture),
        ] = outcomes.as_slice()
        else {
            panic!("{outcomes:?}");
        };
        let texture_digest = texture.sha256_at_import;
        assert_eq!(catalog.managed_asset_files(one.id).await.unwrap().len(), 3);
        assert!(catalog.managed_asset_files(one.id).await.unwrap().into_iter()
            .any(|file| file.relative_path == Path::new("missing.png") && file.digest.is_none()));

        let count = |root: &Path| {
            fs::read_dir(root.join("content/sha256"))
                .unwrap()
                .map(|shard| fs::read_dir(shard.unwrap().path()).unwrap().count())
                .sum::<usize>()
        };
        assert_eq!(count(&package), 2);
        fs::write(fixture.0.join("texture.png"), JPEG).unwrap();
        let texture_update = catalog.add(&[fixture.0.join("texture.png")]).await.unwrap();
        let [assetcraft::Added::Imported(update)] = texture_update.as_slice() else {
            panic!("{texture_update:?}");
        };
        assert_ne!(update.sha256_at_import, texture_digest);
        assert_eq!(count(&package), 3);
        catalog.set_trashed(two.id, true).await.unwrap();
        catalog.close().await.unwrap();

        let mut catalog = Catalog::open(&path).await.unwrap();
        assert_eq!(
            catalog
                .managed_dependents(texture_digest)
                .await
                .unwrap()
                .into_iter()
                .map(|dependent| (dependent.id, dependent.trashed))
                .collect::<std::collections::BTreeSet<_>>(),
            [(one.id, false), (two.id, true)].into_iter().collect()
        );
        assert!(
            catalog
                .managed_dependents(update.sha256_at_import)
                .await
                .unwrap()
                .is_empty()
        );
        let preview = fixture.0.join("partial-preview");
        catalog
            .materialize_managed_preview(one.id, &preview)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(preview.join("texture.png")).unwrap(), PNG);
        assert!(!preview.join("missing.png").exists());
        let destination = fixture.0.join("incomplete");
        let error = catalog
            .materialize_managed_asset(one.id, &destination)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("missing.png"), "{error}");
        assert!(!destination.exists());
    });
}

#[test]
fn managed_materialization_rebuilds_the_pinned_layout_without_overwriting() {
    let fixture = Fixture::new();
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    let path = package.join(CATALOG);
    let source = br#"{"asset":{"version":"2.0"},"images":[{"uri":"textures/color.png"}]}"#;
    fs::create_dir(fixture.0.join("textures")).unwrap();
    fixture.write("textures/color.png", PNG);
    fixture.write("model.gltf", source);

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &path,
            "Design",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        catalog.add(&[fixture.0.join("model.gltf")]).await.unwrap();
        let asset = catalog.find("").await.unwrap().remove(0);
        assert!(asset.managed_compound);
        let companion = fixture.0.join("textures/color.png");
        fs::write(&companion, JPEG).unwrap();
        assert!(!package.join("originals").exists());

        let destination = fixture.0.join("portable");
        let primary = catalog
            .materialize_managed_asset(asset.id, &destination)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(&primary).unwrap(), source);
        assert_eq!(
            fs::read(destination.join("textures/color.png")).unwrap(),
            PNG
        );
        assert!(
            catalog
                .materialize_managed_asset(asset.id, &destination)
                .await
                .is_err()
        );
        assert_eq!(fs::read(primary).unwrap(), source);
        assert_eq!(fs::read(companion).unwrap(), JPEG);
    });
}

#[test]
fn version_fourteen_managed_package_stays_readable_without_resource_bindings() {
    let fixture = Fixture::new();
    let package = fixture.0.join("Old.assetcraft");
    fs::create_dir(&package).unwrap();
    let path = package.join(CATALOG);
    fixture.write("asset.png", PNG);

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &path,
            "Old",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        catalog.add(&[fixture.0.join("asset.png")]).await.unwrap();
        let original = catalog.find("").await.unwrap().remove(0);
        catalog.close().await.unwrap();

        let mut db = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
        let legacy_path = write_legacy_managed_original(&mut db, &package, &original).await;
        sqlx::raw_sql(
            "DROP TABLE managed_bundle_cleanup; DROP TABLE library_format; DROP TABLE managed_asset_file; DROP TABLE managed_content; PRAGMA user_version = 14;",
        )
        .execute(&mut db)
        .await
        .unwrap();
        db.close().await.unwrap();

        let mut catalog = Catalog::open(&path).await.unwrap();
        let asset = catalog.find("").await.unwrap().remove(0);
        assert_eq!(
            asset,
            assetcraft::Asset {
                path: legacy_path,
                ..original
            }
        );
        assert_eq!(fs::read(asset.path).unwrap(), PNG);
        assert!(
            catalog
                .managed_asset_files(asset.id)
                .await
                .unwrap()
                .is_empty()
        );
    });
}

async fn write_legacy_managed_original(
    db: &mut SqliteConnection,
    package: &Path,
    asset: &assetcraft::Asset,
) -> PathBuf {
    let id = asset.id.simple().to_string();
    let relative = format!("originals/{}/{id}.png", &id[..2]);
    let path = package.join(&relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::copy(&asset.path, &path).unwrap();
    sqlx::query("UPDATE asset SET path = ? WHERE id = ?")
        .bind(relative.as_bytes())
        .bind(asset.id.as_bytes().as_slice())
        .execute(db)
        .await
        .unwrap();
    path
}

#[test]
fn linked_and_managed_library_formats_upgrade_to_one_and_reject_future_layouts() {
    let fixture = Fixture::new();
    fixture.write("logo.png", PNG);
    let source = fixture.0.join("logo.png");
    block_on(async {
        for kind in [
            assetcraft::LibraryKind::Linked,
            assetcraft::LibraryKind::Managed,
        ] {
            let folder = fixture.0.join(format!("{}.assetcraft", kind.as_str()));
            fs::create_dir(&folder).unwrap();
            let path = folder.join(CATALOG);
            let mut catalog = Catalog::create_with_kind(
                &path,
                "Fixture",
                &assetcraft::Appearance::default(),
                kind,
            )
            .await
            .unwrap();
            assert_eq!(
                catalog.library_format_version(),
                if kind == assetcraft::LibraryKind::Managed {
                    2
                } else {
                    1
                }
            );
            catalog.add(std::slice::from_ref(&source)).await.unwrap();
            let assets = catalog.find("").await.unwrap();
            catalog.close().await.unwrap();

            let options = SqliteConnectOptions::new().filename(&path);
            let mut db = SqliteConnection::connect_with(&options).await.unwrap();
            sqlx::raw_sql("DROP TABLE managed_bundle_cleanup; DROP TABLE library_format; PRAGMA user_version = 16")
                .execute(&mut db)
                .await
                .unwrap();
            db.close().await.unwrap();

            let mut catalog = Catalog::open(&path).await.unwrap();
            assert_eq!(catalog.library_format_version(), 1);
            assert_eq!(catalog.library().kind, kind);
            assert_eq!(catalog.find("").await.unwrap(), assets);
            assert_eq!(fs::read(&assets[0].path).unwrap(), PNG);
            catalog.close().await.unwrap();

            let mut db = SqliteConnection::connect_with(&options).await.unwrap();
            sqlx::query("UPDATE library_format SET version = 3")
                .execute(&mut db)
                .await
                .unwrap();
            db.close().await.unwrap();
            let before = fs::read(&path).unwrap();
            assert!(matches!(
                Catalog::open(&path).await,
                Err(assetcraft::Error::UnsupportedLibraryFormat(3))
            ));
            assert_eq!(fs::read(&path).unwrap(), before);
            assert_eq!(fs::read(&assets[0].path).unwrap(), PNG);
        }
    });
}

#[test]
fn compact_managed_preserves_modified_copies_and_reopens_verified_assets() {
    let fixture = Fixture::new();
    fixture.write("verified.png", PNG);
    let mut second_image = PNG.to_vec();
    second_image.extend_from_slice(b"another version");
    fixture.write("changed.png", &second_image);
    let folder = fixture.0.join("Library.assetcraft");
    fs::create_dir(&folder).unwrap();
    let path = folder.join(CATALOG);

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &path,
            "Fixture",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        catalog
            .add(&[
                fixture.0.join("verified.png"),
                fixture.0.join("changed.png"),
            ])
            .await
            .unwrap();
        let verified = catalog.find("verified").await.unwrap().remove(0);
        let changed = catalog.find("changed").await.unwrap().remove(0);
        catalog.set_trashed(verified.id, true).await.unwrap();
        catalog.close().await.unwrap();

        let mut db = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
        let verified_copy = write_legacy_managed_original(&mut db, &folder, &verified).await;
        let changed_copy = write_legacy_managed_original(&mut db, &folder, &changed).await;
        sqlx::raw_sql("DROP TABLE managed_bundle_cleanup; DROP TABLE library_format; PRAGMA user_version = 15")
            .execute(&mut db)
            .await
            .unwrap();
        db.close().await.unwrap();
        fs::write(&changed_copy, JPEG).unwrap();

        let mut catalog = Catalog::open(&path).await.unwrap();
        assert_eq!(catalog.library_format_version(), 1);
        let result = catalog.compact_managed().await.unwrap();
        assert_eq!(result.removed_copies, 1);
        assert_eq!(result.removed_bytes, PNG.len() as u64);
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(catalog.library_format_version(), 1);
        assert!(!verified_copy.exists());
        assert_eq!(fs::read(&changed_copy).unwrap(), JPEG);
        assert_eq!(fs::read(&changed.path).unwrap(), second_image);
        catalog.close().await.unwrap();
        assert!(Catalog::needs_upgrade(&path).await.unwrap());

        let mut catalog = Catalog::open(&path).await.unwrap();
        assert_eq!(catalog.compact_managed().await.unwrap().removed_copies, 0);
        assert_eq!(catalog.find("changed").await.unwrap()[0].path, changed_copy);
        catalog.set_trashed(verified.id, false).await.unwrap();
        assert_eq!(
            catalog.find("verified").await.unwrap().as_slice(),
            std::slice::from_ref(&verified)
        );
        assert_eq!(fs::read(&verified.path).unwrap(), PNG);
    });
}

async fn materialized(catalog: &mut Catalog, id: Uuid, destination: &Path) -> PathBuf {
    catalog
        .materialize_managed_asset(id, destination)
        .await
        .unwrap()
        .unwrap()
}

#[test]
fn managed_bundle_migration_removes_verified_legacy_layout_and_reopens_a_preview() {
    let fixture = Fixture::new();
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    let path = package.join(CATALOG);
    fixture.write("texture.png", PNG);
    let primary =
        br#"{"asset":{"version":"2.0"},"images":[{"uri":"texture.png"},{"uri":"missing.png"}]}"#;
    fixture.write("model.gltf", primary);

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &path,
            "Design",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        catalog.add(&[fixture.0.join("model.gltf")]).await.unwrap();
        let asset = catalog.find("").await.unwrap().remove(0);
        let id = asset.id.simple().to_string();
        let legacy = format!("originals/{}/{id}-abcdefghijkl", &id[..2]);
        let old_bundle = package.join(&legacy);
        fs::create_dir_all(old_bundle.parent().unwrap()).unwrap();
        catalog
            .materialize_managed_preview(asset.id, &old_bundle)
            .await
            .unwrap()
            .unwrap();
        catalog.close().await.unwrap();

        let mut db = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
        sqlx::query("UPDATE asset SET path = ? WHERE id = ?")
            .bind(format!("{legacy}/{id}.gltf").into_bytes())
            .bind(asset.id.as_bytes().as_slice())
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::raw_sql("UPDATE library_format SET version = 1; DROP TABLE managed_bundle_cleanup; PRAGMA user_version = 17")
            .execute(&mut db).await.unwrap();
        db.close().await.unwrap();

        let mut catalog = Catalog::open(&path).await.unwrap();
        assert_eq!(catalog.library_format_version(), 1);
        assert!(old_bundle.is_dir());
        let migrated = catalog.compact_managed().await.unwrap();
        assert_eq!(migrated.removed_copies, 2);
        assert!(migrated.warnings.is_empty(), "{:?}", migrated.warnings);
        assert!(!package.join("originals").exists());
        catalog.close().await.unwrap();

        let mut reopened = Catalog::open(&path).await.unwrap();
        assert_eq!(reopened.library_format_version(), 2);
        assert_eq!(
            reopened.find("").await.unwrap().as_slice(),
            std::slice::from_ref(&asset)
        );
        let preview = fixture.0.join("preview");
        let copy = reopened
            .materialize_managed_preview(asset.id, &preview)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(copy).unwrap(), primary);
        assert_eq!(fs::read(preview.join("texture.png")).unwrap(), PNG);
        assert!(!preview.join("missing.png").exists());
        assert_eq!(reopened.compact_managed().await.unwrap().removed_copies, 0);
    });
}

#[test]
fn compact_managed_garbage_collects_unreferenced_content_blobs_after_empty_trash() {
    let fixture = Fixture::new();
    fixture.write("sample.png", PNG);
    let source = fixture.0.join("sample.png");
    let package = fixture.0.join("GC.assetcraft");
    fs::create_dir(&package).unwrap();
    let path = package.join(CATALOG);

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &path,
            "GC",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        let outcomes = catalog.add(std::slice::from_ref(&source)).await.unwrap();
        let assetcraft::Added::Imported(asset) = &outcomes[0] else {
            panic!("expected imported asset");
        };
        let blob_path = asset.path.clone();
        assert!(blob_path.is_file());

        catalog.set_trashed(asset.id, true).await.unwrap();
        let emptied = catalog
            .empty_trash(|_| panic!("content blobs should not go to system trash"))
            .await
            .unwrap();
        assert_eq!(emptied.removed, 1);

        let compacted = catalog.compact_managed().await.unwrap();
        assert_eq!(compacted.removed_copies, 1);
        assert!(compacted.removed_bytes > 0);
        assert!(!blob_path.exists());
        catalog.close().await.unwrap();
    });
}

#[test]
fn usda_single_quoted_strings_with_hash_and_at_do_not_break_resource_discovery() {
    let fixture = Fixture::new();
    fixture.write("tex.png", PNG);
    let usda = concat!(
        "#usda 1.0\n",
        "def Scope \"Meta\" {\n",
        "    string note = 'contact user@example.com # not a comment'\n",
        "    string block = '''multi # line @ not an asset'''\n",
        "    asset tex = @tex.png@\n",
        "}\n",
    );
    fixture.write("scene.usda", usda.as_bytes());
    let source = fixture.0.join("scene.usda");
    let package = fixture.0.join("Usd.assetcraft");
    fs::create_dir(&package).unwrap();
    let catalog_path = package.join(CATALOG);

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &catalog_path,
            "Usd",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        let outcomes = catalog.add(std::slice::from_ref(&source)).await.unwrap();
        let assetcraft::Added::Imported(asset) = &outcomes[0] else {
            panic!("expected imported usda asset, got: {outcomes:?}");
        };
        let files = catalog.managed_asset_files(asset.id).await.unwrap();
        assert!(
            files
                .iter()
                .any(|f| f.relative_path == Path::new("tex.png") && f.digest.is_some()),
            "expected tex.png to be discovered, got: {files:?}"
        );
        catalog.close().await.unwrap();
    });
}

#[test]
fn nested_svg_css_parent_dir_inside_asset_root_is_resolved() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.0.join("images")).unwrap();
    fs::create_dir_all(fixture.0.join("styles")).unwrap();
    fixture.write("images/bg.png", PNG);
    fixture.write("images/nested.png", PNG);
    fixture.write(
        "styles/theme.css",
        b"body { background: url('../images/bg.png'); }",
    );
    fixture.write("styles/main.css", br#"@import /* theme */ "theme.css";"#);
    fixture.write(
        "graphic.svg",
        b"<?xml-stylesheet type=\"text/css\" href=\"styles/main.css\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1\" height=\"1\"><g xml:base=\"images/\"><image href=\"nested.png\"/></g></svg>\n",
    );
    let source = fixture.0.join("graphic.svg");
    let package = fixture.0.join("Svg.assetcraft");
    fs::create_dir(&package).unwrap();
    let catalog_path = package.join(CATALOG);

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &catalog_path,
            "Svg",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        let outcomes = catalog.add(std::slice::from_ref(&source)).await.unwrap();
        let assetcraft::Added::Imported(asset) = &outcomes[0] else {
            panic!("expected imported svg asset, got: {outcomes:?}");
        };
        let files = catalog.managed_asset_files(asset.id).await.unwrap();
        assert!(
            files
                .iter()
                .any(|f| f.relative_path == Path::new("images/bg.png") && f.digest.is_some()),
            "expected images/bg.png to be discovered via ../ from styles/main.css, got: {files:?}"
        );
        assert!(
            files
                .iter()
                .any(|file| file.relative_path == Path::new("images/nested.png")
                    && file.digest.is_some())
        );
        catalog.close().await.unwrap();
    });
}

#[test]
fn materialize_managed_preview_at_reads_without_mutating_and_prunes_stale_conversion_markers() {
    let fixture = Fixture::new();
    fixture.write("pic.png", PNG);
    let source = fixture.0.join("pic.png");
    let package = fixture.0.join("Preview.assetcraft");
    fs::create_dir(&package).unwrap();
    let catalog_path = package.join(CATALOG);

    block_on(async {
        let mut catalog = Catalog::create_with_kind(
            &catalog_path,
            "Preview",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap();
        let outcomes = catalog.add(std::slice::from_ref(&source)).await.unwrap();
        let assetcraft::Added::Imported(asset) = &outcomes[0] else {
            panic!("expected imported png");
        };
        let shard = package.join("originals").join("aa");
        fs::create_dir_all(&shard).unwrap();
        let stale_marker = shard.join("deadbeef.png.conversion-sha256");
        fs::write(&stale_marker, [0u8; 32]).unwrap();
        catalog.compact_managed().await.unwrap();
        assert!(!stale_marker.exists());
        assert!(!package.join("originals").exists());
        catalog.close().await.unwrap();

        let dest = fixture.0.join("preview_out");
        let materialized = Catalog::materialize_managed_preview_at(&catalog_path, asset.id, &dest)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(materialized).unwrap(), PNG);
    });
}
