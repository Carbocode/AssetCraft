//! Third-party extension system (v1): manifest discovery, opt-in state, and
//! out-of-process JSON-RPC 2.0 over `stdio` for `actions` and `sources`.

pub mod manifest;
pub mod protocol;
pub mod runner;
pub mod state;

pub use manifest::{
    ActionAccepts, ActionCapability, ActionCategory, EXTENSION_API_MAJOR, EXTENSION_API_MINOR,
    EXTENSION_API_VERSION, EXTENSIONS_DIR_ENV, Entrypoint, ExtensionError, ExtensionLoadError,
    ExtensionManifest, ExtensionPermission, ExtensionRegistry, FieldKind, FieldSchema,
    InstalledExtension, MANIFEST_FILE_NAME, OsEntrypoint, SelectOption, SourceAuthMode,
    SourceCapability, asset_kind_for_format, compute_installation_fingerprint,
    default_extensions_dir, load_manifest_from_dir, validate_api_version,
};
pub use protocol::{
    ActionExecutionReport, ActionRunResult, AssetMetadataUpdate, ExtensionAssetInput,
    ExtensionProgress, PROTOCOL_VERSION, ProducedFileSpec, SourceAuthStart, SourceAuthStatus,
    SourceDownloadResult, SourceImportReport, SourceItem, SourceSearchResult, SourceVariant,
};
pub use runner::{
    extension_source_auth_complete, extension_source_auth_start, extension_source_auth_status,
    extension_source_search, import_from_extension_source, run_extension_action_on_catalog,
};
pub use state::{
    ExtensionEntryState, ExtensionsState, discover_extensions, discover_extensions_with_state_path,
    extensions_state_path, load_extensions_state, load_extensions_state_from_path,
    save_extensions_state, save_extensions_state_to_path,
};
