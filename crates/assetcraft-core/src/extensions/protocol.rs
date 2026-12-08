use super::manifest::{EXTENSION_API_MAJOR, EXTENSION_API_MINOR, EXTENSION_API_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use uuid::Uuid;

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionAssetInput {
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: String,
    pub format: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionProgress {
    pub current: u64,
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProducedFileSpec {
    pub path: String,
    #[serde(default)]
    pub source_asset_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetMetadataUpdate {
    pub asset_id: String,
    #[serde(default)]
    pub add_tags: Vec<String>,
    #[serde(default)]
    pub remove_tags: Vec<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub rating: Option<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionRunResult {
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub produced_files: Vec<ProducedFileSpec>,
    #[serde(default)]
    pub metadata_updates: Vec<AssetMetadataUpdate>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionExecutionReport {
    pub message: String,
    pub imported_asset_ids: Vec<Uuid>,
    pub updated_asset_ids: Vec<Uuid>,
    pub saved_paths: Vec<PathBuf>,
    pub rejected_files: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceAuthStatus {
    pub authenticated: bool,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceAuthStart {
    #[serde(default)]
    pub auth_url: Option<String>,
    #[serde(default)]
    pub instructions: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceVariant {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub format: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub thumbnail_url: Option<String>,
    #[serde(default)]
    pub thumbnail_path: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub variants: Vec<SourceVariant>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSearchResult {
    #[serde(default)]
    pub items: Vec<SourceItem>,
    #[serde(default)]
    pub next_page: Option<String>,
    #[serde(default)]
    pub total: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDownloadResult {
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub files: Vec<ProducedFileSpec>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceImportReport {
    pub message: String,
    pub imported_asset_ids: Vec<Uuid>,
    pub saved_paths: Vec<PathBuf>,
    pub rejected_files: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct InitializeResponse {
    pub api_version: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct JsonRpcRequest<'a> {
    pub jsonrpc: &'static str,
    pub id: u64,
    pub method: &'a str,
    pub params: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct JsonRpcIncoming {
    #[serde(default)]
    pub id: Option<u64>,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub params: Option<Value>,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<JsonRpcErrorObject>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct JsonRpcErrorObject {
    pub code: i64,
    pub message: String,
}

pub(crate) fn initialize_params(settings: &BTreeMap<String, Value>) -> Value {
    serde_json::json!({
        "api_version": EXTENSION_API_VERSION,
        "api_major": EXTENSION_API_MAJOR,
        "api_minor": EXTENSION_API_MINOR,
        "app_version": env!("CARGO_PKG_VERSION"),
        "settings": settings,
    })
}
