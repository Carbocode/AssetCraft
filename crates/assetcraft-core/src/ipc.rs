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
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tempfile::TempDir;
use uuid::Uuid;

pub const APP_ID: &str = "assetcraft";

/// Build the stable Craft Link moniker for an AssetCraft asset:
/// `craft://assetcraft/<library-uuid>/<kind>/<asset-uuid>`.
pub fn asset_moniker(library_id: Uuid, asset: &Asset) -> Result<Moniker, LinkError> {
    let kind = format_to_moniker_kind(asset.format);
    Moniker::new(APP_ID, &library_id.to_string(), kind, &asset.id.to_string())
}

fn format_to_moniker_kind(format: Format) -> MonikerKind {
    if format.is_video() {
        return MonikerKind::Sequence;
    }
    match format {
        Format::Svg | Format::Eps | Format::VectorCraft | Format::Dxf | Format::Dwg => {
            MonikerKind::Vector
        }
        Format::Gif | Format::Aep | Format::Aepx | Format::Lottie | Format::DotLottie => {
            MonikerKind::Sequence
        }
        _ => MonikerKind::Image,
    }
}

fn format_to_asset_kind(format: Format) -> AssetKind {
    if format.is_video() {
        return AssetKind::Sequence;
    }
    match format {
        Format::Svg | Format::Eps | Format::VectorCraft | Format::Dxf | Format::Dwg => {
            AssetKind::Vector
        }
        Format::Gif | Format::Aep | Format::Aepx | Format::Lottie | Format::DotLottie => {
            AssetKind::Sequence
        }
        _ => AssetKind::Still,
    }
}

fn require_utf8_path(path: &Path) -> Result<String, LinkError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| LinkError::Io("asset file path is not valid UTF-8".to_owned()))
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

struct TrackedLinkState {
    last_hash: String,
    last_epoch: u64,
    /// Keeps materialized Managed asset files (primary + companion resources) alive while peers read them.
    materialized_dir: Option<TempDir>,
    materialized_path: Option<PathBuf>,
}

/// Thread-safe `craft::ipc::server::Assets` implementation backed by AssetCraft's SQLite catalog.
pub struct CatalogAssetProvider {
    active: Arc<RwLock<Option<ActiveIpcCatalog>>>,
    epoch_counter: Arc<AtomicU64>,
    tracked: Mutex<HashMap<(Uuid, Uuid), TrackedLinkState>>,
}

impl CatalogAssetProvider {
    pub fn new(active: Arc<RwLock<Option<ActiveIpcCatalog>>>) -> Self {
        let initial_epoch = active
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|a| a.epoch))
            .unwrap_or(0);
        Self::with_epoch_counter(active, Arc::new(AtomicU64::new(initial_epoch)))
    }

    fn with_epoch_counter(
        active: Arc<RwLock<Option<ActiveIpcCatalog>>>,
        epoch_counter: Arc<AtomicU64>,
    ) -> Self {
        Self {
            active,
            epoch_counter,
            tracked: Mutex::new(HashMap::new()),
        }
    }

    fn next_epoch(&self) -> u64 {
        self.epoch_counter.fetch_add(1, Ordering::AcqRel) + 1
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

    /// Validate a moniker against one already-snapshotted active catalog, so callers can bind
    /// validation and lookup to the same library even if Desktop switches meanwhile.
    fn asset_id_for_moniker(
        moniker: &Moniker,
        active: &ActiveIpcCatalog,
    ) -> Result<Uuid, LinkError> {
        if moniker.app() != APP_ID {
            return Err(LinkError::Unknown(format!(
                "moniker app `{}` is not `{APP_ID}`",
                moniker.app()
            )));
        }
        let doc_id = Uuid::parse_str(moniker.doc()).map_err(|_| {
            LinkError::Unknown("moniker doc is not a valid library UUID".to_owned())
        })?;
        if doc_id != active.library_id {
            return Err(LinkError::Unknown(format!(
                "library `{doc_id}` is not the active library"
            )));
        }
        Uuid::parse_str(moniker.id())
            .map_err(|_| LinkError::Unknown("moniker id is not a valid asset UUID".to_owned()))
    }

    fn parse_asset_id(&self, moniker: &Moniker) -> Result<(ActiveIpcCatalog, Uuid), LinkError> {
        let active = self.current()?;
        let asset_id = Self::asset_id_for_moniker(moniker, &active)?;
        Ok((active, asset_id))
    }

    /// Resolve the readable on-disk path for an asset, materializing Managed assets with their
    /// companion resources into a kept-alive temp directory when applicable.
    async fn resolve_readable_path(
        &self,
        catalog: &mut Catalog,
        active: &ActiveIpcCatalog,
        record: &Asset,
        source_hash: &str,
    ) -> Result<(PathBuf, Option<TempDir>), LinkError> {
        if active.library_kind != LibraryKind::Managed {
            return Ok((record.path.clone(), None));
        }
        // Reuse an existing materialization if the primary content hash is unchanged and still on disk.
        {
            let guard = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = guard.get(&(active.library_id, record.id))
                && prev.last_hash == source_hash
                && let Some(ref mat_path) = prev.materialized_path
                && mat_path.is_file()
            {
                return Ok((mat_path.clone(), None));
            }
        }
        let tmp = tempfile::Builder::new()
            .prefix("assetcraft-ipc-")
            .tempdir()
            .map_err(LinkError::io)?;
        let bundle_dir = tmp.path().join("asset");
        match catalog
            .materialize_managed_asset(record.id, &bundle_dir)
            .await
            .map_err(LinkError::io)?
        {
            Some(primary_path) => Ok((primary_path, Some(tmp))),
            None => Ok((record.path.clone(), None)),
        }
    }
    /// Extended `asset.describe` payload including provenance (C2PA / AI generation) and
    /// per-asset license metadata (exposed over `assetcraft.asset.describe`, since
    /// `craft::ipc::asset::Described` has a fixed upstream schema).
    pub fn describe_extended(&self, asset: &Moniker) -> Result<Value, LinkError> {
        let (active, asset_id) = self.parse_asset_id(asset)?;
        block_on(async move {
            let mut catalog = Catalog::open_read_only(&active.catalog_path)
                .await
                .map_err(LinkError::io)?;
            let found = catalog.asset(asset_id).await.map_err(LinkError::io);
            let (meta, provenance, license) = if found.as_ref().is_ok_and(Option::is_some) {
                let meta = catalog.asset_meta(asset_id).await.map_err(LinkError::io);
                let provenance = catalog
                    .asset_provenance(asset_id)
                    .await
                    .map_err(LinkError::io);
                let license = catalog.asset_license(asset_id).await.map_err(LinkError::io);
                (meta, provenance, license)
            } else {
                (Ok(None), Ok(None), Ok(crate::AssetLicense::default()))
            };
            let _ = catalog.close().await;

            let Some((record, state)) = found? else {
                return Err(LinkError::Unknown(format!("asset `{asset_id}` not found")));
            };
            if state.trashed {
                return Err(LinkError::Unknown(format!("asset `{asset_id}` is trashed")));
            }
            let meta = meta?;
            let provenance = provenance?;
            let license = license?;
            let fp = fingerprint_if_present(&record.path)?;
            let epoch = self
                .tracked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(active.library_id, asset_id))
                .map_or(active.epoch, |t| t.last_epoch.max(active.epoch));
            let base = Described {
                asset: asset.clone(),
                name: record.display_name,
                kind: format_to_asset_kind(record.format),
                epoch,
                w: meta.as_ref().and_then(|m| m.width).map(u64::from),
                h: meta.as_ref().and_then(|m| m.height).map(u64::from),
                hash: fp.as_ref().map(|f| f.hash.clone()),
                thumb_path: None,
                modified_ms: fp.map(|f| f.mtime_ms),
            };
            let mut val = serde_json::to_value(base)
                .map_err(|e| LinkError::Io(format!("failed to serialize describe payload: {e}")))?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert(
                    "provenance".to_owned(),
                    serde_json::to_value(provenance).unwrap_or(Value::Null),
                );
                obj.insert(
                    "license".to_owned(),
                    if license.is_empty() {
                        Value::Null
                    } else {
                        serde_json::to_value(license).unwrap_or(Value::Null)
                    },
                );
            }
            Ok(val)
        })
    }
}

impl Assets for CatalogAssetProvider {
    fn resolve(&self, asset: &Moniker) -> Result<Resolved, LinkError> {
        let (active, asset_id) = self.parse_asset_id(asset)?;
        block_on(async move {
            let mut catalog = Catalog::open_read_only(&active.catalog_path)
                .await
                .map_err(LinkError::io)?;
            let found = catalog.asset(asset_id).await.map_err(LinkError::io);
            let Some((record, state)) = found? else {
                let _ = catalog.close().await;
                return Err(LinkError::Unknown(format!("asset `{asset_id}` not found")));
            };
            if state.trashed || !record.path.is_file() {
                let _ = catalog.close().await;
                return Err(LinkError::Unknown(format!(
                    "asset `{asset_id}` is unavailable"
                )));
            }
            let source_fp = fingerprint(&record.path)?;
            let (resolved_path, new_temp) = self
                .resolve_readable_path(&mut catalog, &active, &record, &source_fp.hash)
                .await?;
            let _ = catalog.close().await;
            let fp = if resolved_path == record.path {
                source_fp
            } else {
                fingerprint(&resolved_path)?
            };
            let (epoch, final_path) = {
                let mut guard = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
                let key = (active.library_id, asset_id);
                let (epoch, existing_dir, existing_path) = match guard.remove(&key) {
                    Some(prev) if prev.last_hash == fp.hash => (
                        prev.last_epoch.max(active.epoch),
                        prev.materialized_dir,
                        prev.materialized_path,
                    ),
                    Some(_) => (self.next_epoch(), None, None),
                    None => (active.epoch, None, None),
                };
                // Preserve any already-published live materialization for the same hash so
                // concurrent resolve calls never delete a peer's returned path.
                let (mat_dir, mat_path, chosen_path) = match (existing_dir, existing_path) {
                    (Some(dir), Some(path)) if path.is_file() => {
                        let chosen = path.clone();
                        (Some(dir), Some(path), chosen)
                    }
                    _ => match new_temp {
                        Some(dir) => {
                            let chosen = resolved_path.clone();
                            (Some(dir), Some(resolved_path.clone()), chosen)
                        }
                        None => (None, None, resolved_path.clone()),
                    },
                };
                guard.insert(
                    key,
                    TrackedLinkState {
                        last_hash: fp.hash.clone(),
                        last_epoch: epoch,
                        materialized_dir: mat_dir,
                        materialized_path: mat_path,
                    },
                );
                (epoch, chosen_path)
            };
            // The retained peer materialization can differ from the one just fingerprinted.
            // Report metadata for the path actually returned to the caller.
            let fp = if final_path != resolved_path {
                fingerprint(&final_path)?
            } else {
                fp
            };
            let path_str = require_utf8_path(&final_path)?;
            Ok(Resolved::from_fingerprint(
                asset.clone(),
                &path_str,
                epoch,
                &fp,
            ))
        })
    }

    fn describe(&self, asset: &Moniker) -> Result<Described, LinkError> {
        let (active, asset_id) = self.parse_asset_id(asset)?;
        block_on(async move {
            let mut catalog = Catalog::open_read_only(&active.catalog_path)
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
            let epoch = self
                .tracked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(active.library_id, asset_id))
                .map_or(active.epoch, |t| t.last_epoch.max(active.epoch));
            Ok(Described {
                asset: asset.clone(),
                name: record.display_name,
                kind: format_to_asset_kind(record.format),
                epoch,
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
            Self::asset_id_for_moniker(&moniker, &active)?
        } else {
            return Err(LinkError::Unknown(format!(
                "link_id `{link_id}` is neither a UUID nor a moniker"
            )));
        };

        block_on(async move {
            let mut catalog = Catalog::open_read_only(&active.catalog_path)
                .await
                .map_err(LinkError::io)?;
            let found = catalog.asset(asset_id).await.map_err(LinkError::io);
            let Some((record, state)) = found? else {
                let _ = catalog.close().await;
                return Err(LinkError::Unknown(format!("asset `{asset_id}` not found")));
            };
            if state.trashed {
                let _ = catalog.close().await;
                return Ok(Refreshed::new(
                    link_id,
                    active.epoch,
                    FileState::Missing,
                    "",
                    None,
                ));
            }
            let Some(source_fp) = fingerprint_if_present(&record.path)? else {
                let _ = catalog.close().await;
                return Ok(Refreshed::new(
                    link_id,
                    active.epoch,
                    FileState::Missing,
                    "",
                    None,
                ));
            };
            let (resolved_path, new_temp) = self
                .resolve_readable_path(&mut catalog, &active, &record, &source_fp.hash)
                .await?;
            let _ = catalog.close().await;
            let Some(fp) = (if resolved_path == record.path {
                Some(source_fp)
            } else {
                fingerprint_if_present(&resolved_path)?
            }) else {
                return Ok(Refreshed::new(
                    link_id,
                    active.epoch,
                    FileState::Missing,
                    "",
                    None,
                ));
            };
            let (file_state, epoch, final_path) = {
                let mut guard = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
                let key = (active.library_id, asset_id);
                let (state, epoch, existing_dir, existing_path) = match guard.remove(&key) {
                    Some(prev) if prev.last_hash == fp.hash => (
                        FileState::Current,
                        prev.last_epoch.max(active.epoch),
                        prev.materialized_dir,
                        prev.materialized_path,
                    ),
                    Some(_) => (FileState::Modified, self.next_epoch(), None, None),
                    None => (FileState::Current, active.epoch, None, None),
                };
                let (mat_dir, mat_path, chosen_path) = match (existing_dir, existing_path) {
                    (Some(dir), Some(path)) if path.is_file() => {
                        let chosen = path.clone();
                        (Some(dir), Some(path), chosen)
                    }
                    _ => match new_temp {
                        Some(dir) => {
                            let chosen = resolved_path.clone();
                            (Some(dir), Some(resolved_path.clone()), chosen)
                        }
                        None => (None, None, resolved_path.clone()),
                    },
                };
                guard.insert(
                    key,
                    TrackedLinkState {
                        last_hash: fp.hash.clone(),
                        last_epoch: epoch,
                        materialized_dir: mat_dir,
                        materialized_path: mat_path,
                    },
                );
                (state, epoch, chosen_path)
            };
            // The retained peer materialization can differ from the one just fingerprinted.
            let final_fp = if final_path != resolved_path {
                match fingerprint_if_present(&final_path)? {
                    Some(fp) => fp,
                    None => {
                        return Ok(Refreshed::new(link_id, epoch, FileState::Missing, "", None));
                    }
                }
            } else {
                fp
            };
            let path_str = require_utf8_path(&final_path)?;
            Ok(Refreshed::new(
                link_id,
                epoch,
                file_state,
                &path_str,
                Some(&final_fp),
            ))
        })
    }
}

struct HubControlSink {
    active: Arc<RwLock<Option<ActiveIpcCatalog>>>,
    provider: Arc<CatalogAssetProvider>,
}

impl ControlSink for HubControlSink {
    fn submit(&self, method: String, params: Value) -> Option<std::sync::mpsc::Receiver<Value>> {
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
            "assetcraft.asset.describe" => {
                let provider = Arc::clone(&self.provider);
                let raw_moniker = params
                    .get("asset")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let spawned = std::thread::Builder::new()
                    .name("assetcraft-ipc-describe".to_owned())
                    .spawn(move || {
                        let reply = match raw_moniker
                            .as_deref()
                            .ok_or_else(|| {
                                LinkError::BadParams("missing `asset` moniker".to_owned())
                            })
                            .and_then(|m| {
                                Moniker::parse(m).map_err(|e| {
                                    LinkError::BadParams(format!("invalid moniker: {e}"))
                                })
                            })
                            .and_then(|moniker| provider.describe_extended(&moniker))
                        {
                            Ok(described) => described,
                            Err(err) => json!({
                                "ok": false,
                                "error": {
                                    "code": "asset_describe_error",
                                    "message": err.to_string()
                                }
                            }),
                        };
                        let _ = tx.send(reply);
                    });
                return spawned.ok().map(|_| rx);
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
    epoch_counter: Arc<AtomicU64>,
    provider: Arc<CatalogAssetProvider>,
    server: Option<Server>,
}

impl AssetCraftIpcServer {
    /// Start an authenticated local-socket Craft Link server.
    /// Pass `Some(runtime)` in isolated tests or `None` to use the standard per-user runtime dir.
    pub fn start(runtime: Option<RuntimeDir>) -> Result<Self, LinkError> {
        let active: Arc<RwLock<Option<ActiveIpcCatalog>>> = Arc::new(RwLock::new(None));
        let epoch_counter = Arc::new(AtomicU64::new(0));
        let provider = Arc::new(CatalogAssetProvider::with_epoch_counter(
            Arc::clone(&active),
            Arc::clone(&epoch_counter),
        ));
        let sink = Arc::new(HubControlSink {
            active: Arc::clone(&active),
            provider: Arc::clone(&provider),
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
        let provider_for_assets = Arc::clone(&provider);
        let extensions = Extensions {
            assets: Some(provider_for_assets),
            caps: vec!["hub".to_owned()],
        };
        let server = Server::start_with(config, extensions)?;
        Ok(Self {
            active,
            epoch_counter,
            provider,
            server: Some(server),
        })
    }

    /// Directly evaluate the extended `assetcraft.asset.describe` payload for an asset moniker.
    pub fn describe_asset_extended(&self, asset: &Moniker) -> Result<Value, LinkError> {
        self.provider.describe_extended(asset)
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
            let epoch = self.epoch_counter.fetch_add(1, Ordering::AcqRel) + 1;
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
