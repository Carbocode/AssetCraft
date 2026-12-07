use super::common::PNG;
use assetcraft::{Appearance, Catalog, Error, LibraryKind, format_comment_timestamp};
use futures_executor::block_on;
use sqlx::Connection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use std::fs;
use uuid::Uuid;

fn create_catalog(dir: &std::path::Path, kind: LibraryKind) -> std::path::PathBuf {
    match kind {
        LibraryKind::Linked => dir.join("linked.sqlite"),
        LibraryKind::Managed => {
            let pkg = dir.join("Managed.assetcraft");
            fs::create_dir_all(&pkg).unwrap();
            pkg.join("catalog.sqlite")
        }
    }
}

fn minimal_wav_bytes() -> Vec<u8> {
    let mut wav = Vec::with_capacity(48);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(40u32).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&(16u32).to_le_bytes());
    wav.extend_from_slice(&(1u16).to_le_bytes()); // PCM
    wav.extend_from_slice(&(1u16).to_le_bytes()); // mono
    wav.extend_from_slice(&(8000u32).to_le_bytes()); // sample rate
    wav.extend_from_slice(&(16000u32).to_le_bytes()); // byte rate
    wav.extend_from_slice(&(2u16).to_le_bytes()); // block align
    wav.extend_from_slice(&(16u16).to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(4u32).to_le_bytes());
    wav.extend_from_slice(&[0u8; 4]);
    wav
}

#[test]
fn format_comment_timestamp_handles_minutes_and_hours() {
    assert_eq!(format_comment_timestamp(0), "00:00");
    assert_eq!(format_comment_timestamp(14_500), "00:14");
    assert_eq!(format_comment_timestamp(125_000), "02:05");
    assert_eq!(format_comment_timestamp(3_661_000), "01:01:01");
}

#[test]
fn timed_comments_crud_and_ordering_linked_and_managed() {
    for kind in [LibraryKind::Linked, LibraryKind::Managed] {
        let dir = tempfile::tempdir().unwrap();
        let catalog_path = create_catalog(dir.path(), kind);
        let audio = dir.path().join("cue.wav");
        fs::write(&audio, minimal_wav_bytes()).unwrap();

        block_on(async {
            let mut catalog =
                Catalog::create_with_kind(&catalog_path, "Studio", &Appearance::default(), kind)
                    .await
                    .unwrap();
            catalog.add(&[audio]).await.unwrap();
            let assets = catalog.find("").await.unwrap();
            assert_eq!(assets.len(), 1);
            let asset_id = assets[0].id;

            // Add comments out of chronological order + an untimed point comment.
            let late = catalog
                .add_timed_comment(asset_id, 75_000, "Outro fade")
                .await
                .unwrap();
            assert_eq!(late.timestamp_ms, Some(75_000));
            assert_eq!(late.formatted_timestamp().as_deref(), Some("01:15"));

            let untimed = catalog
                .add_point_comment(asset_id, [0.25, 0.75], "General note")
                .await
                .unwrap();
            assert_eq!(untimed.timestamp_ms, None);
            assert_eq!(untimed.formatted_timestamp(), None);

            let early = catalog
                .add_timed_comment(asset_id, 14_500, "Tighten intro")
                .await
                .unwrap();
            let same_ts = catalog
                .add_comment_with_timestamp(
                    asset_id,
                    [0.4, 0.6],
                    "Second note at 14.5s",
                    Some(14_500),
                )
                .await
                .unwrap();

            let listed = catalog.point_comments(asset_id).await.unwrap();
            assert_eq!(listed.len(), 4);
            // Timed comments sorted by timestamp_ms ASC, id ASC; untimed comments last.
            assert_eq!(listed[0].id, early.id);
            assert_eq!(listed[1].id, same_ts.id);
            assert_eq!(listed[2].id, late.id);
            assert_eq!(listed[3].id, untimed.id);

            // Editing body preserves timestamp_ms.
            let edited = catalog
                .edit_point_comment(asset_id, early.id, "Tighten intro beat")
                .await
                .unwrap();
            assert_eq!(edited.timestamp_ms, Some(14_500));
            assert_eq!(edited.body, "Tighten intro beat");

            // Updating timestamp reorders cleanly.
            let moved_ts = catalog
                .update_comment_timestamp(asset_id, late.id, Some(5_000))
                .await
                .unwrap();
            assert_eq!(moved_ts.timestamp_ms, Some(5_000));
            let listed = catalog.point_comments(asset_id).await.unwrap();
            assert_eq!(listed[0].id, late.id);

            // FTS search finds timed comment text.
            let found = catalog.find("intro beat").await.unwrap();
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].id, asset_id);

            // Delete works cleanly.
            catalog
                .delete_point_comment(asset_id, same_ts.id)
                .await
                .unwrap();
            assert_eq!(catalog.point_comments(asset_id).await.unwrap().len(), 3);

            // Reject overflow timestamp (> i64::MAX).
            let err = catalog
                .add_timed_comment(asset_id, u64::MAX, "Too big")
                .await
                .unwrap_err();
            assert!(matches!(err, Error::InvalidCommentTimestamp));

            catalog.close().await.unwrap();
        });
    }
}

#[test]
fn schema_29_migration_preserves_existing_point_comments_and_enables_timed_comments() {
    let dir = tempfile::tempdir().unwrap();
    let baseline = dir.path().join("v6.sqlite");
    let image = dir.path().join("frame.png");
    fs::write(&image, PNG).unwrap();
    let asset_id = Uuid::new_v4();

    block_on(async {
        let mut db = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(&baseline)
                .create_if_missing(true),
        )
        .await
        .unwrap();
        sqlx::raw_sql(include_str!("../../migrations/schema.sql"))
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../../migrations/schema_7.sql"))
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../../migrations/schema_8.sql"))
            .execute(&mut db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO library (singleton, id, name, created_at_unix_ms) VALUES (1, ?, 'Legacy', 0)",
        )
        .bind(Uuid::new_v4().as_bytes().as_slice())
        .execute(&mut db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO asset (id, path, display_name, format, sha256_at_import, imported_at_unix_ms) \
             VALUES (?, ?, 'frame.png', 'png', ?, 0)",
        )
        .bind(asset_id.as_bytes().as_slice())
        .bind(image.to_string_lossy().as_bytes())
        .bind([0u8; 32].as_slice())
        .execute(&mut db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO asset_comment (asset_id, x, y, body) VALUES (?, 0.2, 0.8, 'Legacy pin')",
        )
        .bind(asset_id.as_bytes().as_slice())
        .execute(&mut db)
        .await
        .unwrap();
        db.close().await.unwrap();

        let mut catalog = Catalog::open(&baseline).await.unwrap();
        let before = catalog.point_comments(asset_id).await.unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].body, "Legacy pin");
        assert_eq!(before[0].timestamp_ms, None);

        let timed = catalog
            .add_timed_comment(asset_id, 9_000, "Migrated timed note")
            .await
            .unwrap();
        assert_eq!(timed.timestamp_ms, Some(9_000));
        let all = catalog.point_comments(asset_id).await.unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].body, "Migrated timed note");
        assert_eq!(all[1].body, "Legacy pin");
        catalog.close().await.unwrap();
    });
}
