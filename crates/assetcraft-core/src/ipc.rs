//! Craft Link (`craft::ipc`) asset provider and local-socket server for AssetCraft.
//!
//! Exposes the active library's assets over authenticated local sockets (`asset.describe`,
//! `link.resolve`, `link.refresh`) with strict parity across **Linked** and **Managed** libraries.

use crate::{Asset, Catalog, Format, LibraryKind};
use craft::ipc::asset::{Described, Refreshed, Resolved};
use craft::ipc::discovery::{InstanceRecord, RuntimeDir};
use craft::ipc::error::LinkError;
use craft::ipc::moniker::{Moniker, MonikerKind};
use craft::ipc::record::AssetKind;
use craft::ipc::refresh::{FileState, fingerprint, fingerprint_if_present};
use craft::ipc::server::{
    Activate, Activation, Assets, ControlSink, Extensions, FrameOpen, Frames, Server, ServerConfig,
};
use futures_executor::block_on;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use uuid::Uuid;

pub const APP_ID: &str = "assetcraft";

/// Build the stable Craft Link moniker for an AssetCraft asset:
/// `craft://assetcraft/<library-uuid>/<kind>/<asset-uuid>`.
pub fn asset_moniker(library_id: Uuid, asset: &Asset) -> Result<Moniker, LinkError> {
    let kind = format_to_moniker_kind(asset.format);
    Moniker::new(APP_ID, &library_id.to_string(), kind, &asset.id.to_string())
}

fn format_to_moniker_kind(format: Format) -> MonikerKind {
    match format {
        Format::Svg | Format::Eps | Format::VectorCraft | Format::Dxf | Format::Dwg => {
            MonikerKind::Vector
        }
        Format::Gif
        | Format::Mp4
        | Format::Mov
        | Format::WebM
        | Format::Mkv
        | Format::Avi
        | Format::Aep
        | Format::Lottie => MonikerKind::Sequence,
        _ => MonikerKind::Image,
    }
}

fn format_to_asset_kind(format: Format) -> AssetKind {
    match format {
        Format::Svg | Format::Eps | Format::VectorCraft | Format::Dxf | Format::Dwg => {
            AssetKind::Vector
        }
        Format::Gif
        | Format::Mp4
        | Format::Mov
        | Format::WebM
        | Format::Mkv
        | Format::Avi
        | Format::Aep
        | Format::Lottie => AssetKind::Sequence,
        _ => AssetKind::Still,
    }
}

/// Snapshot of the library currently published over Craft IPC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveIpcCatalog {
    pub library_id: Uuid,
    pub library_name: String,
    pub library_kind: LibraryKind,
    pub catalog_path: PathBuf,
    pub epoch: u64,
}

/// Thread-safe `craft::ipc::server::Assets` implementation backed by AssetCraft's SQLite catalog.
pub struct CatalogAssetProvider {
    active: Arc<RwLock<Option<ActiveIpcCatalog>>>,
}

impl CatalogAssetProvider {
    pub fn new(active: Arc<RwLock<Option<ActiveIpcCatalog>>>) -> Self {
        Self { active }
    }

    fn current(&self) -> Result<ActiveIpcCatalog, LinkError> {
        let guard = self
            .active
            .read()
            .map_err(|_| LinkError::Io("IPC catalog state lock poisoned".to_owned()))?;
        guard.clone().ok_or_else(|| {
            LinkError::NotReady("No AssetCraft library is currently open".to_owned())
        })
    }

    fn parse_asset_id(&self, moniker: &Moniker) -> Result<(ActiveIpcCatalog, Uuid), LinkError> {
        if moniker.app() != APP_ID {
            return Err(LinkError::Unknown(format!(
                "moniker app `{}` is not `{APP_ID}`",
                moniker.app()
            )));
        }
        let active = self.current()?;
        let doc_id = Uuid::parse_str(moniker.doc()).map_err(|_| {
            LinkError::Unknown("moniker doc is not a valid library UUID".to_owned())
        })?;
        if doc_id != active.library_id {
            return Err(LinkError::Unknown(format!(
                "library `{doc_id}` is not the active library"
            )));
        }
        let asset_id = Uuid::parse_str(moniker.id())
            .map_err(|_| LinkError::Unknown("moniker id is not a valid asset UUID".to_owned()))?;
        Ok((active, asset_id))
    }
}

impl Assets for CatalogAssetProvider {
    fn resolve(&self, asset: &Moniker) -> Result<Resolved, LinkError> {
        let (active, asset_id) = self.parse_asset_id(asset)?;
        block_on(async move {
            let mut catalog = Catalog::open(&active.catalog_path)
                .await
                .map_err(LinkError::io)?;
            let found = catalog.asset(asset_id).await.map_err(LinkError::io);
            let _ = catalog.close().await;
            let Some((record, state)) = found? else {
                return Err(LinkError::Unknown(format!("asset `{asset_id}` not found")));
            };
            if state.trashed || !record.path.is_file() {
                return Err(LinkError::Unknown(format!(
                    "asset `{asset_id}` is unavailable"
                )));
            }
            let fp = fingerprint(&record.path)?;
            let path_str = record.path.to_string_lossy().into_owned();
            Ok(Resolved::from_fingerprint(
                asset.clone(),
                &path_str,
                active.epoch,
                &fp,
            ))
        })
    }

    fn describe(&self, asset: &Moniker) -> Result<Described, LinkError> {
        let (active, asset_id) = self.parse_asset_id(asset)?;
        block_on(async move {
            let mut catalog = Catalog::open(&active.catalog_path)
                .await
                .map_err(LinkError::io)?;
            let found = catalog.asset(asset_id).await.map_err(LinkError::io);
            let meta = if found.as_ref().is_ok_and(Option::is_some) {
                catalog.asset_meta(asset_id).await.map_err(LinkError::io)
            } else {
                Ok(None)
            };
            let _ = catalog.close().await;

            let Some((record, state)) = found? else {
                return Err(LinkError::Unknown(format!("asset `{asset_id}` not found")));
            };
            if state.trashed {
                return Err(LinkError::Unknown(format!("asset `{asset_id}` is trashed")));
            }
            let meta = meta?;
            let fp = fingerprint_if_present(&record.path)?;
            Ok(Described {
                asset: asset.clone(),
                name: record.display_name,
                kind: format_to_asset_kind(record.format),
                epoch: active.epoch,
                w: meta.as_ref().and_then(|m| m.width).map(u64::from),
                h: meta.as_ref().and_then(|m| m.height).map(u64::from),
                hash: fp.as_ref().map(|f| f.hash.clone()),
                thumb_path: None,
                modified_ms: fp.map(|f| f.mtime_ms),
            })
        })
    }

    fn refresh(&self, link_id: &str) -> Result<Refreshed, LinkError> {
        let active = self.current()?;
        let asset_id = if let Ok(id) = Uuid::parse_str(link_id) {
            id
        } else if let Ok(moniker) = Moniker::parse(link_id) {
            let (_, id) = self.parse_asset_id(&moniker)?;
            id
        } else {
            return Err(LinkError::Unknown(format!(
                "link_id `{link_id}` is neither a UUID nor a moniker"
            )));
        };

        block_on(async move {
            let mut catalog = Catalog::open(&active.catalog_path)
                .await
                .map_err(LinkError::io)?;
            let found = catalog.asset(asset_id).await.map_err(LinkError::io);
            let _ = catalog.close().await;

            let Some((record, state)) = found? else {
                return Err(LinkError::Unknown(format!("asset `{asset_id}` not found")));
            };
            if state.trashed {
                return Ok(Refreshed::new(
                    link_id,
                    active.epoch,
                    FileState::Missing,
                    "",
                    None,
                ));
            }
            let fp = fingerprint_if_present(&record.path)?;
            let file_state = if fp.is_some() {
                FileState::Current
            } else {
                FileState::Missing
            };
            let path_str = record.path.to_string_lossy().into_owned();
            Ok(Refreshed::new(
                link_id,
                active.epoch,
                file_state,
                &path_str,
                fp.as_ref(),
            ))
        })
    }
}

struct HubControlSink {
    active: Arc<RwLock<Option<ActiveIpcCatalog>>>,
}

impl ControlSink for HubControlSink {
    fn submit(&self, method: String, _params: Value) -> Option<std::sync::mpsc::Receiver<Value>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let reply = match method.as_str() {
            "assetcraft.library" => {
                let active = self.active.read().ok().and_then(|g| g.clone());
                match active {
                    Some(lib) => json!({
                        "open": true,
                        "library_id": lib.library_id.to_string(),
                        "name": lib.library_name,
                        "kind": match lib.library_kind {
                            LibraryKind::Linked => "linked",
                            LibraryKind::Managed => "managed",
                        },
                        "epoch": lib.epoch,
                    }),
                    None => json!({ "open": false }),
                }
            }
            _ => json!({
                "ok": false,
                "error": {
                    "code": "unsupported",
                    "message": format!("AssetCraft IPC does not implement `{method}`")
                }
            }),
        };
        let _ = tx.send(reply);
        Some(rx)
    }
}

struct HubActivate;

impl Activate for HubActivate {
    fn activate(
        &self,
        _token: Option<String>,
        _from_pid: Option<u32>,
        _open: Option<Value>,
    ) -> Activation {
        Activation::Requested
    }
}

struct HubFrames;

impl Frames for HubFrames {
    fn open(&self, _params: &Map<String, Value>) -> Result<FrameOpen, LinkError> {
        Err(LinkError::NotReady(
            "AssetCraft is an asset hub and does not stream rendered frames".to_owned(),
        ))
    }

    fn render(&self, _ticket: &str, _header: &Value) -> Result<(Value, Vec<u8>), LinkError> {
        Err(LinkError::NotReady(
            "AssetCraft is an asset hub and does not stream rendered frames".to_owned(),
        ))
    }

    fn close_ticket(&self, _ticket: &str) {}
}

/// Running Craft Link (`craft::ipc`) asset-hub server owned by AssetCraft Desktop (or tests).
pub struct AssetCraftIpcServer {
    active: Arc<RwLock<Option<ActiveIpcCatalog>>>,
    server: Option<Server>,
}

impl AssetCraftIpcServer {
    /// Start an authenticated local-socket Craft Link server.
    /// Pass `Some(runtime)` in isolated tests or `None` to use the standard per-user runtime dir.
    pub fn start(runtime: Option<RuntimeDir>) -> Result<Self, LinkError> {
        let active: Arc<RwLock<Option<ActiveIpcCatalog>>> = Arc::new(RwLock::new(None));
        let provider = Arc::new(CatalogAssetProvider::new(Arc::clone(&active)));
        let sink = Arc::new(HubControlSink {
            active: Arc::clone(&active),
        });
        let config = ServerConfig {
            app: APP_ID.to_owned(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            instance: None,
            runtime,
            tcp_port: None,
            sink,
            activate: Arc::new(HubActivate),
            frames: Arc::new(HubFrames),
        };
        let extensions = Extensions {
            assets: Some(provider),
            caps: vec!["hub".to_owned()],
        };
        let server = Server::start_with(config, extensions)?;
        Ok(Self {
            active,
            server: Some(server),
        })
    }

    pub fn record(&self) -> Option<&InstanceRecord> {
        self.server.as_ref().map(Server::record)
    }

    /// Update the active library exposed to Craft suite peers (`None` when closed).
    pub fn set_active_library(
        &self,
        library_id: Uuid,
        library_name: String,
        library_kind: LibraryKind,
        catalog_path: PathBuf,
    ) {
        let next_epoch = if let Ok(mut guard) = self.active.write() {
            let epoch = guard
                .as_ref()
                .map_or(1, |prev| prev.epoch.saturating_add(1));
            *guard = Some(ActiveIpcCatalog {
                library_id,
                library_name: library_name.clone(),
                library_kind,
                catalog_path,
                epoch,
            });
            epoch
        } else {
            return;
        };
        if let Some(server) = &self.server {
            let _ = server.emit(
                "assetcraft.library_changed",
                json!({
                    "library_id": library_id.to_string(),
                    "name": library_name,
                    "epoch": next_epoch,
                }),
            );
        }
    }

    /// Clear the active library when the user closes it.
    pub fn clear_active_library(&self) {
        if let Ok(mut guard) = self.active.write() {
            *guard = None;
        }
        if let Some(server) = &self.server {
            let _ = server.emit("assetcraft.library_changed", json!({ "open": false }));
        }
    }

    pub fn shutdown(mut self) -> Result<(), LinkError> {
        if let Some(server) = self.server.take() {
            server.shutdown()?;
        }
        Ok(())
    }
}

impl Drop for AssetCraftIpcServer {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            let _ = server.shutdown();
        }
    }
}
