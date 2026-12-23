mod schema;
mod tools_read;
mod tools_write;

use assetcraft::{
    Asset, AssetDetails, AssetMeta, AssetState, Catalog, CatalogFilePin, CatalogRootPin,
    ComputeDevicePreference, LibraryKind, LocalSemanticEngine, OcrsEngine, SearchMode,
    SemanticModelProfile, WatchFolder,
};
use craft::mcp_server::{Incoming, Info, Options, Server, Tools, read_message, text_result};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

const MAX_MCP_LINE_BYTES: usize = 4 * 1024 * 1024;
pub(super) const DEFAULT_SEARCH_LIMIT: usize = 50;
pub(super) const MAX_SEARCH_LIMIT: usize = 200;
pub(super) const DEFAULT_SIMILAR_LIMIT: usize = 20;
pub(super) const MAX_SIMILAR_LIMIT: usize = 100;
pub(super) const DEFAULT_SUGGEST_LIMIT: usize = 8;
pub(super) const MAX_SUGGEST_LIMIT: usize = 32;
pub(super) const MAX_BULK_ASSETS: usize = 500;
pub(super) const MAX_IMPORT_BATCH: usize = 200;

#[derive(Clone)]
pub(crate) struct McpConfig {
    pub(crate) default_catalog: Option<Arc<CatalogFilePin>>,
    pub(crate) allow_write: bool,
    pub(crate) read_roots: Vec<Arc<CatalogRootPin>>,
    pub(crate) write_roots: Vec<Arc<CatalogRootPin>>,
}

fn is_hot_journal(error: &assetcraft::Error) -> bool {
    error.is_hot_journal()
}

#[derive(Clone)]
pub(super) struct ResolvedCatalog(Arc<CatalogFilePin>);

impl ResolvedCatalog {
    pub(super) async fn open(&self) -> Result<Catalog, String> {
        Catalog::open_pinned(&self.0)
            .await
            .map_err(|e| e.to_string())
    }

    pub(super) async fn open_read_only(&self) -> Result<Catalog, String> {
        Catalog::open_read_only_pinned(&self.0)
            .await
            .map_err(|e| e.to_string())
    }

    /// Validate targets through a read-only pinned open so a write tool that will refuse an
    /// edit cannot first commit a schema migration as a side effect.
    pub(super) async fn ensure_assets_exist(&self, ids: &[Uuid]) -> Result<(), String> {
        let mut catalog = match Catalog::open_read_only_pinned(&self.0).await {
            Ok(catalog) => catalog,
            Err(err) if is_hot_journal(&err) => {
                // A hot journal needs a writable connection to replay. Recover it without
                // applying schema migrations, then retry the read-only preflight.
                Catalog::recover_hot_journal_pinned(&self.0)
                    .await
                    .map_err(|err| err.to_string())?;
                Catalog::open_read_only_pinned(&self.0)
                    .await
                    .map_err(|err| err.to_string())?
            }
            Err(err) => return Err(err.to_string()),
        };
        for &id in ids {
            if catalog
                .asset(id)
                .await
                .map_err(|e| e.to_string())?
                .is_none()
            {
                let _ = catalog.close().await;
                return Err(format!("Asset `{id}` not found"));
            }
        }
        catalog.close().await.map_err(|e| e.to_string())
    }
}

fn open_root_pin(raw: &Path, flag: &str) -> Result<Arc<CatalogRootPin>, io::Error> {
    CatalogRootPin::open(raw)
        .map(Arc::new)
        .map_err(|err| io::Error::other(format!("invalid {flag} path {}: {err}", raw.display())))
}

/// Resolve either a direct SQLite catalog file or a Managed `.assetcraft` package directory
/// to the canonical `catalog.sqlite` database file before authorization checks.
fn canonicalize_catalog_file(raw: &Path) -> Result<PathBuf, io::Error> {
    let canon = std::fs::canonicalize(raw)?;
    let candidate = if canon.is_dir() {
        let db_file = canon.join("catalog.sqlite");
        std::fs::canonicalize(&db_file).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!(
                    "managed library directory {} does not contain an accessible catalog.sqlite: {err}",
                    raw.display()
                ),
            )
        })?
    } else {
        canon
    };
    if !candidate.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("catalog path {} is not a regular file", raw.display()),
        ));
    }
    Ok(candidate)
}

pub(crate) fn parse_mcp_args(args: &[OsString]) -> Result<McpConfig, io::Error> {
    let mut default_catalog: Option<Arc<CatalogFilePin>> = None;
    let mut allow_write = false;
    let mut read_roots: Vec<Arc<CatalogRootPin>> = Vec::new();
    let mut write_roots: Vec<Arc<CatalogRootPin>> = Vec::new();

    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx]
            .to_str()
            .ok_or_else(|| io::Error::other("MCP argument must be UTF-8"))?;
        match arg {
            "--catalog" => {
                idx += 1;
                let raw = args
                    .get(idx)
                    .ok_or_else(|| io::Error::other("missing value for --catalog"))?;
                let canon = canonicalize_catalog_file(Path::new(raw)).map_err(|err| {
                    io::Error::new(
                        err.kind(),
                        format!("invalid --catalog path {}: {err}", Path::new(raw).display()),
                    )
                })?;
                let pin = CatalogFilePin::capture(&canon).map_err(|err| {
                    io::Error::other(format!(
                        "could not pin --catalog {}: {err}",
                        Path::new(raw).display()
                    ))
                })?;
                default_catalog = Some(Arc::new(pin));
            }
            "--allow-write" => {
                allow_write = true;
            }
            "--automation-read-root" => {
                idx += 1;
                let raw = args
                    .get(idx)
                    .ok_or_else(|| io::Error::other("missing value for --automation-read-root"))?;
                read_roots.push(open_root_pin(Path::new(raw), "--automation-read-root")?);
            }
            "--automation-write-root" => {
                idx += 1;
                let raw = args
                    .get(idx)
                    .ok_or_else(|| io::Error::other("missing value for --automation-write-root"))?;
                write_roots.push(open_root_pin(Path::new(raw), "--automation-write-root")?);
            }
            "--headless" => {
                // Accepted for Craft suite gateway compatibility (`<app>-cli mcp --headless`).
            }
            other => {
                return Err(io::Error::other(format!("unknown mcp flag: {other}")));
            }
        }
        idx += 1;
    }

    Ok(McpConfig {
        default_catalog,
        allow_write,
        read_roots,
        write_roots,
    })
}

pub(crate) fn serve_stdio(config: McpConfig) -> Result<(), io::Error> {
    let info = Info {
        name: "assetcraft",
        title: "AssetCraft",
        version: env!("CARGO_PKG_VERSION"),
        max_line: MAX_MCP_LINE_BYTES,
    };
    let options = Options {
        website_url: Some("https://github.com/Carbocode/AssetCraft".to_owned()),
        tool_errors_as_results: true,
        strict_request_ids: true,
    };
    let mut server = Server::new(info, AssetCraftTools::new(config)).with_options(options);
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();

    while let Some(incoming) = read_message(&mut reader, info.max_line)? {
        let reply = match incoming {
            Incoming::Line(line) => server.handle_line(&line),
            Incoming::Refused(reply) => Some(reply),
        };
        if let Some(reply) = reply {
            writeln!(writer, "{reply}")?;
            writer.flush()?;
        }
    }
    Ok(())
}

struct CachedSemanticEngine {
    profile: SemanticModelProfile,
    device: ComputeDevicePreference,
    engine: LocalSemanticEngine,
}

pub(super) struct AssetCraftTools {
    pub(super) config: McpConfig,
    semantic_engine: Option<CachedSemanticEngine>,
    ocr_engine: Option<OcrsEngine>,
}

impl AssetCraftTools {
    fn new(config: McpConfig) -> Self {
        Self {
            config,
            semantic_engine: None,
            ocr_engine: None,
        }
    }

    fn best_matching_root<'a>(
        candidate: &Path,
        roots: &'a [Arc<CatalogRootPin>],
    ) -> Option<&'a Arc<CatalogRootPin>> {
        roots
            .iter()
            .filter(|root| candidate.starts_with(root.path()))
            .max_by_key(|root| root.path().components().count())
    }

    pub(super) fn resolve_catalog(
        &self,
        raw: Option<&str>,
        for_write: bool,
    ) -> Result<ResolvedCatalog, String> {
        if for_write && !self.config.allow_write {
            return Err(
                "This MCP server is running in read-only mode. Restart with --allow-write to enable edits."
                    .to_owned(),
            );
        }

        let pinned_path = self
            .config
            .default_catalog
            .as_deref()
            .map(CatalogFilePin::path);
        let (target, use_pin) = match raw.map(str::trim).filter(|s| !s.is_empty()) {
            Some(path_str) => {
                let canon = canonicalize_catalog_file(Path::new(path_str))
                    .map_err(|err| format!("Catalog path is not accessible: {err}"))?;
                let matches_pin = pinned_path == Some(canon.as_path());
                (canon, matches_pin)
            }
            None => {
                let pin = self.config.default_catalog.as_ref().ok_or_else(|| {
                    "Missing 'catalog' argument (or start assetcraft-cli mcp with --catalog <path>)."
                        .to_owned()
                })?;
                (pin.path().to_path_buf(), true)
            }
        };

        // Single-catalog `--catalog` pin grants access ONLY to that exact pinned file identity;
        // explicit `--automation-read-root` entries grant directory-tree containment.
        let read_root = Self::best_matching_root(&target, &self.config.read_roots);
        if !use_pin && read_root.is_none() {
            return Err(
                "Access denied: catalog path is outside the authorized --catalog / --automation-read-root boundaries."
                    .to_owned(),
            );
        }

        let write_root = if for_write {
            if !self.config.write_roots.is_empty() {
                let matched = Self::best_matching_root(&target, &self.config.write_roots);
                if matched.is_none() {
                    return Err(
                        "Write denied: catalog path is outside the authorized --automation-write-root boundaries."
                            .to_owned(),
                    );
                }
                matched
            } else if use_pin {
                None
            } else {
                return Err(
                    "Write denied: catalog path is outside the authorized --automation-write-root boundaries."
                        .to_owned(),
                );
            }
        } else {
            None
        };

        if use_pin && let Some(pin) = self.config.default_catalog.as_ref() {
            return Ok(ResolvedCatalog(Arc::clone(pin)));
        }

        // Open and pin the catalog strictly through the deepest authorizing root directory handle
        // using no-follow component traversal so a swapped path component cannot pin a file
        // outside the authorized root on Linux, macOS, or Windows.
        let authorizing_root = match (read_root, write_root) {
            (Some(r), Some(w)) => {
                if w.path().components().count() >= r.path().components().count() {
                    w
                } else {
                    r
                }
            }
            (Some(r), None) => r,
            (None, Some(w)) => w,
            (None, None) => {
                return Err(
                    "Access denied: catalog path is outside the authorized --catalog / --automation-read-root boundaries."
                        .to_owned(),
                );
            }
        };
        let pin = authorizing_root
            .capture_catalog(&target)
            .map_err(|err| format!("Catalog path is not accessible: {err}"))?;
        Ok(ResolvedCatalog(Arc::new(pin)))
    }

    pub(super) fn resolve_read_file_path(&self, raw: &str, field: &str) -> Result<PathBuf, String> {
        let target = self.resolve_read_path(raw, field)?;
        if !target.is_file() {
            return Err(format!("{field} must point to a regular file"));
        }
        Ok(target)
    }

    pub(super) fn resolve_read_path(&self, raw: &str, field: &str) -> Result<PathBuf, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!("{field} must not be empty"));
        }
        let target = std::fs::canonicalize(Path::new(trimmed))
            .map_err(|err| format!("{field} is not accessible: {err}"))?;
        if Self::best_matching_root(&target, &self.config.read_roots).is_none() {
            return Err(format!(
                "Access denied: {field} is outside the authorized --automation-read-root boundaries."
            ));
        }
        if !target.is_file() && !target.is_dir() {
            return Err(format!("{field} must point to a file or directory"));
        }
        Ok(target)
    }

    pub(super) fn resolve_write_dir_path(&self, raw: &str, field: &str) -> Result<PathBuf, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!("{field} must not be empty"));
        }
        if self.config.write_roots.is_empty() {
            return Err(format!(
                "Write denied: {field} is outside the authorized --automation-write-root boundaries."
            ));
        }
        let input = Path::new(trimmed);
        for comp in input.components() {
            if matches!(comp, std::path::Component::ParentDir) {
                return Err(format!(
                    "{field} must not contain parent directory segments"
                ));
            }
        }
        let resolved = if input.exists() {
            let sym = std::fs::symlink_metadata(input)
                .map_err(|err| format!("{field} is not accessible: {err}"))?;
            if sym.file_type().is_symlink() {
                return Err(format!("{field} must not be a symlink"));
            }
            if !sym.is_dir() {
                return Err(format!("{field} must point to a directory"));
            }
            std::fs::canonicalize(input)
                .map_err(|err| format!("{field} is not accessible: {err}"))?
        } else {
            let mut missing_tail = Vec::new();
            let mut cur = input;
            while !cur.exists() {
                let name = cur
                    .file_name()
                    .ok_or_else(|| format!("{field} has no existing parent directory"))?;
                missing_tail.push(name.to_os_string());
                cur = cur
                    .parent()
                    .ok_or_else(|| format!("{field} has no existing parent directory"))?;
            }
            let sym = std::fs::symlink_metadata(cur)
                .map_err(|err| format!("{field} parent is not accessible: {err}"))?;
            if sym.file_type().is_symlink() {
                return Err(format!("{field} parent must not be a symlink"));
            }
            if !sym.is_dir() {
                return Err(format!("{field} parent must be a directory"));
            }
            let mut base = std::fs::canonicalize(cur)
                .map_err(|err| format!("{field} parent is not accessible: {err}"))?;
            for seg in missing_tail.into_iter().rev() {
                base.push(seg);
            }
            base
        };
        if Self::best_matching_root(&resolved, &self.config.write_roots).is_none() {
            return Err(format!(
                "Write denied: {field} is outside the authorized --automation-write-root boundaries."
            ));
        }
        Ok(resolved)
    }

    pub(super) fn resolve_read_dir_path(&self, raw: &str, field: &str) -> Result<PathBuf, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!("{field} must not be empty"));
        }
        self.ensure_read_dir_allowed(Path::new(trimmed), field)
    }

    pub(super) fn ensure_read_dir_allowed(
        &self,
        raw: &Path,
        field: &str,
    ) -> Result<PathBuf, String> {
        let target = std::fs::canonicalize(raw)
            .map_err(|err| format!("{field} is not accessible: {err}"))?;
        if Self::best_matching_root(&target, &self.config.read_roots).is_none() {
            return Err(format!(
                "Access denied: {field} is outside the authorized --automation-read-root boundaries."
            ));
        }
        if !target.is_dir() {
            return Err(format!("{field} must point to an existing directory"));
        }
        Ok(target)
    }

    pub(super) fn semantic_engine(
        &mut self,
        profile: SemanticModelProfile,
        device: ComputeDevicePreference,
    ) -> Result<&LocalSemanticEngine, String> {
        let needs_load = self
            .semantic_engine
            .as_ref()
            .is_none_or(|c| c.profile != profile || c.device != device);
        if needs_load {
            let engine = LocalSemanticEngine::open_default(profile, device)
                .map_err(|err| err.to_string())?;
            self.semantic_engine = Some(CachedSemanticEngine {
                profile,
                device,
                engine,
            });
        }
        self.semantic_engine
            .as_ref()
            .map(|c| &c.engine)
            .ok_or_else(|| "Semantic engine failed to initialize".to_owned())
    }

    pub(super) fn ocr_engine(&mut self) -> Result<&OcrsEngine, String> {
        if self.ocr_engine.is_none() {
            let engine = OcrsEngine::load_default().map_err(|err| err.to_string())?;
            self.ocr_engine = Some(engine);
        }
        self.ocr_engine
            .as_ref()
            .ok_or_else(|| "OCR engine failed to initialize".to_owned())
    }

    fn dispatch(&mut self, name: &str, args: &Value) -> Result<Value, String> {
        match name {
            // Read-only tools
            "library_info" => self.tool_library_info(args),
            "list_categories" => self.tool_list_categories(args),
            "list_tags" => self.tool_list_tags(args),
            "list_smart_folders" => self.tool_list_smart_folders(args),
            "search_assets" => self.tool_search_assets(args),
            "find_similar" => self.tool_find_similar(args),
            "get_asset" => self.tool_get_asset(args),
            "read_text_preview" => self.tool_read_text_preview(args),
            "export_palette" => self.tool_export_palette(args),
            "find_duplicates" => self.tool_find_duplicates(args),
            "suggest_tags" => self.tool_suggest_tags(args),
            "list_watch_folders" => self.tool_list_watch_folders(args),
            "list_extensions" => self.tool_list_extensions(args),
            // Opt-in non-destructive write tools (`--allow-write`)
            "set_asset_tags" => self.tool_set_asset_tags(args),
            "set_asset_metadata" => self.tool_set_asset_metadata(args),
            "set_asset_license" => self.tool_set_asset_license(args),
            "set_asset_categories" => self.tool_set_asset_categories(args),
            "set_asset_trashed" => self.tool_set_asset_trashed(args),
            "create_category" => self.tool_create_category(args),
            "move_category" => self.tool_move_category(args),
            "create_smart_folder" => self.tool_create_smart_folder(args),
            "update_smart_folder" => self.tool_update_smart_folder(args),
            "delete_smart_folder" => self.tool_delete_smart_folder(args),
            "update_tag" => self.tool_update_tag(args),
            "add_point_comment" => self.tool_add_point_comment(args),
            "edit_point_comment" => self.tool_edit_point_comment(args),
            "move_point_comment" => self.tool_move_point_comment(args),
            "delete_point_comment" => self.tool_delete_point_comment(args),
            "import_assets" => self.tool_import_assets(args),
            "import_eagle" => self.tool_import_eagle(args),
            "index_library" => self.tool_index_library(args),
            "run_ocr" => self.tool_run_ocr(args),
            "merge_duplicates" => self.tool_merge_duplicates(args),
            "embed_library" => self.tool_embed_library(args),
            "add_watch_folder" => self.tool_add_watch_folder(args),
            "remove_watch_folder" => self.tool_remove_watch_folder(args),
            "scan_watch_folders" => self.tool_scan_watch_folders(args),
            "run_extension_action" => self.tool_run_extension_action(args),
            other => Err(format!("unknown tool `{other}`")),
        }
    }
}

impl Tools for AssetCraftTools {
    fn instructions(&self) -> String {
        let mode = if self.config.allow_write {
            "read and non-destructive write"
        } else {
            "read-only"
        };
        format!(
            "AssetCraft local digital asset manager MCP server ({mode}). \
             Works identically on Linked and Managed libraries. \
             Start with `library_info`, `list_categories`, `list_tags`, `list_smart_folders`, or `search_assets` \
             to explore a library, then inspect items with `get_asset`, `export_palette`, or `suggest_tags`."
        )
    }

    fn list(&mut self) -> Vec<Value> {
        let mut defs = schema::read_only_tools();
        if self.config.allow_write {
            defs.extend(schema::write_tools());
        }
        defs
    }

    fn call(&mut self, name: &str, args: &Value) -> Value {
        if name == "read_blender_preview" {
            return self
                .tool_read_blender_preview(args)
                .unwrap_or_else(|err| text_result(err, true));
        }
        match self.dispatch(name, args) {
            Ok(payload) => match serde_json::to_string_pretty(&payload) {
                Ok(text) => text_result(text, false),
                Err(err) => text_result(format!("Failed to serialize result: {err}"), true),
            },
            Err(err) => text_result(err, true),
        }
    }
}

pub(super) fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

pub(super) fn arg_usize(args: &Value, key: &str, default: usize) -> usize {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(default)
}

/// Strictly parse an optional positive integer argument (`>= 1`).
/// Missing or `null` returns `Ok(default)`; negative, zero, float, or non-integer returns `Err`.
pub(super) fn parse_optional_positive_usize(
    args: &Value,
    key: &str,
    default: usize,
) -> Result<usize, String> {
    let Some(val) = args.get(key) else {
        return Ok(default);
    };
    if val.is_null() {
        return Ok(default);
    }
    let Some(n) = val.as_u64() else {
        return Err(format!("`{key}` must be a positive integer (>= 1)"));
    };
    if n == 0 {
        return Err(format!("`{key}` must be >= 1"));
    }
    usize::try_from(n).map_err(|_| format!("`{key}` is out of range"))
}

/// Strictly parse an optional UUID argument: absent or `null` returns `Ok(None)`,
/// while any present string (including empty/whitespace) must be a valid UUID.
pub(super) fn parse_optional_uuid(args: &Value, key: &str) -> Result<Option<Uuid>, String> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(raw) = val.as_str() else {
        return Err(format!("`{key}` must be a valid UUID string"));
    };
    Uuid::parse_str(raw)
        .map(Some)
        .map_err(|_| format!("`{key}` must be a valid UUID"))
}

pub(super) fn arg_string_vec(args: &Value, key: &str) -> Result<Vec<String>, String> {
    let Some(val) = args.get(key) else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let arr = val
        .as_array()
        .ok_or_else(|| format!("argument `{key}` must be an array of strings"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("every element of `{key}` must be a string"))?;
        out.push(s.to_owned());
    }
    Ok(out)
}

pub(super) fn parse_required_uuid(args: &Value, key: &str) -> Result<Uuid, String> {
    let raw = arg_str(args, key).ok_or_else(|| format!("missing `{key}`"))?;
    Uuid::parse_str(raw).map_err(|_| format!("`{key}` must be a valid UUID"))
}

pub(super) fn parse_target_asset_ids(args: &Value) -> Result<Vec<Uuid>, String> {
    let single = arg_str(args, "asset_id");
    let multi = arg_string_vec(args, "asset_ids")?;
    let mut ids = Vec::new();
    if let Some(raw) = single {
        ids.push(Uuid::parse_str(raw).map_err(|_| "`asset_id` must be a valid UUID")?);
    }
    for raw in multi {
        let parsed =
            Uuid::parse_str(&raw).map_err(|_| format!("invalid UUID `{raw}` in `asset_ids`"))?;
        if !ids.contains(&parsed) {
            ids.push(parsed);
        }
    }
    if ids.is_empty() {
        return Err("Provide `asset_id` or a non-empty `asset_ids` array.".to_owned());
    }
    if ids.len() > MAX_BULK_ASSETS {
        return Err(format!(
            "At most {MAX_BULK_ASSETS} assets may be modified in a single call."
        ));
    }
    Ok(ids)
}

pub(super) fn parse_profile_opt(raw: Option<&str>) -> Result<SemanticModelProfile, String> {
    match raw {
        Some(s) => SemanticModelProfile::from_cli_name(s)
            .ok_or_else(|| "model must be 'standard' or 'max'".to_owned()),
        None => Ok(SemanticModelProfile::CompactSiglip2),
    }
}

pub(super) fn parse_device_opt(raw: Option<&str>) -> Result<ComputeDevicePreference, String> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("auto") => Ok(ComputeDevicePreference::Auto),
        Some("gpu") => Ok(ComputeDevicePreference::Gpu),
        Some("cpu") | Some("cpu_only") => Ok(ComputeDevicePreference::CpuOnly),
        Some(_) => Err("device must be 'auto', 'gpu', or 'cpu'".to_owned()),
    }
}

pub(super) fn library_kind_str(kind: LibraryKind) -> &'static str {
    match kind {
        LibraryKind::Linked => "linked",
        LibraryKind::Managed => "managed",
    }
}

pub(super) fn search_mode_str(mode: SearchMode) -> &'static str {
    match mode {
        SearchMode::Hybrid => "hybrid",
        SearchMode::Keyword => "keyword",
        SearchMode::Semantic => "semantic",
    }
}

pub(super) fn asset_summary_json(
    asset: &Asset,
    state: AssetState,
    details: Option<&AssetDetails>,
) -> Value {
    let colors: Vec<&str> = details
        .map(|d| d.colors.iter().map(|c| c.hex.as_str()).collect())
        .unwrap_or_default();
    let width = details.and_then(|d| d.meta.as_ref().and_then(|m| m.width));
    let height = details.and_then(|d| d.meta.as_ref().and_then(|m| m.height));
    let provenance = details
        .and_then(|d| d.provenance.as_ref())
        .filter(|p| !p.is_empty())
        .map(asset_provenance_json);
    let license = details
        .map(|d| &d.license)
        .filter(|l| !l.is_empty())
        .map(asset_license_json);
    json!({
        "id": asset.id.to_string(),
        "display_name": asset.display_name,
        "format": asset.format.as_str(),
        "path": asset.path.display().to_string(),
        "available": asset.path.is_file(),
        "favorite": state.favorite,
        "trashed": state.trashed,
        "rating": details.map(|d| d.rating).unwrap_or(0),
        "tags": details.map(|d| d.tags.clone()).unwrap_or_default(),
        "colors": colors,
        "width": width,
        "height": height,
        "provenance": provenance,
        "license": license,
    })
}

pub(super) fn asset_provenance_json(prov: &assetcraft::AssetProvenance) -> Value {
    json!({
        "has_c2pa": prov.has_c2pa,
        "c2pa_status": prov.c2pa_status.as_str(),
        "c2pa_generator": prov.c2pa_generator,
        "c2pa_signer": prov.c2pa_signer,
        "c2pa_title": prov.c2pa_title,
        "c2pa_assertions_json": prov.c2pa_assertions_json,
        "is_ai_generated": prov.is_ai_generated,
        "ai_generator": prov.ai_generator,
        "ai_model": prov.ai_model,
        "ai_prompt": prov.ai_prompt,
        "ai_negative_prompt": prov.ai_negative_prompt,
        "ai_seed": prov.ai_seed,
        "ai_steps": prov.ai_steps,
        "ai_cfg_scale": prov.ai_cfg_scale,
        "ai_sampler": prov.ai_sampler,
        "extracted_at_unix_ms": prov.extracted_at_unix_ms,
    })
}

pub(super) fn asset_license_json(lic: &assetcraft::AssetLicense) -> Value {
    json!({
        "license_id": lic.license_id,
        "license_url": lic.license_url,
        "author_credit": lic.author_credit,
        "rights_notes": lic.rights_notes,
        "commercial_use": lic.commercial_use,
        "updated_at_unix_ms": lic.updated_at_unix_ms,
    })
}

pub(super) fn asset_meta_json(meta: &AssetMeta) -> Value {
    json!({
        "width": meta.width,
        "height": meta.height,
        "has_alpha": meta.has_alpha,
        "is_animated": meta.is_animated,
        "is_hdr": meta.is_hdr,
        "color_space": meta.color_space,
        "captured_at": meta.captured_at,
        "camera_make": meta.camera_make,
        "camera_model": meta.camera_model,
        "lens_model": meta.lens_model,
        "artist": meta.artist,
        "copyright": meta.copyright,
        "exif_title": meta.exif_title,
        "exif_caption": meta.exif_caption,
        "exif_keywords": meta.exif_keywords,
        "font_family": meta.font_family,
        "font_subfamily": meta.font_subfamily,
        "avg_luma": meta.avg_luma,
        "avg_cct": meta.avg_cct,
        "phash": meta.phash.map(|h| format!("{h:016x}")),
        "indexed_at_unix_ms": meta.indexed_at_unix_ms,
    })
}

pub(super) fn watch_folder_json(watch: &WatchFolder) -> Value {
    json!({
        "id": watch.id.to_string(),
        "folder_path": watch.folder_path.display().to_string(),
        "category_id": watch.category_id.map(|id| id.to_string()),
        "recursive": watch.recursive,
        "enabled": watch.enabled,
        "created_at_unix_ms": watch.created_at_unix_ms,
        "last_scan_unix_ms": watch.last_scan_unix_ms,
    })
}
