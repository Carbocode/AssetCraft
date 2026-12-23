mod animations;
#[path = "../../src/desktop_animation.rs"]
mod desktop_animation;
#[path = "../../src/desktop_apng.rs"]
mod desktop_apng;
use assetcraft::Catalog;
use futures_executor::block_on;
use sqlx::{
    Connection,
    sqlite::{SqliteConnectOptions, SqliteConnection},
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;
mod media;
mod transfers;
#[cfg(any(target_os = "linux", windows))]
mod trash;

const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3a, 0x7e, 0x9b,
    0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x70, 0x03, 0x00, 0x00,
    0x48, 0x00, 0x47, 0xe6, 0xdf, 0xdc, 0x2f, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

const CATALOG: &str = "catalog.sqlite";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("assetcraft-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn create(&self) -> String {
        block_on(async {
            let catalog = Catalog::create(&self.0.join(CATALOG), "Fixture library")
                .await
                .unwrap();
            let id = catalog.library().id;
            catalog.close().await.unwrap();
            format!(
                "created	{id}
"
            )
        })
    }

    fn ok(&self, args: &[&str]) -> String {
        match args {
            ["add", catalog, files @ ..] => block_on(async {
                let mut catalog = Catalog::open(&self.0.join(catalog)).await.unwrap();
                let paths: Vec<PathBuf> = files.iter().map(|p| self.0.join(p)).collect();
                let outcomes = catalog.add(&paths).await.unwrap();
                catalog.close().await.unwrap();
                let mut out = String::new();
                for outcome in outcomes {
                    match outcome {
                        assetcraft::Added::Imported(asset) => {
                            out.push_str(&format!(
                                "imported	{}	{}
",
                                asset.id,
                                asset.format.as_str()
                            ));
                        }
                        assetcraft::Added::Existing(asset) => {
                            out.push_str(&format!(
                                "existing	{}	{}
",
                                asset.id,
                                asset.format.as_str()
                            ));
                        }
                        assetcraft::Added::Rejected { path, error } => {
                            out.push_str(&format!(
                                "rejected	{}	{error}
",
                                path.display()
                            ));
                        }
                    }
                }
                out
            }),
            ["find", catalog, query] => block_on(async {
                let mut catalog = Catalog::open(&self.0.join(catalog)).await.unwrap();
                let assets = catalog.find(query).await.unwrap();
                catalog.close().await.unwrap();
                let mut out = String::new();
                for asset in assets {
                    let availability = if asset.path.is_file() {
                        "available"
                    } else {
                        "unavailable"
                    };
                    out.push_str(&format!(
                        "{}	{}	{}	{:?}	{:?}
",
                        asset.id,
                        asset.format.as_str(),
                        availability,
                        asset.display_name,
                        asset.path
                    ));
                }
                out
            }),
            other => panic!("unsupported desktop test fixture command: {other:?}"),
        }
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

#[path = "../../src/desktop_audio.rs"]
mod desktop_audio;

#[path = "../../src/desktop_documents.rs"]
mod desktop_documents;

#[path = "../../src/desktop_extra.rs"]
mod desktop_extra;

#[path = "../../src/desktop_textures.rs"]
mod desktop_textures;

#[path = "../../src/desktop_models.rs"]
mod desktop_models;

#[path = "../../src/desktop_video.rs"]
mod desktop_video;

#[path = "../../src/desktop_sound.rs"]
#[expect(
    dead_code,
    reason = "Integration tests exercise decoding without opening the default audio device"
)]
mod desktop_sound;

#[cfg(target_os = "linux")]
#[path = "../../src/desktop_command.rs"]
mod desktop_command;
#[path = "../../src/desktop_movie_audio.rs"]
mod desktop_movie_audio;
#[path = "../../src/desktop_scene_gpu_thumb.rs"]
mod desktop_scene_gpu_thumb;
#[path = "../../src/desktop_scene_render.rs"]
mod desktop_scene_render;
#[path = "../../src/desktop_subtitles.rs"]
mod desktop_subtitles;
#[cfg(any(target_os = "linux", windows))]
#[path = "../../src/desktop_trash.rs"]
#[cfg_attr(
    windows,
    expect(
        dead_code,
        reason = "The native fixture leaves unrelated Recycle Bin items in place"
    )
)]
mod desktop_trash;

#[cfg(any(target_os = "linux", windows))]
#[path = "../../src/desktop_move_recovery.rs"]
#[cfg_attr(
    windows,
    expect(
        dead_code,
        reason = "Move recovery read helpers are exercised on Linux; Windows tests import desktop_trash_windows"
    )
)]
mod desktop_move_recovery;

#[cfg(target_os = "linux")]
#[path = "../../src/desktop_file_transfer_linux.rs"]
mod desktop_file_transfer_linux;

#[path = "../../src/desktop_directory_watch.rs"]
mod desktop_directory_watch;

#[cfg(windows)]
#[path = "../../src/desktop_trash_windows.rs"]
mod desktop_trash_windows;
