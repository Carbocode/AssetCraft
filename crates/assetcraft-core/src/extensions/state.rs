use super::manifest::{
    EXTENSIONS_DIR_ENV, ExtensionError, ExtensionLoadError, ExtensionRegistry, InstalledExtension,
    load_manifest_from_dir,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const STATE_FILE_NAME: &str = "extensions-state.json";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtensionEntryState {
    pub enabled: bool,
    pub settings: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtensionsState {
    pub extensions: BTreeMap<String, ExtensionEntryState>,
    /// Remembered download directories for Linked libraries, keyed by `<library_uuid>:<ext_id>:<source_id>`.
    pub source_download_dirs: BTreeMap<String, PathBuf>,
}

impl ExtensionsState {
    pub fn is_enabled(&self, ext_id: &str) -> bool {
        self.extensions
            .get(ext_id)
            .is_some_and(|entry| entry.enabled)
    }

    pub fn set_enabled(&mut self, ext_id: &str, enabled: bool) {
        self.extensions
            .entry(ext_id.to_owned())
            .or_default()
            .enabled = enabled;
    }

    pub fn settings_for(&self, ext_id: &str) -> BTreeMap<String, Value> {
        self.extensions
            .get(ext_id)
            .map(|entry| entry.settings.clone())
            .unwrap_or_default()
    }

    pub fn set_settings(&mut self, ext_id: &str, settings: BTreeMap<String, Value>) {
        self.extensions
            .entry(ext_id.to_owned())
            .or_default()
            .settings = settings;
    }

    pub fn source_download_dir(
        &self,
        library_id: Uuid,
        ext_id: &str,
        source_id: &str,
    ) -> Option<&Path> {
        let key = format!("{library_id}:{ext_id}:{source_id}");
        self.source_download_dirs.get(&key).map(PathBuf::as_path)
    }

    pub fn set_source_download_dir(
        &mut self,
        library_id: Uuid,
        ext_id: &str,
        source_id: &str,
        dir: PathBuf,
    ) {
        let key = format!("{library_id}:{ext_id}:{source_id}");
        self.source_download_dirs.insert(key, dir);
    }
}

pub fn extensions_state_path(extensions_dir: &Path) -> PathBuf {
    // When ASSETCRAFT_EXTENSIONS_DIR is overridden (e.g. dev or integration tests), store
    // state alongside it so tests stay 100% isolated from real user settings.
    if let Some(override_dir) = std::env::var_os(EXTENSIONS_DIR_ENV)
        && !override_dir.is_empty()
    {
        return PathBuf::from(override_dir).join(STATE_FILE_NAME);
    }
    craft::settings::paths::data_dir("AssetCraft")
        .map(|dir| dir.join(STATE_FILE_NAME))
        .unwrap_or_else(|| extensions_dir.join(STATE_FILE_NAME))
}

pub fn load_extensions_state(extensions_dir: &Path) -> ExtensionsState {
    let path = extensions_state_path(extensions_dir);
    let Ok(bytes) = fs::read(&path) else {
        return ExtensionsState::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

pub fn save_extensions_state(
    extensions_dir: &Path,
    state: &ExtensionsState,
) -> Result<(), ExtensionError> {
    let path = extensions_state_path(extensions_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec_pretty(state)?;
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("Invalid extensions state path"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&json)?;
    temp.flush()?;
    temp.persist(&path).map_err(|err| err.error)?;
    Ok(())
}

pub fn discover_extensions(root_dir: &Path) -> ExtensionRegistry {
    let state = load_extensions_state(root_dir);
    let mut extensions = Vec::new();
    let mut errors = Vec::new();
    let mut seen_ids = BTreeSet::new();

    if let Ok(entries) = fs::read_dir(root_dir) {
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        dirs.sort();

        for dir in dirs {
            // Skip hidden folders such as `.git` or staging temp directories.
            if dir
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with('.'))
            {
                continue;
            }
            match load_manifest_from_dir(&dir) {
                Ok(manifest) => {
                    if !seen_ids.insert(manifest.id.clone()) {
                        errors.push(ExtensionLoadError {
                            dir,
                            message: format!("Duplicate extension id `{}`", manifest.id),
                        });
                        continue;
                    }
                    let enabled = state.is_enabled(&manifest.id);
                    let settings = state.settings_for(&manifest.id);
                    extensions.push(InstalledExtension {
                        manifest,
                        dir,
                        enabled,
                        settings,
                    });
                }
                Err(message) => {
                    errors.push(ExtensionLoadError { dir, message });
                }
            }
        }
    }

    extensions.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
    ExtensionRegistry {
        root_dir: root_dir.to_path_buf(),
        extensions,
        errors,
    }
}
