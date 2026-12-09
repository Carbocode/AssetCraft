use crate::Format;
use crate::local_file::join_slash_path;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const EXTENSION_API_VERSION: &str = "1.0.0";
pub const EXTENSION_API_MAJOR: u32 = 1;
pub const EXTENSION_API_MINOR: u32 = 0;
pub const EXTENSIONS_DIR_ENV: &str = "ASSETCRAFT_EXTENSIONS_DIR";
pub const MANIFEST_FILE_NAME: &str = "manifest.json";
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_EXTENSION_ID_LEN: usize = 128;
const MAX_CAPABILITIES_PER_KIND: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionPermission {
    ReadAssets,
    WriteMetadata,
    ProduceFiles,
    Network,
    Subprocess,
}

impl ExtensionPermission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadAssets => "read_assets",
            Self::WriteMetadata => "write_metadata",
            Self::ProduceFiles => "produce_files",
            Self::Network => "network",
            Self::Subprocess => "subprocess",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ReadAssets => "Read selected assets",
            Self::WriteMetadata => "Update asset metadata & tags",
            Self::ProduceFiles => "Produce files for import",
            Self::Network => "Network access",
            Self::Subprocess => "Launch external programs",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    String,
    Secret,
    Bool,
    Number,
    Select,
    Path,
    Dir,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldSchema {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    pub kind: FieldKind,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub options: Vec<SelectOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsEntrypoint {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entrypoint {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub linux: Option<OsEntrypoint>,
    #[serde(default)]
    pub macos: Option<OsEntrypoint>,
    #[serde(default)]
    pub windows: Option<OsEntrypoint>,
}

impl Entrypoint {
    pub fn resolve_for_current_os(&self, ext_dir: &Path) -> Result<(PathBuf, Vec<String>), String> {
        let selected = if cfg!(target_os = "macos") {
            self.macos.as_ref()
        } else if cfg!(target_os = "windows") {
            self.windows.as_ref()
        } else {
            self.linux.as_ref()
        };
        let (raw_cmd, raw_args) = match selected {
            Some(over) => (over.command.as_str(), over.args.as_slice()),
            None => (self.command.as_str(), self.args.as_slice()),
        };
        let cmd = resolve_entrypoint_command(ext_dir, raw_cmd)?;
        let ext_dir_str = ext_dir.to_string_lossy();
        let args = raw_args
            .iter()
            .map(|arg| arg.replace("${ext_dir}", &ext_dir_str))
            .collect();
        Ok((cmd, args))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionAccepts {
    #[serde(default = "default_accept_kinds")]
    pub kinds: Vec<String>,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default = "default_true")]
    pub multi: bool,
}

impl Default for ActionAccepts {
    fn default() -> Self {
        Self {
            kinds: default_accept_kinds(),
            extensions: Vec::new(),
            multi: true,
        }
    }
}

impl ActionAccepts {
    /// Match against an asset's format and logical display name (so Managed assets whose
    /// on-disk content-digest paths have no extension match identically to Linked assets).
    pub fn matches(&self, format: Format, logical_name: &str) -> bool {
        let kind = asset_kind_for_format(format);
        let kind_ok = self.kinds.is_empty()
            || self
                .kinds
                .iter()
                .any(|k| k == "*" || k.eq_ignore_ascii_case(kind));
        if !kind_ok {
            return false;
        }
        if self.extensions.is_empty() {
            return true;
        }
        let name_ext = Path::new(logical_name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.trim_start_matches('.').to_ascii_lowercase());
        let format_ext = format.as_str();
        self.extensions.iter().any(|allowed| {
            let norm = allowed.trim_start_matches('.');
            name_ext
                .as_deref()
                .is_some_and(|e| norm.eq_ignore_ascii_case(e))
                || norm.eq_ignore_ascii_case(format_ext)
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionCategory {
    #[default]
    General,
    Export,
    Enrich,
    Transform,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionCapability {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: ActionCategory,
    #[serde(default)]
    pub accepts: ActionAccepts,
    #[serde(default)]
    pub options: Vec<FieldSchema>,
    #[serde(default)]
    pub produces_files: bool,
    #[serde(default)]
    pub updates_metadata: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceAuthMode {
    #[default]
    None,
    Token,
    OauthCode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceCapability {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub auth: SourceAuthMode,
    #[serde(default)]
    pub filters: Vec<FieldSchema>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionManifest {
    pub api_version: String,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    pub entrypoint: Entrypoint,
    #[serde(default)]
    pub permissions: Vec<ExtensionPermission>,
    #[serde(default)]
    pub settings: Vec<FieldSchema>,
    #[serde(default)]
    pub actions: Vec<ActionCapability>,
    #[serde(default)]
    pub sources: Vec<SourceCapability>,
}

impl ExtensionManifest {
    pub fn has_permission(&self, perm: ExtensionPermission) -> bool {
        self.permissions.contains(&perm)
    }

    pub fn action(&self, action_id: &str) -> Option<&ActionCapability> {
        self.actions.iter().find(|a| a.id == action_id)
    }

    pub fn source(&self, source_id: &str) -> Option<&SourceCapability> {
        self.sources.iter().find(|s| s.id == source_id)
    }

    pub fn validate(&self, ext_dir: &Path) -> Result<(), String> {
        validate_api_version(&self.api_version)?;
        validate_extension_id(&self.id)?;
        if self.name.trim().is_empty() {
            return Err("Manifest `name` must not be empty".to_owned());
        }
        if self.version.trim().is_empty() {
            return Err("Manifest `version` must not be empty".to_owned());
        }
        self.entrypoint.resolve_for_current_os(ext_dir)?;
        if self.actions.len() > MAX_CAPABILITIES_PER_KIND {
            return Err(format!(
                "Too many actions (max {MAX_CAPABILITIES_PER_KIND})"
            ));
        }
        if self.sources.len() > MAX_CAPABILITIES_PER_KIND {
            return Err(format!(
                "Too many sources (max {MAX_CAPABILITIES_PER_KIND})"
            ));
        }
        if self.actions.is_empty() && self.sources.is_empty() {
            return Err("Manifest must declare at least one action or source".to_owned());
        }
        validate_fields(&self.settings, "settings")?;

        let mut action_ids = BTreeSet::new();
        for action in &self.actions {
            validate_slug(&action.id, "action.id")?;
            if !action_ids.insert(action.id.as_str()) {
                return Err(format!("Duplicate action id `{}`", action.id));
            }
            if action.label.trim().is_empty() {
                return Err(format!(
                    "Action `{}` must have a non-empty label",
                    action.id
                ));
            }
            validate_fields(&action.options, &format!("action.{}.options", action.id))?;
        }

        let mut source_ids = BTreeSet::new();
        for source in &self.sources {
            validate_slug(&source.id, "source.id")?;
            if !source_ids.insert(source.id.as_str()) {
                return Err(format!("Duplicate source id `{}`", source.id));
            }
            if source.label.trim().is_empty() {
                return Err(format!(
                    "Source `{}` must have a non-empty label",
                    source.id
                ));
            }
            validate_fields(&source.filters, &format!("source.{}.filters", source.id))?;
        }

        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstalledExtension {
    pub manifest: ExtensionManifest,
    pub dir: PathBuf,
    pub fingerprint: String,
    pub enabled: bool,
    pub settings: BTreeMap<String, Value>,
}

impl InstalledExtension {
    pub fn effective_settings(&self) -> BTreeMap<String, Value> {
        let mut merged = BTreeMap::new();
        for field in &self.manifest.settings {
            if let Some(default) = &field.default {
                merged.insert(field.key.clone(), default.clone());
            }
        }
        for (k, v) in &self.settings {
            merged.insert(k.clone(), v.clone());
        }
        merged
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionLoadError {
    pub dir: PathBuf,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionRegistry {
    pub root_dir: PathBuf,
    pub extensions: Vec<InstalledExtension>,
    pub errors: Vec<ExtensionLoadError>,
}

impl ExtensionRegistry {
    pub fn find(&self, extension_id: &str) -> Option<&InstalledExtension> {
        self.extensions
            .iter()
            .find(|ext| ext.manifest.id == extension_id)
    }

    pub fn enabled_actions_for<'a>(
        &'a self,
        formats_and_names: &[(Format, &'a str)],
    ) -> Vec<(&'a InstalledExtension, &'a ActionCapability)> {
        let mut out = Vec::new();
        let multi = formats_and_names.len() > 1;
        for ext in &self.extensions {
            if !ext.enabled {
                continue;
            }
            for action in &ext.manifest.actions {
                if multi && !action.accepts.multi {
                    continue;
                }
                if formats_and_names.is_empty()
                    || formats_and_names
                        .iter()
                        .all(|(fmt, name)| action.accepts.matches(*fmt, name))
                {
                    out.push((ext, action));
                }
            }
        }
        out
    }

    pub fn enabled_sources(&self) -> Vec<(&InstalledExtension, &SourceCapability)> {
        let mut out = Vec::new();
        for ext in &self.extensions {
            if !ext.enabled {
                continue;
            }
            for source in &ext.manifest.sources {
                out.push((ext, source));
            }
        }
        out
    }
}

#[derive(Debug)]
pub enum ExtensionError {
    Io(std::io::Error),
    Catalog(crate::Error),
    Json(serde_json::Error),
    InvalidManifest(String),
    NotFound(String),
    Disabled(String),
    PermissionDenied(String),
    Protocol(String),
    Cancelled,
    ProcessFailed {
        exit_code: Option<i32>,
        stderr: String,
    },
}

impl fmt::Display for ExtensionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Catalog(err) => write!(f, "Catalog error: {err}"),
            Self::Json(err) => write!(f, "JSON error: {err}"),
            Self::InvalidManifest(msg) => write!(f, "Invalid extension manifest: {msg}"),
            Self::NotFound(msg) => write!(f, "Not found: {msg}"),
            Self::Disabled(id) => write!(f, "Extension `{id}` is disabled"),
            Self::PermissionDenied(msg) => write!(f, "Permission denied: {msg}"),
            Self::Protocol(msg) => write!(f, "Extension protocol error: {msg}"),
            Self::Cancelled => write!(f, "Extension operation cancelled"),
            Self::ProcessFailed { exit_code, stderr } => {
                if let Some(code) = exit_code {
                    write!(f, "Extension exited with status {code}")?;
                } else {
                    write!(f, "Extension process terminated unexpectedly")?;
                }
                let trimmed = stderr.trim();
                if !trimmed.is_empty() {
                    write!(f, ": {trimmed}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ExtensionError {}

impl From<std::io::Error> for ExtensionError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<crate::Error> for ExtensionError {
    fn from(value: crate::Error) -> Self {
        Self::Catalog(value)
    }
}

impl From<serde_json::Error> for ExtensionError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

pub fn default_extensions_dir() -> Option<PathBuf> {
    if let Some(override_dir) = std::env::var_os(EXTENSIONS_DIR_ENV)
        && !override_dir.is_empty()
    {
        return Some(PathBuf::from(override_dir));
    }
    craft::settings::paths::data_dir("AssetCraft").map(|dir| dir.join("extensions"))
}

pub fn asset_kind_for_format(format: Format) -> &'static str {
    if format.is_video() {
        "video"
    } else if format.is_audio() {
        "audio"
    } else if format.is_font() {
        "font"
    } else if format.is_model() {
        "mesh"
    } else if format.is_cad() {
        "cad"
    } else if matches!(format, Format::Pdf | Format::Text) {
        "document"
    } else if matches!(format, Format::MaterialX | Format::Gpl) {
        "material"
    } else if matches!(format, Format::Lottie | Format::Sketch | Format::Aep) {
        "project"
    } else {
        "image"
    }
}

pub fn load_manifest_from_dir(ext_dir: &Path) -> Result<ExtensionManifest, String> {
    let manifest_path = ext_dir.join(MANIFEST_FILE_NAME);
    let meta = fs::metadata(&manifest_path)
        .map_err(|err| format!("Could not read {}: {err}", manifest_path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", manifest_path.display()));
    }
    if meta.len() > MAX_MANIFEST_BYTES {
        return Err(format!(
            "{} exceeds maximum size ({MAX_MANIFEST_BYTES} bytes)",
            manifest_path.display()
        ));
    }
    let bytes = fs::read(&manifest_path)
        .map_err(|err| format!("Failed reading {}: {err}", manifest_path.display()))?;
    let manifest: ExtensionManifest = serde_json::from_slice(&bytes)
        .map_err(|err| format!("Failed parsing {}: {err}", manifest_path.display()))?;
    manifest.validate(ext_dir)?;
    Ok(manifest)
}

fn hash_file_streaming(hasher: &mut Sha256, path: &Path) -> std::io::Result<()> {
    use std::io::Read as _;
    let mut file = fs::File::open(path)?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(())
}

/// Compute a stable SHA-256 fingerprint binding user consent and saved settings to a specific
/// installation directory, `manifest.json`, and local entrypoint/script files.
pub fn compute_installation_fingerprint(
    ext_dir: &Path,
    manifest: &ExtensionManifest,
) -> Result<String, String> {
    let canon_dir = fs::canonicalize(ext_dir).unwrap_or_else(|_| ext_dir.to_path_buf());
    let manifest_bytes = fs::read(ext_dir.join(MANIFEST_FILE_NAME))
        .map_err(|err| format!("Failed reading manifest for fingerprint: {err}"))?;
    let mut hasher = Sha256::new();
    hasher.update(canon_dir.to_string_lossy().as_bytes());
    hasher.update(b"\0");
    hasher.update(&manifest_bytes);
    if let Ok((cmd, args)) = manifest.entrypoint.resolve_for_current_os(ext_dir) {
        if cmd.starts_with(&canon_dir) && cmd.is_file() {
            hasher.update(b"\0cmd:");
            hash_file_streaming(&mut hasher, &cmd)
                .map_err(|err| format!("Failed hashing entrypoint `{}`: {err}", cmd.display()))?;
        }
        for arg in args {
            let direct = PathBuf::from(&arg);
            let candidate = if direct.is_absolute() {
                direct
            } else {
                ext_dir.join(&arg)
            };
            if let Ok(canon_arg) = fs::canonicalize(&candidate)
                && canon_arg.starts_with(&canon_dir)
                && canon_arg.is_file()
            {
                hasher.update(b"\0arg:");
                hasher.update(arg.as_bytes());
                hasher.update(b"\0");
                hash_file_streaming(&mut hasher, &canon_arg).map_err(|err| {
                    format!(
                        "Failed hashing entrypoint argument `{}`: {err}",
                        canon_arg.display()
                    )
                })?;
            }
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

fn default_accept_kinds() -> Vec<String> {
    vec!["*".to_owned()]
}

fn default_true() -> bool {
    true
}

pub fn validate_api_version(raw: &str) -> Result<(u32, u32), String> {
    let trimmed = raw.trim().trim_start_matches('v');
    let parts: Vec<&str> = trimmed.split('.').collect();
    if !(parts.len() == 2 || parts.len() == 3) {
        return Err(format!(
            "Invalid `api_version` `{raw}` (expected `MAJOR.MINOR` or `MAJOR.MINOR.PATCH`, e.g. `1.0`)"
        ));
    }
    let major: u32 = parts[0]
        .parse()
        .map_err(|_| format!("Invalid major version in `api_version` `{raw}`"))?;
    let minor: u32 = parts[1]
        .parse()
        .map_err(|_| format!("Invalid minor version in `api_version` `{raw}`"))?;
    if parts.len() == 3 {
        let _: u32 = parts[2]
            .parse()
            .map_err(|_| format!("Invalid patch version in `api_version` `{raw}`"))?;
    }
    if major != EXTENSION_API_MAJOR || minor > EXTENSION_API_MINOR {
        return Err(format!(
            "Incompatible `api_version` `{raw}`: this AssetCraft host supports Extension API {EXTENSION_API_MAJOR}.{EXTENSION_API_MINOR}"
        ));
    }
    Ok((major, minor))
}

fn validate_extension_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > MAX_EXTENSION_ID_LEN {
        return Err(format!(
            "Extension id must be 1..={MAX_EXTENSION_ID_LEN} ASCII characters"
        ));
    }
    if id.contains("..") || id.starts_with('.') || id.ends_with('.') {
        return Err(format!("Extension id `{id}` contains invalid dot sequence"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(format!(
            "Extension id `{id}` may only contain ASCII letters, digits, `.`, `-`, and `_`"
        ));
    }
    Ok(())
}

fn validate_slug(slug: &str, field: &str) -> Result<(), String> {
    if slug.is_empty() || slug.len() > 64 {
        return Err(format!("`{field}` must be 1..=64 ASCII characters"));
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return Err(format!(
            "`{field}` (`{slug}`) may only contain lowercase ASCII letters, digits, `-`, and `_`"
        ));
    }
    Ok(())
}

fn validate_fields(fields: &[FieldSchema], context: &str) -> Result<(), String> {
    let mut keys = BTreeSet::new();
    for field in fields {
        validate_slug(&field.key, &format!("{context}.key"))?;
        if !keys.insert(field.key.as_str()) {
            return Err(format!("Duplicate field key `{}` in {context}", field.key));
        }
        if field.label.trim().is_empty() {
            return Err(format!(
                "Field `{}` in {context} must have a non-empty label",
                field.key
            ));
        }
        if field.kind == FieldKind::Select && field.options.is_empty() {
            return Err(format!(
                "Select field `{}` in {context} must declare at least one option",
                field.key
            ));
        }
    }
    Ok(())
}

fn resolve_entrypoint_command(ext_dir: &Path, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("Entrypoint command must not be empty or contain NUL".to_owned());
    }
    // Reject absolute paths or Windows drive prefixes; commands must either be a bare
    // executable on PATH (e.g. `python3`, `node`) or a relative path inside the extension dir.
    let bytes = trimmed.as_bytes();
    if trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return Err(format!(
            "Entrypoint command `{trimmed}` must be a bare executable name or relative path inside the extension folder"
        ));
    }
    let normalized = trimmed.replace('\\', "/");
    if normalized.contains('/') {
        let rel = normalized.trim_start_matches("./");
        if rel.is_empty() {
            return Err("Entrypoint relative path is empty".to_owned());
        }
        for seg in rel.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                return Err(format!(
                    "Entrypoint command `{trimmed}` contains invalid path segment"
                ));
            }
            if Path::new(seg)
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            {
                return Err(format!("Entrypoint command `{trimmed}` is invalid"));
            }
        }
        let candidate = join_slash_path(ext_dir, rel);
        let canon_root = fs::canonicalize(ext_dir).unwrap_or_else(|_| ext_dir.to_path_buf());
        if candidate.exists() {
            let canon_cmd = fs::canonicalize(&candidate).map_err(|err| {
                format!(
                    "Could not resolve entrypoint `{}`: {err}",
                    candidate.display()
                )
            })?;
            if !canon_cmd.starts_with(&canon_root) {
                return Err(format!(
                    "Entrypoint `{trimmed}` resolves outside the extension directory"
                ));
            }
            return Ok(canon_cmd);
        }
        return Ok(candidate);
    }
    Ok(PathBuf::from(trimmed))
}
