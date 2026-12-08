use super::manifest::{
    ExtensionError, ExtensionPermission, InstalledExtension, asset_kind_for_format,
    compute_installation_fingerprint, validate_api_version,
};
use super::protocol::{
    ActionExecutionReport, ActionRunResult, AssetMetadataUpdate, ExtensionAssetInput,
    ExtensionProgress, InitializeResponse, JsonRpcIncoming, JsonRpcRequest, ProducedFileSpec,
    SourceAuthStart, SourceAuthStatus, SourceDownloadResult, SourceImportReport,
    SourceSearchResult, initialize_params,
};
use crate::{Added, Catalog, CatalogRootPin, LibraryKind, LicenseUpdate, MetadataEdit};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;

const MAX_RPC_LINE_BYTES: usize = 8 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 64 * 1024;
const POLL_SLICE: Duration = Duration::from_millis(100);
const SHORT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const LONG_RPC_TIMEOUT: Duration = Duration::from_secs(120);
const EXIT_GRACE_PERIOD: Duration = Duration::from_millis(500);

enum StdoutEvent {
    Line(String),
    Eof,
    Error(ExtensionError),
}

struct ExtensionSession {
    child: Child,
    stdin_tx: Option<mpsc::SyncSender<Vec<u8>>>,
    stdin_ack_rx: Receiver<Result<(), std::io::Error>>,
    stdout_rx: Receiver<StdoutEvent>,
    stderr_rx: Option<Receiver<String>>,
    next_id: u64,
}

impl ExtensionSession {
    fn spawn(ext: &InstalledExtension, cancel: &AtomicBool) -> Result<Self, ExtensionError> {
        if !ext.enabled {
            return Err(ExtensionError::Disabled(ext.manifest.id.clone()));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(ExtensionError::Cancelled);
        }
        // Recheck the installation fingerprint immediately before launching so a swap on disk
        // after discovery cannot execute unapproved code.
        let current_fp = compute_installation_fingerprint(&ext.dir, &ext.manifest)
            .map_err(ExtensionError::InvalidManifest)?;
        if current_fp != ext.fingerprint {
            return Err(ExtensionError::PermissionDenied(format!(
                "Extension `{}` files changed on disk since approval; reload and re-enable it",
                ext.manifest.id
            )));
        }
        let (cmd, args) = ext
            .manifest
            .entrypoint
            .resolve_for_current_os(&ext.dir)
            .map_err(ExtensionError::InvalidManifest)?;

        let mut command = Command::new(&cmd);
        command
            .args(&args)
            .current_dir(&ext.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command.spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| ExtensionError::Protocol("Extension stdin unavailable".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ExtensionError::Protocol("Extension stdout unavailable".to_owned()))?;
        let stderr = child.stderr.take();

        let (stdin_tx, stdin_rx) = mpsc::sync_channel::<Vec<u8>>(1);
        let (stdin_ack_tx, stdin_ack_rx) = mpsc::sync_channel::<Result<(), std::io::Error>>(1);
        thread::spawn(move || {
            while let Ok(bytes) = stdin_rx.recv() {
                let res = stdin.write_all(&bytes).and_then(|_| stdin.flush());
                let failed = res.is_err();
                if stdin_ack_tx.send(res).is_err() || failed {
                    break;
                }
            }
        });

        let (stdout_tx, stdout_rx) = mpsc::sync_channel(64);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_bounded_line(&mut reader, MAX_RPC_LINE_BYTES) {
                    Ok(Some(line)) => {
                        if stdout_tx.send(StdoutEvent::Line(line)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {
                        let _ = stdout_tx.send(StdoutEvent::Eof);
                        break;
                    }
                    Err(err) => {
                        let _ = stdout_tx.send(StdoutEvent::Error(err));
                        break;
                    }
                }
            }
        });

        let stderr_rx = stderr.map(|mut pipe| {
            let (tx, rx) = mpsc::sync_channel(1);
            thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while let Ok(read) = pipe.read(&mut chunk) {
                    if read == 0 {
                        break;
                    }
                    if buf.len() < MAX_STDERR_BYTES {
                        let remaining = MAX_STDERR_BYTES - buf.len();
                        buf.extend_from_slice(&chunk[..read.min(remaining)]);
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
            });
            rx
        });

        let mut session = Self {
            child,
            stdin_tx: Some(stdin_tx),
            stdin_ack_rx,
            stdout_rx,
            stderr_rx,
            next_id: 1,
        };

        let settings = ext.effective_settings();
        let init_resp: InitializeResponse = session.call(
            "initialize",
            initialize_params(&settings),
            cancel,
            SHORT_RPC_TIMEOUT,
            &mut |_| {},
        )?;
        validate_api_version(&init_resp.api_version).map_err(|msg| {
            ExtensionError::Protocol(format!("Extension `initialize` handshake rejected: {msg}"))
        })?;
        Ok(session)
    }

    fn call<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
        cancel: &AtomicBool,
        timeout: Duration,
        on_progress: &mut dyn FnMut(ExtensionProgress),
    ) -> Result<T, ExtensionError> {
        if cancel.load(Ordering::Relaxed) {
            let _ = self.child.kill();
            return Err(ExtensionError::Cancelled);
        }
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);

        let deadline = Instant::now() + timeout;
        let request = JsonRpcRequest {
            jsonrpc: "2.0",
            id,
            method,
            params,
        };
        let mut encoded = serde_json::to_vec(&request)?;
        encoded.push(b'\n');

        let Some(tx) = self.stdin_tx.as_ref() else {
            return Err(ExtensionError::Protocol(
                "Extension stdin closed".to_owned(),
            ));
        };
        if tx.send(encoded).is_err() {
            return Err(ExtensionError::Protocol(
                "Extension stdin writer terminated".to_owned(),
            ));
        }
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = self.child.kill();
                return Err(ExtensionError::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                let _ = self.child.kill();
                return Err(ExtensionError::Protocol(format!(
                    "Extension timed out while sending `{method}`"
                )));
            }
            let wait_for = (deadline - now).min(POLL_SLICE);
            match self.stdin_ack_rx.recv_timeout(wait_for) {
                Ok(Ok(())) => break,
                Ok(Err(err)) => {
                    let _ = self.child.kill();
                    return Err(ExtensionError::Io(err));
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    let _ = self.child.kill();
                    return Err(ExtensionError::Protocol(
                        "Extension stdin closed while sending request".to_owned(),
                    ));
                }
            }
        }

        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = self.child.kill();
                return Err(ExtensionError::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                let _ = self.child.kill();
                return Err(ExtensionError::Protocol(format!(
                    "Extension timed out waiting for `{method}`"
                )));
            }
            let wait_for = (deadline - now).min(POLL_SLICE);
            let event = match self.stdout_rx.recv_timeout(wait_for) {
                Ok(ev) => ev,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => StdoutEvent::Eof,
            };

            let line = match event {
                StdoutEvent::Line(line) => line,
                StdoutEvent::Error(err) => {
                    let _ = self.child.kill();
                    return Err(err);
                }
                StdoutEvent::Eof => {
                    let status = self.bounded_shutdown();
                    let stderr = self.take_stderr_bounded();
                    return Err(ExtensionError::ProcessFailed {
                        exit_code: status,
                        stderr,
                    });
                }
            };

            if cancel.load(Ordering::Relaxed) {
                let _ = self.child.kill();
                return Err(ExtensionError::Cancelled);
            }

            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let msg: JsonRpcIncoming = serde_json::from_str(trimmed).map_err(|err| {
                ExtensionError::Protocol(format!("Invalid JSON-RPC line from extension: {err}"))
            })?;

            if msg.id.is_none() {
                if msg.method.as_deref() == Some("notifications/progress")
                    && let Some(params) = msg.params
                    && let Ok(progress) = serde_json::from_value::<ExtensionProgress>(params)
                {
                    on_progress(progress);
                }
                continue;
            }

            if msg.id != Some(id) {
                continue;
            }

            if let Some(err) = msg.error {
                return Err(ExtensionError::Protocol(format!(
                    "Extension error ({}): {}",
                    err.code, err.message
                )));
            }
            let result = msg.result.unwrap_or(Value::Null);
            return serde_json::from_value(result).map_err(|err| {
                ExtensionError::Protocol(format!("Unexpected response for `{method}`: {err}"))
            });
        }
    }

    /// Wait briefly for the child to exit after stdout closes, then force-terminate so a
    /// misbehaving child can never block the host indefinitely.
    fn bounded_shutdown(&mut self) -> Option<i32> {
        let deadline = Instant::now() + EXIT_GRACE_PERIOD;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return status.code(),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = self.child.kill();
                        return self.child.wait().ok().and_then(|s| s.code());
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => return None,
            }
        }
    }

    fn take_stderr_bounded(&mut self) -> String {
        self.stderr_rx
            .take()
            .and_then(|rx| rx.recv_timeout(Duration::from_millis(200)).ok())
            .unwrap_or_default()
    }
}

impl Drop for ExtensionSession {
    fn drop(&mut self) {
        self.stdin_tx = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, ExtensionError> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(pos) > max_bytes {
                return Err(ExtensionError::Protocol(format!(
                    "Extension response exceeded {max_bytes} bytes"
                )));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            break;
        }
        let len = available.len();
        if buf.len().saturating_add(len) > max_bytes {
            return Err(ExtensionError::Protocol(format!(
                "Extension response exceeded {max_bytes} bytes"
            )));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
    String::from_utf8(buf).map(Some).map_err(|err| {
        ExtensionError::Protocol(format!("Non-UTF-8 response from extension: {err}"))
    })
}

/// Resolve and validate a file reported by an extension so it is strictly contained inside `staging_root`.
fn resolve_staged_file(staging_root: &Path, reported: &str) -> Result<PathBuf, ExtensionError> {
    let trimmed = reported.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(ExtensionError::Protocol(
            "Extension reported an empty or invalid file path".to_owned(),
        ));
    }
    let canon_root = fs::canonicalize(staging_root)?;
    let raw = PathBuf::from(trimmed);
    let candidate = if raw.is_absolute() {
        raw
    } else {
        staging_root.join(raw)
    };
    let canon = fs::canonicalize(&candidate).map_err(|err| {
        ExtensionError::Protocol(format!(
            "Extension produced file `{trimmed}` could not be resolved: {err}"
        ))
    })?;
    if !canon.starts_with(&canon_root) || !canon.is_file() {
        return Err(ExtensionError::PermissionDenied(format!(
            "Extension produced file `{trimmed}` escapes staging directory or is not a file"
        )));
    }
    Ok(canon)
}

/// Temporarily rename a staged file in place (inside its own staging directory) to `desired_name`
/// so `Catalog::add` records the friendly display name while keeping all sibling companion
/// resources (e.g. `.bin`, `.mtl`, textures) intact in the same folder. Restores or removes the
/// renamed path on drop so subsequent items with the same friendly name do not collide.
struct ManagedImportNameGuard {
    original: PathBuf,
    active: PathBuf,
    renamed: bool,
}

impl ManagedImportNameGuard {
    fn prepare(staged: &Path, desired_name: Option<&str>) -> Result<Self, ExtensionError> {
        let Some(raw) = desired_name.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self {
                original: staged.to_path_buf(),
                active: staged.to_path_buf(),
                renamed: false,
            });
        };
        let Some(safe_name) = Path::new(raw)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        else {
            return Ok(Self {
                original: staged.to_path_buf(),
                active: staged.to_path_buf(),
                renamed: false,
            });
        };
        if staged.file_name().and_then(|n| n.to_str()) == Some(safe_name) {
            return Ok(Self {
                original: staged.to_path_buf(),
                active: staged.to_path_buf(),
                renamed: false,
            });
        }
        let Some(parent) = staged.parent() else {
            return Ok(Self {
                original: staged.to_path_buf(),
                active: staged.to_path_buf(),
                renamed: false,
            });
        };
        let target = parent.join(safe_name);
        if target.exists() {
            // Never overwrite a sibling companion resource or another staged file.
            return Ok(Self {
                original: staged.to_path_buf(),
                active: staged.to_path_buf(),
                renamed: false,
            });
        }
        fs::rename(staged, &target)?;
        Ok(Self {
            original: staged.to_path_buf(),
            active: target,
            renamed: true,
        })
    }

    fn path(&self) -> &Path {
        &self.active
    }
}

impl Drop for ManagedImportNameGuard {
    fn drop(&mut self) {
        if self.renamed && self.active.exists() && !self.original.exists() {
            let _ = fs::rename(&self.active, &self.original);
        }
    }
}

/// Exclusively copy `src` into `dest_dir` via a pinned directory handle with `create_new` +
/// no-follow semantics so concurrent runs never overwrite each other.
fn copy_unique_into_dir(
    src: &Path,
    dest_dir: &Path,
    desired_name: Option<&str>,
) -> Result<(CatalogRootPin, PathBuf, String), ExtensionError> {
    fs::create_dir_all(dest_dir)?;
    let pin = CatalogRootPin::open(dest_dir)?;
    let (full_path, file_name) = pin.copy_unique_file_from(src, desired_name)?;
    Ok((pin, full_path, file_name))
}

async fn apply_produced_metadata(
    catalog: &mut Catalog,
    asset_id: Uuid,
    spec: &ProducedFileSpec,
) -> Result<(), ExtensionError> {
    if !spec.tags.is_empty() {
        let mut valid_tags = Vec::new();
        for tag in &spec.tags {
            let trimmed = tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            match catalog.create_tag(trimmed).await {
                Ok(()) | Err(crate::Error::TagExists) => valid_tags.push(trimmed.to_owned()),
                Err(err) => return Err(err.into()),
            }
        }
        if !valid_tags.is_empty() {
            catalog
                .edit_metadata(
                    &[asset_id],
                    &MetadataEdit::Tags {
                        add: valid_tags,
                        remove: Vec::new(),
                    },
                )
                .await?;
        }
    }
    if let Some(url) = spec
        .source_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        catalog
            .edit_metadata(&[asset_id], &MetadataEdit::SourceUrl(url.to_owned()))
            .await?;
    }
    if let Some(notes) = spec
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        catalog
            .edit_metadata(&[asset_id], &MetadataEdit::Notes(notes.to_owned()))
            .await?;
    }
    if let Some(license) = spec
        .license
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let update = LicenseUpdate {
            license_id: Some(license.to_owned()),
            ..LicenseUpdate::default()
        };
        catalog.update_asset_license(asset_id, &update).await?;
    }
    Ok(())
}

/// Execute an extension `action` against selected assets in `catalog`.
///
/// - **Linked libraries:** passes live asset paths; any produced files are copied atomically
///   alongside the original asset (or through `pinned_linked_output` / `linked_output_dir` if
///   provided) with collision-safe names and linked into the catalog.
/// - **Managed libraries:** materializes selected assets into a temporary directory, then
///   imports any produced files directly into the Managed `.assetcraft` package.
#[allow(clippy::too_many_arguments)]
pub async fn run_extension_action_on_catalog(
    catalog: &mut Catalog,
    ext: &InstalledExtension,
    action_id: &str,
    asset_ids: &[Uuid],
    options: BTreeMap<String, Value>,
    linked_output_dir: Option<&Path>,
    pinned_linked_output: Option<&CatalogRootPin>,
    pinned_linked_outputs: Option<&HashMap<Uuid, CatalogRootPin>>,
    cancel: Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(ExtensionProgress),
) -> Result<ActionExecutionReport, ExtensionError> {
    if !ext.enabled {
        return Err(ExtensionError::Disabled(ext.manifest.id.clone()));
    }
    let action = ext.manifest.action(action_id).ok_or_else(|| {
        ExtensionError::NotFound(format!(
            "Action `{action_id}` not found in extension `{}`",
            ext.manifest.id
        ))
    })?;
    if !asset_ids.is_empty() && !ext.manifest.has_permission(ExtensionPermission::ReadAssets) {
        return Err(ExtensionError::PermissionDenied(format!(
            "Extension `{}` does not declare `read_assets` permission",
            ext.manifest.id
        )));
    }
    if asset_ids.len() > 1 && !action.accepts.multi {
        return Err(ExtensionError::Protocol(format!(
            "Action `{action_id}` only accepts a single asset at a time"
        )));
    }

    let library_kind = catalog.library().kind;
    let org = catalog.organization().await?;
    let categories_map: HashMap<Uuid, String> = catalog
        .categories()
        .await?
        .into_iter()
        .map(|c| (c.id, c.name))
        .collect();

    let input_staging = if library_kind == LibraryKind::Managed && !asset_ids.is_empty() {
        Some(
            tempfile::Builder::new()
                .prefix("assetcraft-ext-in-")
                .tempdir()?,
        )
    } else {
        None
    };
    let output_staging = tempfile::Builder::new()
        .prefix("assetcraft-ext-out-")
        .tempdir()?;

    let mut asset_inputs = Vec::with_capacity(asset_ids.len());
    let mut original_parents: HashMap<Uuid, PathBuf> = HashMap::new();
    let mut first_parent: Option<PathBuf> = None;

    for &id in asset_ids {
        let Some((asset, _state)) = catalog.asset(id).await? else {
            return Err(ExtensionError::NotFound(format!("Asset `{id}` not found")));
        };
        if let Some(parent) = asset.path.parent() {
            let parent_buf = parent.to_path_buf();
            if first_parent.is_none() {
                first_parent = Some(parent_buf.clone());
            }
            original_parents.insert(id, parent_buf);
        }
        let readable_path = match (&input_staging, library_kind) {
            (Some(stage), LibraryKind::Managed) => {
                let slot = stage.path().join(id.to_string());
                catalog
                    .materialize_managed_asset(id, &slot)
                    .await?
                    .unwrap_or(asset.path.clone())
            }
            _ => asset.path.clone(),
        };
        let details = org.assets.get(&id);
        let tags = details.map(|d| d.tags.clone()).unwrap_or_default();
        let categories = details
            .map(|d| {
                d.categories
                    .iter()
                    .filter_map(|cid| categories_map.get(cid).cloned())
                    .collect()
            })
            .unwrap_or_default();
        let license = details
            .map(|d| d.license.license_id.clone())
            .filter(|s| !s.is_empty());
        let source_url = details
            .map(|d| d.source_url.clone())
            .filter(|s| !s.is_empty());
        let notes = details.map(|d| d.notes.clone()).unwrap_or_default();

        asset_inputs.push(ExtensionAssetInput {
            id: id.to_string(),
            name: asset.display_name,
            path: readable_path.to_string_lossy().into_owned(),
            kind: asset_kind_for_format(asset.format).to_owned(),
            format: asset.format.as_str().to_owned(),
            tags,
            categories,
            license,
            source_url,
            notes,
        });
    }

    let params = json!({
        "action_id": action_id,
        "assets": asset_inputs,
        "options": options,
        "output_dir": output_staging.path().to_string_lossy(),
    });

    let mut session = ExtensionSession::spawn(ext, cancel.as_ref())?;
    let run_result: ActionRunResult = session.call(
        "action/run",
        params,
        cancel.as_ref(),
        LONG_RPC_TIMEOUT,
        on_progress,
    )?;
    drop(session);

    // Preflight-validate EVERY metadata update and produced file BEFORE mutating the catalog
    // or copying files to disk, so a malformed/unauthorized item cannot leave partial edits.
    let mut validated_updates: Vec<(Uuid, &AssetMetadataUpdate)> =
        Vec::with_capacity(run_result.metadata_updates.len());
    if !run_result.metadata_updates.is_empty() {
        if !ext
            .manifest
            .has_permission(ExtensionPermission::WriteMetadata)
        {
            return Err(ExtensionError::PermissionDenied(format!(
                "Extension `{}` returned metadata updates without declaring `write_metadata` permission",
                ext.manifest.id
            )));
        }
        let allowed_ids: HashSet<Uuid> = asset_ids.iter().copied().collect();
        for update in &run_result.metadata_updates {
            let target_id = Uuid::parse_str(update.asset_id.trim()).map_err(|_| {
                ExtensionError::Protocol(format!(
                    "Invalid asset_id `{}` in metadata_updates",
                    update.asset_id
                ))
            })?;
            if !allowed_ids.contains(&target_id) {
                return Err(ExtensionError::PermissionDenied(format!(
                    "Extension attempted to modify unselected asset `{target_id}`"
                )));
            }
            validated_updates.push((target_id, update));
        }
    }

    let mut validated_files: Vec<(PathBuf, &ProducedFileSpec)> =
        Vec::with_capacity(run_result.produced_files.len());
    if !run_result.produced_files.is_empty() {
        if !action.produces_files {
            return Err(ExtensionError::PermissionDenied(format!(
                "Action `{action_id}` in `{}` produced files without declaring `produces_files: true`",
                ext.manifest.id
            )));
        }
        if !ext
            .manifest
            .has_permission(ExtensionPermission::ProduceFiles)
        {
            return Err(ExtensionError::PermissionDenied(format!(
                "Extension `{}` produced files without declaring `produce_files` permission",
                ext.manifest.id
            )));
        }
        for spec in &run_result.produced_files {
            let staged = resolve_staged_file(output_staging.path(), &spec.path)?;
            validated_files.push((staged, spec));
        }
    }

    let mut report = ActionExecutionReport {
        message: run_result.message,
        imported_asset_ids: Vec::new(),
        updated_asset_ids: Vec::new(),
        saved_paths: Vec::new(),
        rejected_files: Vec::new(),
    };

    for (target_id, update) in validated_updates {
        apply_asset_metadata_update(catalog, target_id, update).await?;
        report.updated_asset_ids.push(target_id);
    }

    let first_asset_id = asset_ids.first().copied();
    for (staged, spec) in validated_files {
        let mut owned_pin: Option<CatalogRootPin> = None;
        let mut pinned_ref: Option<&CatalogRootPin> = None;
        let mut pinned_file_name: Option<String> = None;
        let mut _managed_name_guard: Option<ManagedImportNameGuard> = None;
        let import_path = match library_kind {
            LibraryKind::Managed => {
                let guard = ManagedImportNameGuard::prepare(&staged, spec.name.as_deref())?;
                let path = guard.path().to_path_buf();
                _managed_name_guard = Some(guard);
                path
            }
            LibraryKind::Linked => {
                let source_uuid = spec
                    .source_asset_id
                    .as_deref()
                    .and_then(|raw| Uuid::parse_str(raw.trim()).ok());
                if let Some(pin) = pinned_linked_output {
                    let (full_path, file_name) =
                        pin.copy_unique_file_from(&staged, spec.name.as_deref())?;
                    pinned_ref = Some(pin);
                    pinned_file_name = Some(file_name);
                    full_path
                } else if let Some(pins_map) = pinned_linked_outputs {
                    let pin = source_uuid
                        .and_then(|sid| pins_map.get(&sid))
                        .or_else(|| first_asset_id.and_then(|fid| pins_map.get(&fid)))
                        .ok_or_else(|| {
                            ExtensionError::PermissionDenied(
                                "No authorized pinned output directory for Linked output"
                                    .to_owned(),
                            )
                        })?;
                    let (full_path, file_name) =
                        pin.copy_unique_file_from(&staged, spec.name.as_deref())?;
                    pinned_ref = Some(pin);
                    pinned_file_name = Some(file_name);
                    full_path
                } else {
                    let target_dir = linked_output_dir
                        .map(Path::to_path_buf)
                        .or_else(|| source_uuid.and_then(|sid| original_parents.get(&sid).cloned()))
                        .or_else(|| first_parent.clone())
                        .ok_or_else(|| {
                            ExtensionError::Io(std::io::Error::other(
                                "No destination folder available for Linked library output",
                            ))
                        })?;
                    let (pin, full_path, file_name) =
                        copy_unique_into_dir(&staged, &target_dir, spec.name.as_deref())?;
                    owned_pin = Some(pin);
                    pinned_file_name = Some(file_name);
                    full_path
                }
            }
        };

        let added = catalog.add(std::slice::from_ref(&import_path)).await?;
        for item in added {
            match item {
                Added::Imported(asset) | Added::Existing(asset) => {
                    apply_produced_metadata(catalog, asset.id, spec).await?;
                    report.imported_asset_ids.push(asset.id);
                    if library_kind == LibraryKind::Linked {
                        report.saved_paths.push(import_path.clone());
                    }
                }
                Added::Rejected { path, error } => {
                    if library_kind == LibraryKind::Linked
                        && let Some(fname) = pinned_file_name.as_deref()
                    {
                        if let Some(pin) = pinned_ref.or(owned_pin.as_ref()) {
                            let _ = pin.remove_pinned_file(fname);
                        } else {
                            let _ = fs::remove_file(&import_path);
                        }
                    }
                    report
                        .rejected_files
                        .push(format!("{}: {error}", path.display()));
                }
            }
        }
    }

    drop(input_staging);
    drop(output_staging);
    Ok(report)
}

pub fn extension_source_auth_status(
    ext: &InstalledExtension,
    source_id: &str,
) -> Result<SourceAuthStatus, ExtensionError> {
    ensure_source_exists(ext, source_id)?;
    let cancel = AtomicBool::new(false);
    let mut session = ExtensionSession::spawn(ext, &cancel)?;
    session.call(
        "source/auth_status",
        json!({ "source_id": source_id }),
        &cancel,
        SHORT_RPC_TIMEOUT,
        &mut |_| {},
    )
}

pub fn extension_source_auth_start(
    ext: &InstalledExtension,
    source_id: &str,
) -> Result<SourceAuthStart, ExtensionError> {
    ensure_source_exists(ext, source_id)?;
    let cancel = AtomicBool::new(false);
    let mut session = ExtensionSession::spawn(ext, &cancel)?;
    session.call(
        "source/auth_start",
        json!({ "source_id": source_id }),
        &cancel,
        SHORT_RPC_TIMEOUT,
        &mut |_| {},
    )
}

pub fn extension_source_auth_complete(
    ext: &InstalledExtension,
    source_id: &str,
    code_or_token: &str,
) -> Result<SourceAuthStatus, ExtensionError> {
    ensure_source_exists(ext, source_id)?;
    let cancel = AtomicBool::new(false);
    let mut session = ExtensionSession::spawn(ext, &cancel)?;
    session.call(
        "source/auth_complete",
        json!({ "source_id": source_id, "code": code_or_token }),
        &cancel,
        SHORT_RPC_TIMEOUT,
        &mut |_| {},
    )
}

pub fn extension_source_search(
    ext: &InstalledExtension,
    source_id: &str,
    query: &str,
    filters: BTreeMap<String, Value>,
    page: Option<&str>,
    limit: usize,
) -> Result<SourceSearchResult, ExtensionError> {
    ensure_source_exists(ext, source_id)?;
    let cancel = AtomicBool::new(false);
    let mut session = ExtensionSession::spawn(ext, &cancel)?;
    session.call(
        "source/search",
        json!({
            "source_id": source_id,
            "query": query,
            "filters": filters,
            "page": page,
            "limit": limit.clamp(1, 100),
        }),
        &cancel,
        SHORT_RPC_TIMEOUT,
        &mut |_| {},
    )
}

/// Download an item from an extension `source` and import it into `catalog`.
///
/// - **Linked libraries:** requires `linked_dest_dir` (the folder chosen by the user),
///   copies downloaded files there atomically with collision-safe names, and links them in the catalog.
/// - **Managed libraries:** imports downloaded files straight into the `.assetcraft` package.
#[allow(clippy::too_many_arguments)]
pub async fn import_from_extension_source(
    catalog: &mut Catalog,
    ext: &InstalledExtension,
    source_id: &str,
    item_id: &str,
    variant_id: Option<&str>,
    linked_dest_dir: Option<&Path>,
    cancel: Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(ExtensionProgress),
) -> Result<SourceImportReport, ExtensionError> {
    ensure_source_exists(ext, source_id)?;
    if !ext
        .manifest
        .has_permission(ExtensionPermission::ProduceFiles)
    {
        return Err(ExtensionError::PermissionDenied(format!(
            "Extension `{}` does not declare `produce_files` permission",
            ext.manifest.id
        )));
    }
    let library_kind = catalog.library().kind;
    if library_kind == LibraryKind::Linked && linked_dest_dir.is_none() {
        return Err(ExtensionError::Io(std::io::Error::other(
            "A destination folder is required when importing from a source into a Linked library",
        )));
    }

    let staging = tempfile::Builder::new()
        .prefix("assetcraft-ext-src-")
        .tempdir()?;

    let mut session = ExtensionSession::spawn(ext, cancel.as_ref())?;
    let dl: SourceDownloadResult = session.call(
        "source/download",
        json!({
            "source_id": source_id,
            "item_id": item_id,
            "variant_id": variant_id,
            "staging_dir": staging.path().to_string_lossy(),
        }),
        cancel.as_ref(),
        LONG_RPC_TIMEOUT,
        on_progress,
    )?;
    drop(session);

    let mut validated_files = Vec::with_capacity(dl.files.len());
    for spec in &dl.files {
        let staged = resolve_staged_file(staging.path(), &spec.path)?;
        validated_files.push((staged, spec));
    }

    let mut report = SourceImportReport {
        message: dl.message,
        imported_asset_ids: Vec::new(),
        saved_paths: Vec::new(),
        rejected_files: Vec::new(),
    };

    for (staged, spec) in validated_files {
        let mut owned_pin: Option<CatalogRootPin> = None;
        let mut pinned_file_name: Option<String> = None;
        let mut _managed_name_guard: Option<ManagedImportNameGuard> = None;
        let import_path = match library_kind {
            LibraryKind::Managed => {
                let guard = ManagedImportNameGuard::prepare(&staged, spec.name.as_deref())?;
                let path = guard.path().to_path_buf();
                _managed_name_guard = Some(guard);
                path
            }
            LibraryKind::Linked => {
                let dest = linked_dest_dir.ok_or_else(|| {
                    ExtensionError::Io(std::io::Error::other(
                        "Missing destination folder for Linked library",
                    ))
                })?;
                let (pin, full_path, file_name) =
                    copy_unique_into_dir(&staged, dest, spec.name.as_deref())?;
                owned_pin = Some(pin);
                pinned_file_name = Some(file_name);
                full_path
            }
        };

        let added = catalog.add(std::slice::from_ref(&import_path)).await?;
        for item in added {
            match item {
                Added::Imported(asset) | Added::Existing(asset) => {
                    apply_produced_metadata(catalog, asset.id, spec).await?;
                    report.imported_asset_ids.push(asset.id);
                    if library_kind == LibraryKind::Linked {
                        report.saved_paths.push(import_path.clone());
                    }
                }
                Added::Rejected { path, error } => {
                    if library_kind == LibraryKind::Linked
                        && let Some(fname) = pinned_file_name.as_deref()
                    {
                        if let Some(pin) = owned_pin.as_ref() {
                            let _ = pin.remove_pinned_file(fname);
                        } else {
                            let _ = fs::remove_file(&import_path);
                        }
                    }
                    report
                        .rejected_files
                        .push(format!("{}: {error}", path.display()));
                }
            }
        }
    }

    drop(staging);
    Ok(report)
}

fn ensure_source_exists(ext: &InstalledExtension, source_id: &str) -> Result<(), ExtensionError> {
    if !ext.enabled {
        return Err(ExtensionError::Disabled(ext.manifest.id.clone()));
    }
    if ext.manifest.source(source_id).is_none() {
        return Err(ExtensionError::NotFound(format!(
            "Source `{source_id}` not found in extension `{}`",
            ext.manifest.id
        )));
    }
    Ok(())
}

async fn apply_asset_metadata_update(
    catalog: &mut Catalog,
    asset_id: Uuid,
    update: &AssetMetadataUpdate,
) -> Result<(), ExtensionError> {
    if !update.add_tags.is_empty() || !update.remove_tags.is_empty() {
        let mut add = Vec::new();
        for tag in &update.add_tags {
            let trimmed = tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            match catalog.create_tag(trimmed).await {
                Ok(()) | Err(crate::Error::TagExists) => add.push(trimmed.to_owned()),
                Err(err) => return Err(err.into()),
            }
        }
        let remove: Vec<String> = update
            .remove_tags
            .iter()
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if !add.is_empty() || !remove.is_empty() {
            catalog
                .edit_metadata(&[asset_id], &MetadataEdit::Tags { add, remove })
                .await?;
        }
    }
    if let Some(notes) = &update.notes {
        catalog
            .edit_metadata(&[asset_id], &MetadataEdit::Notes(notes.clone()))
            .await?;
    }
    if let Some(url) = &update.source_url {
        catalog
            .edit_metadata(&[asset_id], &MetadataEdit::SourceUrl(url.clone()))
            .await?;
    }
    if let Some(rating) = update.rating {
        catalog
            .edit_metadata(&[asset_id], &MetadataEdit::Rating(rating.min(5)))
            .await?;
    }
    if let Some(license) = update
        .license
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lic = LicenseUpdate {
            license_id: Some(license.to_owned()),
            ..LicenseUpdate::default()
        };
        catalog.update_asset_license(asset_id, &lic).await?;
    }
    Ok(())
}
