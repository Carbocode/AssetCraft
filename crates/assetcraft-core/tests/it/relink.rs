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
fn trashing_an_asset_keeps_its_bytes_and_restores_its_reference_in_both_library_types() {
    use assetcraft::{Appearance, LibraryKind};

    let fixture = Fixture::new();
    fixture.write("logo.png", PNG);
    let source = fixture.0.join("logo.png");
    block_on(async {
        for kind in [LibraryKind::Linked, LibraryKind::Managed] {
            let folder = fixture.0.join(format!("{}.assetcraft", kind.as_str()));
            fs::create_dir(&folder).unwrap();
            let path = folder.join(CATALOG);
            let mut catalog =
                Catalog::create_with_kind(&path, "Design", &Appearance::default(), kind)
                    .await
                    .unwrap();
            let category = catalog.create_category(None, "Brand").await.unwrap();
            catalog
                .add_to_category(std::slice::from_ref(&source), Some(category))
                .await
                .unwrap();
            let asset = catalog.find("").await.unwrap().remove(0);
            catalog.set_trashed(asset.id, true).await.unwrap();
            catalog.close().await.unwrap();

            let mut catalog = Catalog::open(&path).await.unwrap();
            assert!(catalog.find("").await.unwrap().is_empty());
            let trash = catalog.find_in(AssetView::Trash, "").await.unwrap();
            assert_eq!(trash.len(), 1);
            assert_eq!(trash[0].0, asset);
            assert_eq!(fs::read(&asset.path).unwrap(), PNG);
            assert_eq!(fs::read(&source).unwrap(), PNG);
            catalog.set_trashed(asset.id, false).await.unwrap();
            let restored = catalog
                .find_in(AssetView::Category(category), "")
                .await
                .unwrap();
            assert_eq!(restored.len(), 1);
            assert_eq!(restored[0].0, asset);
            assert!(
                catalog
                    .find_in(AssetView::Trash, "")
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
    });
}
