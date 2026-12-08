use super::manifest::{
    EXTENSIONS_DIR_ENV, ExtensionError, ExtensionLoadError, ExtensionRegistry, InstalledExtension,
    compute_installation_fingerprint, load_manifest_from_dir,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

const STATE_FILE_NAME: &str = "extensions-state.json";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtensionEntryState {
    pub enabled: bool,
    /// Verified installation fingerprint that the user approved. If a replacement package
    /// declares the same `manifest.id` with a different fingerprint, consent & settings are NOT
    /// inherited until re-approved.
    pub installation_fingerprint: Option<String>,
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
    pub fn is_enabled_for(&self, ext_id: &str, fingerprint: &str) -> bool {
        self.extensions.get(ext_id).is_some_and(|entry| {
            entry.enabled && entry.installation_fingerprint.as_deref() == Some(fingerprint)
        })
    }

    pub fn set_enabled_for(&mut self, ext_id: &str, fingerprint: &str, enabled: bool) {
        let entry = self.extensions.entry(ext_id.to_owned()).or_default();
        if entry.installation_fingerprint.as_deref() != Some(fingerprint) {
            entry.settings.clear();
        }
        entry.enabled = enabled;
        entry.installation_fingerprint = Some(fingerprint.to_owned());
    }

    pub fn settings_for(&self, ext_id: &str, fingerprint: &str) -> BTreeMap<String, Value> {
        self.extensions
            .get(ext_id)
            .filter(|entry| entry.installation_fingerprint.as_deref() == Some(fingerprint))
            .map(|entry| entry.settings.clone())
            .unwrap_or_default()
    }

    pub fn set_settings_for(
        &mut self,
        ext_id: &str,
        fingerprint: &str,
        settings: BTreeMap<String, Value>,
    ) {
        let entry = self.extensions.entry(ext_id.to_owned()).or_default();
        if entry.installation_fingerprint.as_deref() != Some(fingerprint) {
            entry.enabled = false;
        }
        entry.installation_fingerprint = Some(fingerprint.to_owned());
        entry.settings = settings;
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

/// Load `extensions-state.json`, returning an empty default ONLY when the file does not exist.
/// Any I/O or JSON parse error is returned so callers never silently overwrite corrupt state.
pub fn load_extensions_state_from_path(path: &Path) -> Result<ExtensionsState, ExtensionError> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(ExtensionsState::default()),
        Err(err) => Err(ExtensionError::Io(err)),
    }
}

pub fn load_extensions_state(extensions_dir: &Path) -> Result<ExtensionsState, ExtensionError> {
    load_extensions_state_from_path(&extensions_state_path(extensions_dir))
}

pub fn save_extensions_state_to_path(
    path: &Path,
    state: &ExtensionsState,
) -> Result<(), ExtensionError> {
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
    temp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

pub fn save_extensions_state(
    extensions_dir: &Path,
    state: &ExtensionsState,
) -> Result<(), ExtensionError> {
    save_extensions_state_to_path(&extensions_state_path(extensions_dir), state)
}

pub fn discover_extensions(root_dir: &Path) -> ExtensionRegistry {
    discover_extensions_with_state_path(root_dir, &extensions_state_path(root_dir))
}

pub fn discover_extensions_with_state_path(
    root_dir: &Path,
    state_path: &Path,
) -> ExtensionRegistry {
    let mut errors = Vec::new();
    let state = match load_extensions_state_from_path(state_path) {
        Ok(state) => state,
        Err(err) => {
            errors.push(ExtensionLoadError {
                dir: state_path.to_path_buf(),
                message: format!(
                    "Could not read extension state ({err}); extensions kept disabled until fixed"
                ),
            });
            ExtensionsState::default()
        }
    };
    let mut extensions = Vec::new();
    let mut seen_ids = BTreeSet::new();

    if let Ok(entries) = fs::read_dir(root_dir) {
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        dirs.sort();

        for dir in dirs {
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
                    let fingerprint = match compute_installation_fingerprint(&dir, &manifest) {
                        Ok(fp) => fp,
                        Err(message) => {
                            errors.push(ExtensionLoadError { dir, message });
                            continue;
                        }
                    };
                    let enabled = state.is_enabled_for(&manifest.id, &fingerprint);
                    let settings = state.settings_for(&manifest.id, &fingerprint);
                    extensions.push(InstalledExtension {
                        manifest,
                        dir,
                        fingerprint,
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
