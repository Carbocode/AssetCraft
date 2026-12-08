#![allow(unused_imports)]

mod eagle_import;
mod extensions;
mod phase4;
mod provenance;
mod timed_comments;
mod watch_folders;

use assetcraft::{AssetView, Catalog, Format};
use craft::image_codecs::{self, ChannelLayout, EncodeOptions, Image};
use futures_executor::block_on;
use sha2::{Digest, Sha256};
use sqlx::Connection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use std::ffi::{OsStr, OsString};
use std::fs;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStringExt;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;

const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3a, 0x7e, 0x9b,
    0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x70, 0x03, 0x00, 0x00,
    0x48, 0x00, 0x47, 0xe6, 0xdf, 0xdc, 0x2f, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

const JPEG: &[u8] = &[
    0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
    0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06, 0x05, 0x08,
    0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0a, 0x0c, 0x14, 0x0d, 0x0c, 0x0b, 0x0b, 0x0c, 0x19, 0x12,
    0x13, 0x0f, 0x14, 0x1d, 0x1a, 0x1f, 0x1e, 0x1d, 0x1a, 0x1c, 0x1c, 0x20, 0x24, 0x2e, 0x27, 0x20,
    0x22, 0x2c, 0x23, 0x1c, 0x1c, 0x28, 0x37, 0x29, 0x2c, 0x30, 0x31, 0x34, 0x34, 0x34, 0x1f, 0x27,
    0x39, 0x3d, 0x38, 0x32, 0x3c, 0x2e, 0x33, 0x34, 0x32, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x01,
    0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xff, 0xc4, 0x00, 0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0xff, 0xc4, 0x00, 0x14,
    0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00, 0x0a, 0xff, 0xd9,
];

const CATALOG: &str = "catalog.sqlite";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("assetcraft-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_assetcraft-cli"));
        command.current_dir(&self.0);
        command
    }

    fn run<I, S>(&self, args: I) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command().args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        stdout(self.run(args))
    }

    fn create(&self) -> String {
        self.ok(&["create", CATALOG, "Fixture library"])
    }

    fn write(&self, path: impl AsRef<Path>, bytes: &[u8]) {
        fs::write(self.0.join(path), bytes).unwrap();
    }

    async fn execute_sql(&self, sql: &'static str) {
        let options = SqliteConnectOptions::new().filename(self.0.join(CATALOG));
        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::raw_sql(sql).execute(&mut connection).await.unwrap();
        connection.close().await.unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stdout(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn relinking_a_moved_folder_preserves_metadata_and_only_applies_verified_files() {
    use assetcraft::MetadataEdit;

    let fixture = Fixture::new();
    fixture.create();
    let source = fixture.0.join("originals");
    fs::create_dir_all(source.join("nested")).unwrap();
    let image = source.join("nested/image.png");
    let other = source.join("other.png");
    fs::write(&image, PNG).unwrap();
    fs::write(&other, PNG).unwrap();
    let source = source.canonicalize().unwrap();
    let destination = fixture.0.join("moved");
    let path = fixture.0.join(CATALOG);
    block_on(async {
        let mut catalog = Catalog::open(&path).await.unwrap();
        let category = catalog.create_category(None, "References").await.unwrap();
        catalog
            .add_to_category(&[image, other], Some(category))
            .await
            .unwrap();
        let before = catalog.find("").await.unwrap();
        let nested = catalog.find("image.png").await.unwrap().remove(0);
        catalog
            .edit_metadata(&[nested.id], &MetadataEdit::Notes("Keep this note".into()))
            .await
            .unwrap();
        catalog.create_tag("Review").await.unwrap();
        catalog
            .edit_metadata(
                &[nested.id],
                &MetadataEdit::Tags {
                    add: vec!["Review".into()],
                    remove: Vec::new(),
                },
            )
            .await
            .unwrap();

        fs::rename(&source, &destination).unwrap();
        #[cfg(unix)]
        {
            fs::create_dir(&source).unwrap();
            let alias = fixture.0.join("originals-alias");
            std::os::unix::fs::symlink(&source, &alias).unwrap();
            let plan = catalog.plan_relink(&alias, &destination).await.unwrap();
            assert_eq!(plan.verified_count(), before.len());
            assert!(plan.issues().is_empty());
            fs::remove_dir(&source).unwrap();
        }
        let stale = catalog.plan_relink(&source, &destination).await.unwrap();
        assert!(stale.issues().is_empty());
        fs::write(destination.join("other.png"), JPEG).unwrap();
        assert!(catalog.apply_relink(stale).await.is_err());
        assert_eq!(catalog.find("").await.unwrap(), before);

        let partial = catalog.plan_relink(&source, &destination).await.unwrap();
        assert_eq!(partial.verified_count(), 1);
        assert_eq!(partial.issues().len(), 1);
        assert_eq!(partial.issues()[0].relative_path, Path::new("other.png"));
        assert_eq!(catalog.find("").await.unwrap(), before);
        assert_eq!(catalog.apply_relink(partial).await.unwrap(), 1);
        catalog.close().await.unwrap();

        let mut catalog = Catalog::open(&path).await.unwrap();
        let relinked = catalog
            .find_filtered(AssetView::Category(category), "", Some("Review"), true)
            .await
            .unwrap()
            .remove(0)
            .0;
        assert_eq!(relinked.id, nested.id);
        assert_eq!(
            relinked.path,
            destination.join("nested/image.png").canonicalize().unwrap()
        );
        assert_eq!(
            catalog.organization().await.unwrap().assets[&nested.id].notes,
            "Keep this note"
        );
        let remaining = catalog.find("other.png").await.unwrap().remove(0);
        assert_eq!(remaining.path, source.join("other.png"));
        fs::write(destination.join("other.png"), PNG).unwrap();
        let retry = catalog.plan_relink(&source, &destination).await.unwrap();
        assert!(retry.issues().is_empty());
        assert_eq!(catalog.apply_relink(retry).await.unwrap(), 1);
    });
}

#[test]
fn a_version_thirteen_catalog_becomes_linked_when_reopened() {
    let fixture = Fixture::new();
    fixture.create();
    fixture.write("logo.png", PNG);
    fixture.ok(&["add", CATALOG, "logo.png"]);
    block_on(async {
        fixture
            .execute_sql("ALTER TABLE library DROP COLUMN kind; DROP TABLE managed_bundle_cleanup; DROP TABLE library_format; DROP TABLE managed_asset_file; DROP TABLE managed_content; PRAGMA user_version = 13")
            .await;
        let path = fixture.0.join(CATALOG);
        Catalog::validate_for_trash(&path).await.unwrap();
        let mut db = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut db)
            .await
            .unwrap();
        assert_eq!(version, 13);
        db.close().await.unwrap();
        let mut catalog = Catalog::open(&path).await.unwrap();
        assert_eq!(catalog.library().kind, assetcraft::LibraryKind::Linked);
        let assets = catalog.find("logo").await.unwrap();
        assert_eq!(assets[0].path, fixture.0.join("logo.png"));
        catalog.close().await.unwrap();
    });
}

#[test]
fn a_failed_catalog_migration_preserves_the_previous_version() {
    let fixture = Fixture::new();
    fixture.create();
    block_on(async {
        fixture.execute_sql(
            "ALTER TABLE library DROP COLUMN kind; DELETE FROM library; DROP TABLE managed_bundle_cleanup; DROP TABLE library_format; DROP TABLE managed_asset_file; DROP TABLE managed_content; PRAGMA user_version = 13",
        ).await;
        let path = fixture.0.join(CATALOG);
        assert!(matches!(
            Catalog::open(&path).await,
            Err(assetcraft::Error::InvalidRecord("library"))
        ));
        let mut connection =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
                .await
                .unwrap();
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&mut connection)
            .await
            .unwrap();
        assert_eq!(version, 13);
    });
}

#[test]
fn a_standalone_linked_catalog_can_be_converted_into_a_separate_package() {
    let fixture = Fixture::new();
    fixture.create();
    fixture.write("logo.png", PNG);
    fixture.ok(&["add", CATALOG, "logo.png"]);
    let stage = fixture.0.join("Staged.assetcraft");
    fs::create_dir(&stage).unwrap();

    block_on(async {
        let mut source = Catalog::open(&fixture.0.join(CATALOG)).await.unwrap();
        source
            .stage_managed_copy(&stage.join(CATALOG))
            .await
            .unwrap();
        let mut converted = Catalog::open(&stage.join(CATALOG)).await.unwrap();
        assert_eq!(source.library().kind, assetcraft::LibraryKind::Linked);
        assert_eq!(converted.library().kind, assetcraft::LibraryKind::Managed);
        assert_eq!(source.library().id, converted.library().id);
        let before = source.find("logo").await.unwrap().remove(0);
        let after = converted.find("logo").await.unwrap().remove(0);
        assert_eq!(before.id, after.id);
        assert_eq!(before.path, fixture.0.join("logo.png"));
        assert!(after.path.starts_with(&stage));
        assert_eq!(fs::read(after.path).unwrap(), PNG);
    });
}

#[test]
fn emptying_linked_trash_removes_only_trashed_references() {
    let fixture = Fixture::new();
    fixture.create();
    fixture.write("keep.png", PNG);
    fixture.write("purge.png", PNG);
    fixture.ok(&["add", CATALOG, "keep.png", "purge.png"]);

    block_on(async {
        let path = fixture.0.join(CATALOG);
        let mut catalog = Catalog::open(&path).await.unwrap();
        let asset = catalog.find("purge").await.unwrap().remove(0);
        catalog.set_trashed(asset.id, true).await.unwrap();
        let outcome = catalog
            .empty_trash(|_| panic!("linked files must stay in place"))
            .await
            .unwrap();
        assert_eq!(outcome.removed, 1);
        assert!(outcome.failures.is_empty());
        catalog.close().await.unwrap();

        let mut catalog = Catalog::open(&path).await.unwrap();
        assert!(
            catalog
                .find_in(AssetView::Trash, "")
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(catalog.find("").await.unwrap()[0].display_name, "keep.png");
        assert_eq!(fs::read(fixture.0.join("purge.png")).unwrap(), PNG);
        assert_eq!(fs::read(fixture.0.join("keep.png")).unwrap(), PNG);
    });
}

#[test]
fn standalone_conversion_does_not_replace_an_existing_destination_catalog() {
    let fixture = Fixture::new();
    fixture.create();
    fixture.write("logo.png", PNG);
    fixture.ok(&["add", CATALOG, "logo.png"]);
    let stage = fixture.0.join("Existing.assetcraft");
    fs::create_dir(&stage).unwrap();
    let destination = stage.join(CATALOG);

    block_on(async {
        let existing = Catalog::create(&destination, "Existing").await.unwrap();
        let existing_id = existing.library().id;
        existing.close().await.unwrap();
        let bytes = fs::read(&destination).unwrap();

        let mut source = Catalog::open(&fixture.0.join(CATALOG)).await.unwrap();
        assert!(source.stage_managed_copy(&destination).await.is_err());
        assert_eq!(fs::read(&destination).unwrap(), bytes);
        let existing = Catalog::open(&destination).await.unwrap();
        assert_eq!(existing.library().id, existing_id);
        assert_eq!(source.library().kind, assetcraft::LibraryKind::Linked);
        assert_eq!(
            source.find("").await.unwrap()[0].path,
            fixture.0.join("logo.png")
        );
    });
}

#[test]
fn library_and_referenced_images_survive_separate_cli_invocations() {
    let fixture = Fixture::new();
    let created = fixture.create();
    fixture.write("icon%.png", PNG);
    fixture.write("iconX.png", JPEG);
    let added = fixture.ok(&["add", CATALOG, "icon%.png", "iconX.png"]);
    let ids: Vec<_> = added
        .lines()
        .map(|line| line.split('\t').nth(1).unwrap())
        .collect();

    let literal = fixture.ok(&["find", CATALOG, "icon%"]);
    assert!(literal.starts_with(ids[0]));
    assert_eq!(literal.lines().count(), 1);
    assert!(fixture.ok(&["find", CATALOG, "Icon%"]).is_empty());
    assert!(
        fixture
            .ok(&["find", CATALOG, ""])
            .contains("\tjpeg\tavailable\t")
    );
    assert_eq!(fs::read(fixture.0.join("icon%.png")).unwrap(), PNG);
    assert_eq!(fs::read(fixture.0.join("iconX.png")).unwrap(), JPEG);

    block_on(async {
        let mut catalog = Catalog::open(&fixture.0.join(CATALOG)).await.unwrap();
        assert!(created.contains(&catalog.library().id.to_string()));
        assert_eq!(catalog.library().name, "Fixture library");
        let assets = catalog.find("icon").await.unwrap();
        assert_eq!(assets[0].id.to_string(), ids[0]);
        assert_eq!(assets[1].id.to_string(), ids[1]);
        assert_eq!(assets[0].path, fixture.0.join("icon%.png"));
        assert_eq!(assets[1].path, fixture.0.join("iconX.png"));
        assert_eq!(
            assets[0].sha256_at_import,
            <[u8; 32]>::from(Sha256::digest(PNG))
        );
        assert_eq!(
            assets[1].sha256_at_import,
            <[u8; 32]>::from(Sha256::digest(JPEG))
        );
        catalog.close().await.unwrap();
    });
}

#[test]
fn document_assets_reopen_with_their_detected_formats_and_original_hashes() {
    use craft::zip::{Compression, Writer};
    let fixture = Fixture::new();
    fixture.create();
    fixture.write("previous.png", PNG);
    fixture.ok(&["add", CATALOG, "previous.png"]);
    // Version 9 uses the same table and allowed only raster formats in the application.
    block_on(fixture.execute_sql("ALTER TABLE library DROP COLUMN kind; DROP TABLE managed_bundle_cleanup; DROP TABLE library_format; DROP TABLE managed_asset_file; DROP TABLE managed_content; PRAGMA user_version = 9"));
    let mut ora = Writer::new();
    ora.add("mimetype", b"image/openraster", Compression::Stored)
        .unwrap();
    ora.add("mergedimage.png", PNG, Compression::Stored)
        .unwrap();
    let ora = ora.finish().unwrap();
    let mut photo = Writer::new();
    photo
        .add(
            "manifest.json",
            br#"{"format_version":1,"document":{}}"#,
            Compression::Deflated,
        )
        .unwrap();
    // Leave the central directory outside the import prefix to exercise seekable detection.
    photo.add("thumb.png", PNG, Compression::Stored).unwrap();
    photo
        .add("blobs/test.zst", &[17; 8192], Compression::Stored)
        .unwrap();
    let photo = photo.finish().unwrap();
    let entries: &[(&str, Format, &[u8])] = &[
        ("vector.png", Format::Svg, br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10"/></svg>"#),
        ("page.dat", Format::Pdf, b"%PDF-1.7\n%%EOF\n"),
        ("print.dat", Format::Eps, b"%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 2 1\n%%BeginPreview: 2 1 1 1\n% 80\n%%EndPreview\n%%EOF\n"),
        ("camera.cr2", Format::Raw, b"II*\0\x10\0\0\0CR\x02\0\0\0\0\0"),
        ("art.ora", Format::Ora, &ora),
        ("art.pcraft", Format::Pcraft, &photo),
        ("art.drawcraft", Format::VectorCraft, br#"{"format":"drawcraft","version":2}"#),
    ];
    let mut args = vec!["add", CATALOG];
    for &(name, _, bytes) in entries {
        fixture.write(name, bytes);
        args.push(name);
    }
    fixture.ok(&args);
    block_on(async {
        let mut catalog = Catalog::open(&fixture.0.join(CATALOG)).await.unwrap();
        let assets = catalog.find("").await.unwrap();
        assert_eq!(assets.len(), entries.len() + 1);
        assert!(
            assets
                .iter()
                .any(|asset| asset.display_name == "previous.png" && asset.format == Format::Png)
        );
        for &(name, format, bytes) in entries {
            let entry = assets
                .iter()
                .find(|asset| asset.display_name == name)
                .unwrap();
            assert_eq!(entry.format, format);
            assert_eq!(
                entry.sha256_at_import,
                <[u8; 32]>::from(Sha256::digest(bytes))
            );
        }
        catalog.close().await.unwrap();
    });
    fixture.write("renamed.pcraft", b"This is not a bundle");
    assert!(
        !fixture
            .run(["add", CATALOG, "renamed.pcraft"])
            .status
            .success()
    );
}

#[test]
fn duplicate_locations_and_partial_failures_have_distinct_outcomes() {
    let fixture = Fixture::new();
    fixture.create();
    fixture.write("same.png", PNG);
    fixture.write("forged.png", b"not an image");
    fs::create_dir(fixture.0.join("other")).unwrap();
    fixture.write("other/same.png", PNG);

    let output = fixture.run([
        "add",
        CATALOG,
        "same.png",
        "./same.png",
        "forged.png",
        "other/same.png",
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("forged.png"));
    let added = String::from_utf8(output.stdout).unwrap();
    let mut lines = added.lines().map(|line| line.split('\t'));
    let first: Vec<_> = lines.next().unwrap().collect();
    let duplicate: Vec<_> = lines.next().unwrap().collect();
    let other: Vec<_> = lines.next().unwrap().collect();
    assert_eq!(
        (first[0], duplicate[0], other[0]),
        ("added", "existing", "added")
    );
    assert_eq!(first[1], duplicate[1]);
    assert_ne!(first[1], other[1]);
    assert_eq!(fixture.ok(&["find", CATALOG, ""]).lines().count(), 2);
    assert!(fixture.ok(&["find", CATALOG, "forged"]).is_empty());
    fixture.write("same.png", b"now contains something else");
    let repeated = fixture.ok(&["add", CATALOG, "same.png"]);
    assert_eq!(repeated.split('\t').nth(1), Some(first[1]));
}

#[test]
fn native_paths_round_trip_and_missing_originals_remain_searchable() {
    let fixture = Fixture::new();
    fixture.create();
    #[cfg(target_os = "linux")]
    let name = OsString::from_vec(b"unusual-\xff.png".to_vec());
    #[cfg(not(target_os = "linux"))]
    let name = OsString::from("unusual-素材-📷.png");
    fixture.write(&name, PNG);
    let added = stdout(fixture.run([OsStr::new("add"), OsStr::new(CATALOG), &name]));
    let id = added.split('\t').nth(1).unwrap();

    block_on(async {
        let mut catalog = Catalog::open(&fixture.0.join(CATALOG)).await.unwrap();
        let found = catalog.find("unusual").await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, fixture.0.join(&name));
        catalog.close().await.unwrap();
    });
    fs::rename(fixture.0.join(&name), fixture.0.join("moved.png")).unwrap();
    let found = fixture.ok(&["find", CATALOG, "unusual"]);
    assert!(found.starts_with(id));
    assert!(found.contains("\tunavailable\t"));
}

#[test]
fn catalog_open_and_create_preserve_unrecognized_or_unsupported_files() {
    let fixture = Fixture::new();
    fixture.write(CATALOG, b"Unrelated data");
    let output = fixture.run(["find", CATALOG, ""]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not an AssetCraft catalog"));
    assert!(
        !fixture
            .run(["create", CATALOG, "Replace me"])
            .status
            .success()
    );
    assert_eq!(
        fs::read(fixture.0.join(CATALOG)).unwrap(),
        b"Unrelated data"
    );

    fs::rename(fixture.0.join(CATALOG), fixture.0.join("untouched")).unwrap();
    fixture.create();
    block_on(fixture.execute_sql("PRAGMA user_version = 30"));
    let expected = fs::read(fixture.0.join(CATALOG)).unwrap();
    let output = fixture.run(["add", CATALOG, "image.png"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("version 30 is unsupported"));
    assert_eq!(fs::read(fixture.0.join(CATALOG)).unwrap(), expected);

    block_on(fixture.execute_sql("PRAGMA user_version = 5"));
    let expected = fs::read(fixture.0.join(CATALOG)).unwrap();
    let output = fixture.run(["find", CATALOG, ""]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("version 5 is unsupported"));
    assert_eq!(fs::read(fixture.0.join(CATALOG)).unwrap(), expected);
}

#[test]
fn point_comments_persist_after_migrating_a_version_six_catalog() {
    let fixture = Fixture::new();
    fixture.write("original.png", PNG);
    let original = fixture.0.join("original.png");
    let baseline = fixture.0.join("baseline.sqlite");
    let asset = Uuid::new_v4();
    let library = Uuid::new_v4();
    block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(&baseline)
            .create_if_missing(true);
        let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
        sqlx::raw_sql(include_str!(
            "../../../assetcraft-core/migrations/schema.sql"
        ))
        .execute(&mut connection)
        .await
        .unwrap();
        sqlx::query("INSERT INTO library (singleton, id, name, created_at_unix_ms) VALUES (1, ?, 'Previous library', 0)")
            .bind(library.as_bytes().as_slice()).execute(&mut connection).await.unwrap();
        sqlx::query("INSERT INTO asset VALUES (?, ?, 'original.png', 'png', ?, 0)")
            .bind(asset.as_bytes().as_slice())
            .bind(assetcraft::local_file::encode_path(&original))
            .bind(Sha256::digest(PNG).as_slice())
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("INSERT INTO asset_details (asset_id, notes) VALUES (?, 'Existing note')")
            .bind(asset.as_bytes().as_slice())
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
    });
    let baseline_bytes = fs::read(&baseline).unwrap();
    fs::copy(&baseline, fixture.0.join(CATALOG)).unwrap();
    let asset_id = asset.to_string();
    assert!(fixture.ok(&["comments", CATALOG, &asset_id]).is_empty());
    let result = fixture.run(["comment-add", CATALOG, &asset_id, "NaN", "0.5", "Invalid"]);
    assert!(!result.status.success());
    let result = fixture.run(["comment-add", CATALOG, &asset_id, "0.5", "0.5", "   "]);
    assert!(!result.status.success());
    fixture.ok(&[
        "comment-add",
        CATALOG,
        &asset_id,
        "0.25",
        "0.75",
        "  Check this point  ",
    ]);
    assert!(
        fixture
            .ok(&["comments", CATALOG, &asset_id])
            .contains("0.25\t0.75\t\"Check this point\"")
    );
    assert_eq!(fs::read(&baseline).unwrap(), baseline_bytes);
    assert_eq!(fs::read(original).unwrap(), PNG);
    block_on(async {
        let mut catalog = Catalog::open(&fixture.0.join(CATALOG)).await.unwrap();
        assert_eq!(catalog.library().id, library);
        assert_eq!(catalog.find("").await.unwrap()[0].id, asset);
        assert_eq!(
            catalog.organization().await.unwrap().assets[&asset].notes,
            "Existing note"
        );
        assert_eq!(catalog.point_comments(asset).await.unwrap().len(), 1);
        catalog.close().await.unwrap();
    });
}

#[test]
fn point_comment_edits_keep_text_and_position_independent_and_require_the_owner() {
    let fixture = Fixture::new();
    fixture.create();
    fixture.write("first.png", PNG);
    fixture.write("second.jpg", JPEG);
    let first = fixture.ok(&["add", CATALOG, "first.png"]);
    let second = fixture.ok(&["add", CATALOG, "second.jpg"]);
    let first = first.split('\t').nth(1).unwrap();
    let second = second.split('\t').nth(1).unwrap();

    let added = fixture.ok(&["comment-add", CATALOG, first, "0.25", "0.75", "Original"]);
    let id = added.trim().split('\t').nth(1).unwrap();
    fixture.ok(&["comment-edit", CATALOG, first, id, "Edited"]);
    let read = fixture.ok(&["comments", CATALOG, first]);
    assert_eq!(read.trim(), format!("{id}\t0.25\t0.75\t\"Edited\""));

    fixture.ok(&["comment-move", CATALOG, first, id, "0.8", "0.2"]);
    let moved = fixture.ok(&["comments", CATALOG, first]);
    assert_eq!(moved.trim(), format!("{id}\t0.8\t0.2\t\"Edited\""));

    for command in [
        vec!["comment-edit", CATALOG, second, id, "Wrong asset"],
        vec!["comment-edit", CATALOG, first, id, "   "],
        vec!["comment-move", CATALOG, first, id, "1.5", "0.2"],
        vec!["comment-move", CATALOG, second, id, "0.4", "0.4"],
        vec!["comment-delete", CATALOG, second, id],
    ] {
        assert!(!fixture.run(command).status.success());
    }
    assert_eq!(fixture.ok(&["comments", CATALOG, first]), moved);
    assert!(fixture.ok(&["comments", CATALOG, second]).is_empty());

    fixture.ok(&["comment-delete", CATALOG, first, id]);
    assert!(fixture.ok(&["comments", CATALOG, first]).is_empty());
    assert!(
        !fixture
            .run(["comment-delete", CATALOG, first, id])
            .status
            .success()
    );
}

#[test]
fn migrating_version_seven_preserves_comments_and_retires_deleted_ids() {
    let fixture = Fixture::new();
    fixture.create();
    fixture.write("first.png", PNG);
    let added = fixture.ok(&["add", CATALOG, "first.png"]);
    let asset = added.split('\t').nth(1).unwrap();

    // Rebuild the comment table from version 7 and remove tables introduced later.
    block_on(fixture.execute_sql("DROP TABLE asset_comment"));
    block_on(async {
        fixture
            .execute_sql(
                "ALTER TABLE library DROP COLUMN kind; DROP TABLE managed_bundle_cleanup; DROP TABLE library_format; DROP TABLE managed_asset_file; DROP TABLE managed_content",
            )
            .await;
        fixture
            .execute_sql(include_str!(
                "../../../assetcraft-core/migrations/schema_7.sql"
            ))
            .await;
    });
    let path = fixture.0.join(CATALOG);
    block_on(async {
        let mut legacy =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
                .await
                .unwrap();
        sqlx::query("INSERT INTO asset_comment VALUES (42, ?, 0.25, 0.75, 'Existing comment')")
            .bind(Uuid::parse_str(asset).unwrap().as_bytes().as_slice())
            .execute(&mut legacy)
            .await
            .unwrap();
        legacy.close().await.unwrap();
    });
    assert_eq!(
        fixture.ok(&["comments", CATALOG, asset]).trim(),
        "42\t0.25\t0.75\t\"Existing comment\""
    );
    fixture.ok(&["comment-delete", CATALOG, asset, "42"]);
    let added = fixture.ok(&["comment-add", CATALOG, asset, "0.5", "0.5", "Replacement"]);
    assert!(
        added
            .trim()
            .split('\t')
            .nth(1)
            .unwrap()
            .parse::<i64>()
            .unwrap()
            > 42
    );
    assert!(
        !fixture
            .run(["comment-delete", CATALOG, asset, "42"])
            .status
            .success()
    );
    assert!(
        fixture
            .ok(&["comments", CATALOG, asset])
            .contains("Replacement")
    );
}

#[test]
fn comment_write_reports_a_blocked_commit() {
    let fixture = Fixture::new();
    fixture.create();
    fixture.write("first.png", PNG);
    let added = fixture.ok(&["add", CATALOG, "first.png"]);
    let asset = Uuid::parse_str(added.split('\t').nth(1).unwrap()).unwrap();

    block_on(async {
        let path = fixture.0.join(CATALOG);
        let mut writer = Catalog::open(&path).await.unwrap();
        let mut reader =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
                .await
                .unwrap();
        let mut transaction = reader.begin().await.unwrap();
        sqlx::query("SELECT id FROM asset_comment")
            .fetch_all(&mut *transaction)
            .await
            .unwrap();

        let result = writer
            .add_point_comment(asset, [0.25, 0.75], "Blocked")
            .await;
        transaction.rollback().await.unwrap();
        assert!(
            matches!(
                result,
                Err(assetcraft::Error::Database(sqlx::Error::Database(ref error)))
                    if error.code().as_deref() == Some("5")
            ),
            "{result:?}"
        );
        assert!(writer.point_comments(asset).await.unwrap().is_empty());

        writer
            .add_point_comment(asset, [0.25, 0.75], "Retry")
            .await
            .unwrap();
        assert_eq!(writer.point_comments(asset).await.unwrap()[0].body, "Retry");
    });
}

#[test]
fn catalog_creation_preserves_existing_sidecars() {
    let fixture = Fixture::new();
    for suffix in ["journal", "wal", "shm"] {
        let sidecar = format!("{CATALOG}-{suffix}");
        fixture.write(&sidecar, b"existing file");
        let output = fixture.run(["create", CATALOG, "Library"]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("SQLite sidecar already exists"));
        let sidecar = fixture.0.join(sidecar);
        assert_eq!(fs::read(&sidecar).unwrap(), b"existing file");
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
        fs::remove_file(sidecar).unwrap();
    }
    fixture.create();
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
}

#[test]
fn killing_a_cli_batch_during_a_write_preserves_committed_assets() {
    let fixture = Fixture::new();
    fixture.create();
    fixture.write("kept.png", PNG);
    fixture.write("first.png", PNG);
    fixture.write("slow.jpg", JPEG);
    fixture.ok(&["add", CATALOG, "kept.png"]);
    let previous = fixture.ok(&["find", CATALOG, ""]);
    // Keep the transaction active long enough to observe its rollback journal.
    block_on(fixture.execute_sql(
        "CREATE TRIGGER delay_batch BEFORE INSERT ON asset
         WHEN NEW.display_name = 'slow.jpg'
         BEGIN
            SELECT sum(n) FROM (
                WITH RECURSIVE ticks(n) AS (VALUES(0) UNION ALL
                    SELECT n + 1 FROM ticks WHERE n < 500000000)
                SELECT n FROM ticks
            );
         END;",
    ));

    let mut child = fixture
        .command()
        .args(["add", CATALOG, "first.png", "slow.jpg"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let journal = fixture.0.join("catalog.sqlite-journal");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !journal.is_file() && Instant::now() < deadline && child.try_wait().unwrap().is_none() {
        thread::sleep(Duration::from_millis(10));
    }
    let reached_write = journal.is_file();
    let _ = child.kill();
    let output = child.wait_with_output().unwrap();
    assert!(reached_write, "{}", String::from_utf8_lossy(&output.stderr));
    #[cfg(unix)]
    assert_eq!(output.status.signal(), Some(9));
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(fixture.ok(&["find", CATALOG, ""]), previous);
}

#[test]
fn a_failed_second_insert_rolls_back_a_completed_first_insert() {
    let fixture = Fixture::new();
    fixture.create();
    fixture.write("first.png", PNG);
    fixture.write("second.jpg", JPEG);
    block_on(fixture.execute_sql(
        "CREATE TRIGGER reject_second BEFORE INSERT ON asset
         WHEN NEW.display_name = 'second.jpg'
           AND EXISTS (SELECT 1 FROM asset WHERE display_name = 'first.png')
         BEGIN
            SELECT RAISE(ABORT, 'second insert rejected after first');
         END;",
    ));

    let output = fixture.run(["add", CATALOG, "first.png", "second.jpg"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("second insert rejected after first"));
    assert!(fixture.ok(&["find", CATALOG, ""]).is_empty());
}

#[test]
fn catalog_preserves_assets_and_persists_nested_categories() {
    use assetcraft::{Added, AssetView, Error};

    let fixture = Fixture::new();
    fixture.create();
    fixture.write("existing.png", PNG);
    fixture.write("new.png", PNG);
    let original = fixture.0.join("existing.png");
    let added = fixture.ok(&["add", CATALOG, "existing.png"]);
    let old_id = added.split('\t').nth(1).unwrap();

    block_on(async {
        let db = fixture.0.join(CATALOG);
        let mut catalog = Catalog::open(&db).await.unwrap();
        let assets = catalog.find("").await.unwrap();
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0].id.to_string(), old_id);
        let id = assets[0].id;

        let root = catalog.create_category(None, "Concepts").await.unwrap();
        let child = catalog
            .create_category(Some(root), "References")
            .await
            .unwrap();
        assert!(matches!(
            catalog.create_category(Some(root), " References ").await,
            Err(Error::CategoryNameExists)
        ));
        assert!(matches!(
            catalog.create_category(None, "Concepts").await,
            Err(Error::CategoryNameExists)
        ));
        assert!(
            catalog
                .create_category(Some(Uuid::new_v4()), "Orphan")
                .await
                .is_err()
        );
        let new = fixture.0.join("new.png");
        let outcomes = catalog
            .add_to_category(&[original.clone(), new], Some(child))
            .await
            .unwrap();
        assert!(matches!(&outcomes[0], Added::Existing(asset) if asset.id == id));
        assert!(matches!(&outcomes[1], Added::Imported(_)));
        catalog.set_favorite(id, true).await.unwrap();
        catalog.set_trashed(id, true).await.unwrap();
        catalog.close().await.unwrap();

        let mut reopened = Catalog::open(&db).await.unwrap();
        let categories = reopened.categories().await.unwrap();
        assert_eq!(categories.len(), 2);
        assert_eq!(
            categories
                .iter()
                .find(|category| category.id == child)
                .unwrap()
                .parent,
            Some(root)
        );
        assert_eq!(
            reopened
                .find_in(AssetView::Category(child), "")
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            reopened
                .find_in(AssetView::Favorites, "")
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reopened
                .find_in(AssetView::Trash, "existing")
                .await
                .unwrap()[0]
                .0
                .id,
            id
        );
        reopened.set_trashed(id, false).await.unwrap();
        assert_eq!(
            reopened.find_in(AssetView::Favorites, "").await.unwrap()[0]
                .0
                .id,
            id
        );
        assert_eq!(
            reopened.find_in(AssetView::Recent, "").await.unwrap().len(),
            2
        );
        assert_eq!(
            reopened
                .find_in(AssetView::Untagged, "")
                .await
                .unwrap()
                .len(),
            2
        );
        let linked = reopened
            .find_in(AssetView::Category(child), "existing")
            .await
            .unwrap();
        assert_eq!(linked[0].0.path, original);
        assert_eq!(fs::read(&original).unwrap(), PNG);
        reopened.close().await.unwrap();
    });
}

#[test]
fn category_appearance_survives_reopen() {
    use assetcraft::CategoryAppearance;

    let fixture = Fixture::new();
    fixture.create();
    let db = fixture.0.join(CATALOG);
    block_on(async {
        let mut catalog = Catalog::open(&db).await.unwrap();
        let parent = catalog
            .create_category(None, "Existing category")
            .await
            .unwrap();
        catalog.close().await.unwrap();

        let mut catalog = Catalog::open(&db).await.unwrap();
        let initial = catalog.categories().await.unwrap();
        assert_eq!(initial[0].id, parent);
        assert_eq!(initial[0].appearance, CategoryAppearance::default());

        let blue_star = CategoryAppearance {
            icon: "star".to_owned(),
            color: Some("blue".to_owned()),
        };
        let child = catalog
            .create_category_with_appearance(Some(parent), "Child", &blue_star)
            .await
            .unwrap();
        let image = CategoryAppearance {
            icon: "image".to_owned(),
            color: None,
        };
        catalog
            .set_category_appearance(parent, &image)
            .await
            .unwrap();
        catalog.close().await.unwrap();

        let mut catalog = Catalog::open(&db).await.unwrap();
        let categories = catalog.categories().await.unwrap();
        let child = categories
            .iter()
            .find(|category| category.id == child)
            .unwrap();
        assert_eq!(child.parent, Some(parent));
        assert_eq!(child.appearance, blue_star);
        assert_eq!(
            categories
                .iter()
                .find(|category| category.id == parent)
                .unwrap()
                .appearance,
            image
        );
        catalog.close().await.unwrap();
    });
}

#[test]
fn library_appearance_survives_reopen() {
    use assetcraft::Appearance;

    let fixture = Fixture::new();
    fixture.create();
    let db = fixture.0.join(CATALOG);
    block_on(async {
        let catalog = Catalog::open(&db).await.unwrap();
        let original = catalog.library().clone();
        catalog.close().await.unwrap();

        let mut catalog = Catalog::open(&db).await.unwrap();
        assert_eq!(catalog.library(), &original);
        let look = Appearance {
            icon: "star".to_owned(),
            color: Some("blue".to_owned()),
        };
        catalog.set_library_appearance(look.clone()).await.unwrap();
        assert_eq!(catalog.library().appearance, look);
        catalog.close().await.unwrap();

        let reopened = Catalog::open(&db).await.unwrap();
        assert_eq!(reopened.library().id, original.id);
        assert_eq!(reopened.library().appearance, look);
        reopened.close().await.unwrap();

        let new_path = fixture.0.join("custom.sqlite");
        Catalog::create_with_appearance(&new_path, "Custom", &look)
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
        let created = Catalog::open(&new_path).await.unwrap();
        assert_eq!(created.library().appearance, look);
        created.close().await.unwrap();
    });
}

#[test]
fn organization_survives_reopen_and_category_deletion_preserves_assets() {
    use assetcraft::{AssetView, MetadataEdit};

    let fixture = Fixture::new();
    fixture.create();
    fixture.write("one.png", PNG);
    fixture.write("two.png", PNG);
    let path = fixture.0.join(CATALOG);
    block_on(async {
        let mut catalog = Catalog::open(&path).await.unwrap();
        let first = catalog.create_category(None, "References").await.unwrap();
        let child = catalog
            .create_category(Some(first), "Materials")
            .await
            .unwrap();
        let second = catalog.create_category(None, "Collection").await.unwrap();
        catalog
            .add_to_category(
                &[fixture.0.join("one.png"), fixture.0.join("two.png")],
                Some(child),
            )
            .await
            .unwrap();
        let assets = catalog.find("").await.unwrap();
        let ids: Vec<_> = assets.iter().map(|asset| asset.id).collect();
        catalog.close().await.unwrap();

        let mut catalog = Catalog::open(&path).await.unwrap();
        catalog.create_tag("Color study").await.unwrap();
        catalog.create_tag("Unused").await.unwrap();
        assert!(catalog.create_tag(" Color study ").await.is_err());
        assert!(
            catalog
                .edit_metadata(
                    &ids,
                    &MetadataEdit::Tags {
                        add: vec!["Uncreated tag".to_owned()],
                        remove: Vec::new()
                    }
                )
                .await
                .is_err()
        );
        catalog
            .edit_metadata(
                &ids,
                &MetadataEdit::Category {
                    id: second,
                    linked: true,
                },
            )
            .await
            .unwrap();
        catalog
            .edit_metadata(
                &ids,
                &MetadataEdit::Tags {
                    add: vec![" Color study ".to_owned(), "Color study".to_owned()],
                    remove: vec![],
                },
            )
            .await
            .unwrap();
        catalog
            .edit_metadata(
                &ids[..1],
                &MetadataEdit::Notes("A note\non two lines".to_owned()),
            )
            .await
            .unwrap();
        catalog
            .edit_metadata(&ids, &MetadataEdit::Rating(4))
            .await
            .unwrap();
        assert!(
            catalog
                .edit_metadata(&ids, &MetadataEdit::Rating(6))
                .await
                .is_err()
        );
        catalog.set_trashed(ids[1], true).await.unwrap();
        catalog.close().await.unwrap();

        let mut catalog = Catalog::open(&path).await.unwrap();
        let organization = catalog.organization().await.unwrap();
        assert_eq!(organization.counts[&AssetView::All], 1);
        assert_eq!(organization.counts[&AssetView::Trash], 1);
        assert_eq!(organization.counts[&AssetView::Untagged], 0);
        assert_eq!(organization.counts[&AssetView::Category(child)], 1);
        assert_eq!(organization.counts[&AssetView::Category(second)], 1);
        assert_eq!(organization.tags["Color study"], 1);
        assert_eq!(organization.tags["Unused"], 0);
        assert!(!organization.tags.contains_key("Uncreated tag"));
        assert_eq!(
            catalog
                .find_filtered(AssetView::Category(first), "", Some("Color study"), true)
                .await
                .unwrap()
                .iter()
                .map(|(asset, _)| asset.id)
                .collect::<Vec<_>>(),
            ids[..1]
        );
        assert!(
            catalog
                .find_filtered(AssetView::Category(first), "", Some("Color study"), false)
                .await
                .unwrap()
                .is_empty()
        );
        let first_asset = &organization.assets[&ids[0]];
        assert_eq!(first_asset.categories.len(), 2);
        assert_eq!(first_asset.rating, 4);
        assert_eq!(first_asset.notes, "A note\non two lines");
        assert_eq!(catalog.find("study").await.unwrap(), assets[..1]);
        assert_eq!(
            catalog
                .find_in(AssetView::Tag("Color study".to_owned()), "")
                .await
                .unwrap()
                .len(),
            1
        );

        catalog.delete_category(first).await.unwrap();
        catalog.set_trashed(ids[1], false).await.unwrap();
        assert_eq!(
            catalog
                .categories()
                .await
                .unwrap()
                .iter()
                .map(|category| category.id)
                .collect::<Vec<_>>(),
            [second]
        );
        assert_eq!(
            catalog
                .find_in(AssetView::Category(second), "")
                .await
                .unwrap()
                .len(),
            2
        );
        assert_eq!(catalog.find("").await.unwrap(), assets);
        assert_eq!(fs::read(fixture.0.join("one.png")).unwrap(), PNG);
        catalog
            .edit_metadata(
                &ids[..1],
                &MetadataEdit::Tags {
                    add: vec![],
                    remove: vec!["Color study".to_owned()],
                },
            )
            .await
            .unwrap();
        assert_eq!(
            catalog.organization().await.unwrap().counts[&AssetView::Untagged],
            1
        );
        catalog.close().await.unwrap();
    });
}

#[test]
fn adding_multiple_tags_preserves_existing_assignments_after_reopening() {
    use assetcraft::MetadataEdit;

    let fixture = Fixture::new();
    fixture.create();
    fixture.write("photo.png", PNG);
    fixture.ok(&["add", CATALOG, "photo.png"]);
    let path = fixture.0.join(CATALOG);
    block_on(async {
        let mut catalog = Catalog::open(&path).await.unwrap();
        let id = catalog.find("").await.unwrap()[0].id;
        for tag in ["Existing", "Editorial", "Palette"] {
            catalog.create_tag(tag).await.unwrap();
        }
        for tags in [
            vec!["Existing".to_owned()],
            vec!["Editorial".to_owned(), "Palette".to_owned()],
        ] {
            catalog
                .edit_metadata(
                    &[id],
                    &MetadataEdit::Tags {
                        add: tags,
                        remove: vec![],
                    },
                )
                .await
                .unwrap();
        }
        catalog.close().await.unwrap();

        let mut reopened = Catalog::open(&path).await.unwrap();
        let organization = reopened.organization().await.unwrap();
        assert_eq!(
            organization.assets[&id].tags,
            ["Editorial", "Existing", "Palette"]
        );
        reopened.close().await.unwrap();
    });
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[test]
fn managed_dwg_import_uses_the_cli_worker_and_preserves_drawing_bytes() {
    let fixture = Fixture::new();
    let package = fixture.0.join("Design.assetcraft");
    fs::create_dir(&package).unwrap();
    let path = package.join(CATALOG);
    block_on(async {
        Catalog::create_with_kind(
            &path,
            "Design",
            &assetcraft::Appearance::default(),
            assetcraft::LibraryKind::Managed,
        )
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    });
    let dxf = b"0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1032\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n0\nLINE\n100\nAcDbEntity\n8\n0\n100\nAcDbLine\n10\n0\n20\n0\n11\n10\n21\n10\n0\nENDSEC\n0\nEOF\n";
    let dwg = craft::dwg::dxf_to_dwg_as(dxf, "AC1032").unwrap();
    fixture.write("drawing.dwg", &dwg);
    fixture.ok(&["add", "Design.assetcraft/catalog.sqlite", "drawing.dwg"]);
    block_on(async {
        let mut catalog = Catalog::open(&path).await.unwrap();
        let asset = catalog.find("").await.unwrap().remove(0);
        assert_eq!(fs::read(asset.path).unwrap(), dwg);
    });
}

#[test]
fn ocr_rejects_a_zero_pdf_page_limit() {
    let fixture = Fixture::new();
    fixture.create();
    let output = fixture.run(["ocr", CATALOG, "--max-pages", "0"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--max-pages must be at least 1"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
