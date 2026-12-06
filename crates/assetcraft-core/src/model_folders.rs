//! Read-only discovery of shared Craft Launcher model folders (`ArtCraft/ai/connections.json`).
//!
//! AssetCraft never moves, renames, writes into, or deletes files inside user-configured
//! shared folders. Downloads remain strictly scoped to AssetCraft's own cache directory.

use crate::local_file::join_slash_path;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const CRAFT_AI_DIR_ENV: &str = "CRAFT_AI_DIR";
const CONNECTIONS_FILE: &str = "connections.json";
const MAX_STORE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FOLDERS: usize = 32;
const MAX_SUBDIRS_PER_KIND: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedModelFolder {
    pub id: String,
    pub label: String,
    pub path: PathBuf,
    pub kinds: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct RawStoreFile {
    #[serde(default)]
    model_folders: Vec<RawModelFolder>,
}

#[derive(Deserialize)]
struct RawModelFolder {
    #[serde(default)]
    id: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    kinds: BTreeMap<String, Vec<String>>,
}

/// Resolve the Craft AI shared directory (`CRAFT_AI_DIR`, or the platform ArtCraft AI config dir).
pub fn craft_ai_dir() -> Option<PathBuf> {
    if let Some(override_dir) = std::env::var_os(CRAFT_AI_DIR_ENV)
        && !override_dir.is_empty()
    {
        return Some(PathBuf::from(override_dir));
    }
    craft::settings::paths::data_dir("ArtCraft").map(|dir| dir.join("ai"))
}

/// Validate a relative POSIX-style subfolder from a `model_folders` map
/// (never absolute, no `..`, no NUL, no Windows drive prefixes).
fn valid_subfolder(sub: &str) -> bool {
    if sub.is_empty() {
        return true;
    }
    if sub.starts_with('/') || sub.starts_with('\\') || sub.contains('\0') || sub.contains('\\') {
        return false;
    }
    for seg in sub.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return false;
        }
        // Reject Windows drive prefixes (e.g. `C:outside`, `vision/C:outside`) on every platform.
        let bytes = seg.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return false;
        }
        if Path::new(seg)
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return false;
        }
    }
    true
}

/// Parse a `connections.json` payload (read-only) and return validated shared model folders.
pub fn parse_shared_model_folders(json_bytes: &[u8]) -> Vec<SharedModelFolder> {
    let Ok(raw) = serde_json::from_slice::<RawStoreFile>(json_bytes) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in raw.model_folders.into_iter().take(MAX_FOLDERS) {
        let trimmed = entry.path.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            continue;
        }
        let root = PathBuf::from(trimmed);
        if !root.is_absolute() {
            continue;
        }
        let mut clean_kinds: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (kind, subs) in entry.kinds {
            let valid: Vec<String> = subs
                .into_iter()
                .take(MAX_SUBDIRS_PER_KIND)
                .filter(|s| valid_subfolder(s))
                .collect();
            if !valid.is_empty() {
                clean_kinds.insert(kind, valid);
            }
        }
        out.push(SharedModelFolder {
            id: entry.id,
            label: entry.label,
            path: root,
            kinds: clean_kinds,
        });
    }
    out
}

/// Discover read-only Craft Launcher shared model folders from disk.
pub fn discover_shared_model_folders() -> Vec<SharedModelFolder> {
    let mut folders = Vec::new();
    let Some(ai_dir) = craft_ai_dir() else {
        return folders;
    };
    let store_path = ai_dir.join(CONNECTIONS_FILE);
    if let Ok(meta) = fs::metadata(&store_path)
        && meta.is_file()
        && meta.len() <= MAX_STORE_BYTES
        && let Ok(bytes) = fs::read(&store_path)
    {
        folders.extend(parse_shared_model_folders(&bytes));
    }
    // Also check the launcher's suggested sibling `models/` folder when present on disk.
    if let Some(parent) = ai_dir.parent() {
        let suggested = parent.join("models");
        if suggested.is_dir() && !folders.iter().any(|f| f.path == suggested) {
            folders.push(SharedModelFolder {
                id: "artcraft-models".to_owned(),
                label: "ArtCraft Models".to_owned(),
                path: suggested,
                kinds: BTreeMap::new(),
            });
        }
    }
    folders
}

fn push_unique(dirs: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !dirs.contains(&candidate) {
        dirs.push(candidate);
    }
}

fn join_opt_sub(root: &Path, sub: &str) -> PathBuf {
    if sub.is_empty() {
        root.to_path_buf()
    } else {
        join_slash_path(root, sub)
    }
}

/// Candidate read-only directories for local `ocrs` models inside shared Craft Launcher folders.
pub fn ocr_read_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for folder in discover_shared_model_folders() {
        push_unique(&mut dirs, folder.path.join("ocrs"));
        push_unique(&mut dirs, folder.path.join("models").join("ocrs"));
        push_unique(&mut dirs, folder.path.clone());
    }
    dirs
}

/// Candidate read-only directories for semantic model profile `dir_name` inside shared Craft Launcher folders.
pub fn semantic_read_dirs(dir_name: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for folder in discover_shared_model_folders() {
        for kind in ["embeddings", "clip_vision"] {
            if let Some(subs) = folder.kinds.get(kind) {
                for sub in subs {
                    let base = join_opt_sub(&folder.path, sub);
                    push_unique(&mut dirs, base.join(dir_name));
                    push_unique(&mut dirs, base);
                }
            }
        }
        push_unique(&mut dirs, folder.path.join("semantic").join(dir_name));
        push_unique(&mut dirs, folder.path.join("embeddings").join(dir_name));
        push_unique(&mut dirs, folder.path.join("clip_vision").join(dir_name));
        push_unique(&mut dirs, folder.path.join(dir_name));
    }
    dirs
}
