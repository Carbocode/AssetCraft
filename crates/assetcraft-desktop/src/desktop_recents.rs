use super::desktop_semantic::SemanticPerfProfile;
use super::desktop_shortcuts::{QuickPreviewMode, ShortcutMap};
use super::desktop_subtitles::SubtitlePreferences;
use assetcraft::{
    Appearance, ComputeDevicePreference, Library, LibraryKind, SearchMode, SemanticModelProfile,
    local_file,
};
use craft::settings::{Location, MergeRule, Settings, SettingsError, SettingsStore};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct RecentLibrary {
    pub name: String,
    #[serde(default)]
    pub kind: LibraryKind,
    #[serde(default)]
    pub appearance: Appearance,
    #[serde(with = "settings_path")]
    path: PathBuf,
}

impl RecentLibrary {
    pub(super) fn from_catalog(path: PathBuf, library: &Library) -> Self {
        Self {
            name: library.name.clone(),
            kind: library.kind,
            appearance: library.appearance.clone(),
            path,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn default_true() -> bool {
    true
}

fn default_semantic_profile() -> SemanticModelProfile {
    SemanticModelProfile::CompactSiglip2
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupBehavior {
    #[default]
    FileBrowser,
    LastLibrary,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct DesktopSettings {
    recent_libraries: Vec<RecentLibrary>,
    recent_appearances: BTreeMap<String, Appearance>,
    pinned_folders: Vec<PinnedFolder>,
    #[cfg(target_os = "macos")]
    trash_access_intro_seen: bool,
    ocr_prompt_seen: bool,
    onboarding_seen: bool,
    #[serde(default)]
    startup_behavior: StartupBehavior,
    #[serde(default)]
    favorite_themes: Vec<String>,
    #[serde(default = "default_true")]
    auto_ocr: bool,
    #[serde(default = "default_true")]
    hover_preview: bool,
    #[serde(default)]
    disable_all_ai: bool,
    #[serde(default = "default_semantic_profile")]
    semantic_profile: SemanticModelProfile,
    #[serde(default)]
    semantic_perf: SemanticPerfProfile,
    #[serde(default)]
    semantic_compute: ComputeDevicePreference,
    #[serde(default)]
    semantic_search_mode: SearchMode,
    #[serde(default)]
    shortcuts: ShortcutMap,
    #[serde(default)]
    quick_preview_mode: QuickPreviewMode,
    #[serde(default)]
    subtitles: SubtitlePreferences,
}

impl Default for DesktopSettings {
    fn default() -> Self {
        Self {
            recent_libraries: Vec::new(),
            recent_appearances: BTreeMap::new(),
            pinned_folders: Vec::new(),
            #[cfg(target_os = "macos")]
            trash_access_intro_seen: false,
            ocr_prompt_seen: false,
            onboarding_seen: false,
            startup_behavior: StartupBehavior::FileBrowser,
            favorite_themes: Vec::new(),
            auto_ocr: true,
            hover_preview: true,
            disable_all_ai: false,
            semantic_profile: SemanticModelProfile::CompactSiglip2,
            semantic_perf: SemanticPerfProfile::Balanced,
            semantic_compute: ComputeDevicePreference::Auto,
            semantic_search_mode: SearchMode::Hybrid,
            shortcuts: ShortcutMap::default(),
            quick_preview_mode: QuickPreviewMode::default(),
            subtitles: SubtitlePreferences::default(),
        }
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
struct PinnedFolder(#[serde(with = "settings_path")] PathBuf);

fn path_key(path: &Path) -> String {
    format!("{:?}", local_file::encode_path(path))
}

impl DesktopSettings {
    fn remember(&mut self, path: PathBuf, library: &Library) {
        self.recent_appearances
            .insert(path_key(&path), library.appearance.clone());
        let entry = RecentLibrary::from_catalog(path, library);
        self.recent_libraries
            .retain(|saved| saved.path != entry.path);
        self.recent_libraries.insert(0, entry);
    }

    fn replace(&mut self, old_path: &Path, path: PathBuf, library: &Library) {
        if old_path != path {
            self.recent_libraries
                .retain(|entry| entry.path() != old_path);
            self.recent_appearances.remove(&path_key(old_path));
        }
        self.remember(path, library);
    }

    fn resolved_recents(&self) -> Vec<RecentLibrary> {
        let mut libraries = self.recent_libraries.clone();
        for entry in &mut libraries {
            if let Some(appearance) = self.recent_appearances.get(&path_key(entry.path())) {
                entry.appearance = appearance.clone();
            }
        }
        libraries.sort_by_cached_key(|entry| (entry.name.to_lowercase(), entry.path.clone()));
        libraries
    }

    fn set_folder_pin(&mut self, path: PathBuf, pinned: bool) {
        if !pinned {
            self.pinned_folders.retain(|folder| folder.0 != path);
        } else if !self.pinned_folders.iter().any(|folder| folder.0 == path) {
            self.pinned_folders.push(PinnedFolder(path));
        }
    }
}

impl Settings for DesktopSettings {
    const APP_ID: &'static str = super::APP_ID;
    const SCHEMA_VERSION: u32 = 1;

    fn merge_rule(path: &[&str]) -> MergeRule {
        match path {
            ["recent_libraries"] => MergeRule::Recent {
                cap: usize::MAX,
                key: |entry| {
                    entry
                        .as_inline_table()?
                        .get("path")
                        .map(ToString::to_string)
                },
            },
            ["recent_appearances", _] => MergeRule::Whole,
            ["pinned_folders"] => MergeRule::Entries {
                key: |entry| {
                    let bytes = entry
                        .as_array()?
                        .iter()
                        .map(|byte| byte.as_integer())
                        .collect::<Option<Vec<_>>>()?;
                    Some(format!("{bytes:?}"))
                },
            },
            _ => MergeRule::ByKey,
        }
    }
}

fn open_settings() -> SettingsStore<DesktopSettings> {
    let location = if cfg!(test) {
        Location::Memory
    } else {
        Location::Auto
    };
    SettingsStore::open(location).0
}

pub fn load() -> Vec<RecentLibrary> {
    let store = open_settings();
    store.get().resolved_recents()
}

pub(super) fn last_opened_library() -> Option<PathBuf> {
    let store = open_settings();
    store
        .get()
        .recent_libraries
        .first()
        .map(|entry| entry.path().to_path_buf())
}

pub(super) fn missing_catalogs(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|path| is_catalog_missing(path))
        .cloned()
        .collect()
}

fn is_catalog_missing(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(metadata) => !metadata.is_file(),
        Err(error) => matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
    }
}

pub(super) fn forget_missing(paths: &[PathBuf]) -> Result<Vec<RecentLibrary>, SettingsError> {
    let mut store = open_settings();
    forget_missing_in(&mut store, paths)?;
    Ok(store.get().resolved_recents())
}

fn forget_missing_in(
    store: &mut SettingsStore<DesktopSettings>,
    candidates: &[PathBuf],
) -> Result<(), SettingsError> {
    // A disconnected volume or removed file can reappear while the prompt is open.
    let missing: HashSet<_> = candidates
        .iter()
        .filter(|path| is_catalog_missing(path))
        .map(PathBuf::as_path)
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    store.update(|settings| {
        settings
            .recent_libraries
            .retain(|entry| !missing.contains(entry.path()));
        for path in missing {
            settings.recent_appearances.remove(&path_key(path));
        }
    });
    store.flush()
}

pub fn pinned_folders() -> Vec<PathBuf> {
    let store = open_settings();
    pinned_paths(store.get())
}

#[cfg(target_os = "macos")]
pub fn trash_access_intro_seen() -> bool {
    let store = open_settings();
    store.get().trash_access_intro_seen
}

#[cfg(target_os = "macos")]
pub fn dismiss_trash_access_intro() -> Result<(), SettingsError> {
    let mut store = open_settings();
    store.update(|settings| settings.trash_access_intro_seen = true);
    store.flush()
}

pub fn mark_ocr_prompt_seen() {
    let mut store = open_settings();
    store.update(|settings| settings.ocr_prompt_seen = true);
    let _ = store.flush();
}

pub fn onboarding_seen() -> bool {
    let store = open_settings();
    let settings = store.get();
    settings.onboarding_seen || settings.ocr_prompt_seen
}

pub fn mark_onboarding_seen() {
    let mut store = open_settings();
    store.update(|settings| {
        settings.onboarding_seen = true;
        settings.ocr_prompt_seen = true;
    });
    let _ = store.flush();
}

pub fn startup_behavior() -> StartupBehavior {
    let store = open_settings();
    store.get().startup_behavior
}

pub fn set_startup_behavior(behavior: StartupBehavior) {
    let mut store = open_settings();
    store.update(|settings| settings.startup_behavior = behavior);
    let _ = store.flush();
}

pub fn favorite_themes() -> Vec<craft::theme::ThemeId> {
    let store = open_settings();
    store
        .get()
        .favorite_themes
        .iter()
        .filter_map(|id| craft::theme::ThemeId::parse(id).ok())
        .collect()
}

pub fn toggle_favorite_theme(id: &craft::theme::ThemeId) -> Vec<craft::theme::ThemeId> {
    let key = id.as_str().to_owned();
    let mut store = open_settings();
    store.update(|settings| {
        if let Some(pos) = settings
            .favorite_themes
            .iter()
            .position(|item| item == &key)
        {
            settings.favorite_themes.remove(pos);
        } else {
            settings.favorite_themes.push(key);
        }
    });
    let _ = store.flush();
    store
        .get()
        .favorite_themes
        .iter()
        .filter_map(|item| craft::theme::ThemeId::parse(item).ok())
        .collect()
}

pub fn auto_ocr_enabled() -> bool {
    let store = open_settings();
    store.get().auto_ocr
}

pub fn set_auto_ocr_enabled(enabled: bool) {
    let mut store = open_settings();
    store.update(|settings| settings.auto_ocr = enabled);
    let _ = store.flush();
}

pub fn hover_preview_enabled() -> bool {
    let store = open_settings();
    store.get().hover_preview
}

pub fn set_hover_preview_enabled(enabled: bool) {
    let mut store = open_settings();
    store.update(|settings| settings.hover_preview = enabled);
    let _ = store.flush();
}

pub fn disable_all_ai() -> bool {
    let store = open_settings();
    store.get().disable_all_ai
}

pub fn set_disable_all_ai(disabled: bool) {
    let mut store = open_settings();
    store.update(|settings| settings.disable_all_ai = disabled);
    let _ = store.flush();
}

pub fn subtitle_preferences() -> SubtitlePreferences {
    let store = open_settings();
    store.get().subtitles
}

pub fn set_subtitle_preferences(subtitles: SubtitlePreferences) {
    let mut store = open_settings();
    store.update(|settings| settings.subtitles = subtitles);
    let _ = store.flush();
}

pub fn quick_preview_mode() -> QuickPreviewMode {
    let store = open_settings();
    store.get().quick_preview_mode
}

pub fn set_quick_preview_mode(mode: QuickPreviewMode) {
    let mut store = open_settings();
    store.update(|settings| settings.quick_preview_mode = mode);
    let _ = store.flush();
}

pub fn semantic_profile() -> SemanticModelProfile {
    let store = open_settings();
    store.get().semantic_profile
}

pub fn set_semantic_profile(profile: SemanticModelProfile) {
    let mut store = open_settings();
    store.update(|settings| settings.semantic_profile = profile);
    let _ = store.flush();
}

pub(super) fn semantic_perf() -> SemanticPerfProfile {
    let store = open_settings();
    store.get().semantic_perf
}

pub(super) fn set_semantic_perf(perf: SemanticPerfProfile) {
    let mut store = open_settings();
    store.update(|settings| settings.semantic_perf = perf);
    let _ = store.flush();
}

pub fn semantic_compute() -> ComputeDevicePreference {
    let store = open_settings();
    store.get().semantic_compute
}

pub fn set_semantic_compute(compute: ComputeDevicePreference) {
    let mut store = open_settings();
    store.update(|settings| settings.semantic_compute = compute);
    let _ = store.flush();
}

pub fn semantic_search_mode() -> SearchMode {
    let store = open_settings();
    store.get().semantic_search_mode
}

pub fn set_semantic_search_mode(mode: SearchMode) {
    let mut store = open_settings();
    store.update(|settings| settings.semantic_search_mode = mode);
    let _ = store.flush();
}

pub fn shortcuts() -> ShortcutMap {
    let store = open_settings();
    store.get().shortcuts.clone()
}

pub fn set_shortcuts(shortcuts: &ShortcutMap) {
    let mut store = open_settings();
    store.update(|settings| settings.shortcuts = shortcuts.clone());
    let _ = store.flush();
}

pub fn set_folder_pin(path: PathBuf, pinned: bool) -> Result<Vec<PathBuf>, SettingsError> {
    let mut store = open_settings();
    store.update(|settings| settings.set_folder_pin(path, pinned));
    store.flush()?;
    Ok(pinned_paths(store.get()))
}

fn pinned_paths(settings: &DesktopSettings) -> Vec<PathBuf> {
    settings
        .pinned_folders
        .iter()
        .map(|folder| folder.0.clone())
        .collect()
}

fn normalize_path(path: &Path) -> std::io::Result<PathBuf> {
    path.canonicalize().or_else(|_| std::path::absolute(path))
}

pub fn forget(path: &Path) -> Result<Vec<RecentLibrary>, SettingsError> {
    let normalized = normalize_path(path)?;
    let absolute = std::path::absolute(path)?;
    let mut store = open_settings();
    store.update(|settings| {
        settings
            .recent_libraries
            .retain(|entry| entry.path() != normalized && entry.path() != absolute);
        settings.recent_appearances.remove(&path_key(&normalized));
        settings.recent_appearances.remove(&path_key(&absolute));
    });
    store.flush()?;
    Ok(store.get().resolved_recents())
}

pub fn remember(path: &Path, library: &Library) -> Result<Vec<RecentLibrary>, SettingsError> {
    let path = normalize_path(path)?;
    let mut store = open_settings();
    store.update(|settings| settings.remember(path, library));
    store.flush()?;
    Ok(store.get().resolved_recents())
}

pub fn replace(
    old_path: &Path,
    path: &Path,
    library: &Library,
) -> Result<Vec<RecentLibrary>, SettingsError> {
    let old_normalized = normalize_path(old_path)?;
    let path = normalize_path(path)?;
    let mut store = open_settings();
    store.update(|settings| {
        settings.replace(&old_normalized, path.clone(), library);
        if old_normalized != old_path {
            settings
                .recent_libraries
                .retain(|entry| entry.path() != old_path || entry.path() == path);
            settings.recent_appearances.remove(&path_key(old_path));
        }
    });
    store.flush()?;
    Ok(store.get().resolved_recents())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn cleanup_preserves_available_and_restored_recent_catalogs() {
        let directory = tempfile::tempdir().unwrap();
        let existing = directory.path().join("existing.sqlite");
        let restored = directory.path().join("restored.sqlite");
        let missing = directory.path().join("missing.sqlite");
        std::fs::write(&existing, b"catalog placeholder").unwrap();
        let library = Library {
            id: Uuid::new_v4(),
            kind: LibraryKind::Linked,
            name: "Fixture".to_owned(),
            created_at_unix_ms: 0,
            appearance: Appearance::default(),
        };
        let (mut store, _) = SettingsStore::<DesktopSettings>::open_at(directory.path());
        store.update(|settings| {
            for path in [&existing, &restored, &missing] {
                settings.remember(path.clone(), &library);
            }
        });
        store.flush().unwrap();
        let candidates = missing_catalogs(&[existing.clone(), restored.clone(), missing.clone()]);
        assert_eq!(candidates, [restored.clone(), missing.clone()]);
        assert_eq!(store.get().resolved_recents().len(), 3);

        std::fs::write(&restored, b"restored catalog placeholder").unwrap();
        forget_missing_in(&mut store, &candidates).unwrap();
        drop(store);

        let (reopened, _) = SettingsStore::<DesktopSettings>::open_at(directory.path());
        let recents = reopened.get().resolved_recents();
        assert_eq!(recents.len(), 2);
        assert_eq!(recents[0].path(), existing);
        assert_eq!(recents[1].path(), restored);
        assert!(
            !reopened
                .get()
                .recent_appearances
                .contains_key(&path_key(&missing))
        );
        assert!(existing.is_file() && restored.is_file());
    }

    #[test]
    fn folder_pins_survive_reopening_and_merge_with_concurrent_edits() {
        let directory = tempfile::tempdir().unwrap();
        let first = directory.path().join("Projects");
        let second = directory.path().join("Music projects");
        let (mut current, _) = SettingsStore::<DesktopSettings>::open_at(directory.path());
        current.update(|settings| {
            settings.set_folder_pin(first.clone(), true);
            settings.set_folder_pin(first.clone(), true);
        });
        current.flush().unwrap();

        let (mut other, _) = SettingsStore::<DesktopSettings>::open_at(directory.path());
        assert_eq!(pinned_paths(other.get()), std::slice::from_ref(&first));
        other.update(|settings| settings.set_folder_pin(second.clone(), true));
        other.flush().unwrap();
        current.update(|settings| settings.set_folder_pin(first, false));
        current.flush().unwrap();

        let (reopened, _) = SettingsStore::<DesktopSettings>::open_at(directory.path());
        assert_eq!(pinned_paths(reopened.get()), [second]);
    }

    #[test]
    fn managed_conversion_replaces_the_linked_recent_across_restarts() {
        let directory = tempfile::tempdir().unwrap();
        let linked = directory.path().join("source.sqlite");
        let managed = directory
            .path()
            .join("libraries/Managed.assetcraft/catalog.sqlite");
        let mut library = Library {
            id: Uuid::new_v4(),
            kind: LibraryKind::Linked,
            name: "Library".to_owned(),
            created_at_unix_ms: 0,
            appearance: Appearance::default(),
        };
        let (mut current, _) = SettingsStore::<DesktopSettings>::open_at(directory.path());
        current.update(|settings| settings.remember(linked.clone(), &library));
        current.flush().unwrap();

        library.kind = LibraryKind::Managed;
        current.update(|settings| settings.replace(&linked, managed.clone(), &library));
        current.flush().unwrap();
        drop(current);

        let (reopened, _) = SettingsStore::<DesktopSettings>::open_at(directory.path());
        let recents = reopened.get().resolved_recents();
        assert_eq!(recents.len(), 1);
        assert_eq!(recents[0].path(), managed);
        assert_eq!(recents[0].kind, LibraryKind::Managed);
    }

    #[test]
    fn appearance_changes_merge_with_new_recents() {
        let dir = std::env::temp_dir().join(format!("assetcraft-recents-{}", Uuid::new_v4()));
        let first = dir.join("first.sqlite");
        let second = dir.join("second.sqlite");
        let mut library = Library {
            id: Uuid::new_v4(),
            kind: assetcraft::LibraryKind::Linked,
            name: "First".to_owned(),
            created_at_unix_ms: 0,
            appearance: Appearance::default(),
        };

        let (mut current, _) = SettingsStore::<DesktopSettings>::open_at(&dir);
        current.update(|settings| settings.remember(first.clone(), &library));
        current.flush().unwrap();
        let (mut other, _) = SettingsStore::<DesktopSettings>::open_at(&dir);
        other.update(|settings| settings.remember(second.clone(), &library));
        other.flush().unwrap();

        library.appearance.icon = "star".to_owned();
        current.update(|settings| settings.remember(first.clone(), &library));
        current.flush().unwrap();
        let (reopened, _) = SettingsStore::<DesktopSettings>::open_at(&dir);
        let recents = reopened.get().resolved_recents();
        drop((reopened, other, current));
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(recents.len(), 2);
        assert!(recents.iter().any(|entry| entry.path() == second));
        let updated = recents.iter().find(|entry| entry.path() == first).unwrap();
        assert_eq!(updated.appearance, library.appearance);
    }

    #[test]
    fn hover_preview_setting_defaults_true_and_persists_toggle() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _) = SettingsStore::<DesktopSettings>::open_at(dir.path());
        assert!(store.get().hover_preview);
        store.update(|settings| settings.hover_preview = false);
        store.flush().unwrap();
        drop(store);

        let (reopened, _) = SettingsStore::<DesktopSettings>::open_at(dir.path());
        assert!(!reopened.get().hover_preview);
    }

    #[test]
    fn disable_all_ai_setting_defaults_false_and_persists_without_losing_ai_prefs() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _) = SettingsStore::<DesktopSettings>::open_at(dir.path());
        assert!(!store.get().disable_all_ai);
        store.update(|settings| {
            settings.auto_ocr = false;
            settings.semantic_profile = SemanticModelProfile::MaxEmbeddingGemma2;
            settings.semantic_perf = SemanticPerfProfile::Performance;
            settings.semantic_search_mode = SearchMode::Semantic;
            settings.disable_all_ai = true;
        });
        store.flush().unwrap();
        drop(store);

        let (reopened, _) = SettingsStore::<DesktopSettings>::open_at(dir.path());
        let saved = reopened.get();
        assert!(saved.disable_all_ai);
        assert!(!saved.auto_ocr);
        assert_eq!(
            saved.semantic_profile,
            SemanticModelProfile::MaxEmbeddingGemma2
        );
        assert_eq!(saved.semantic_perf, SemanticPerfProfile::Performance);
        assert_eq!(saved.semantic_search_mode, SearchMode::Semantic);
    }
}

mod settings_path {
    use super::{Path, PathBuf, local_file};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        local_file::encode_path(path).serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<PathBuf, D::Error> {
        let bytes = Vec::<u8>::deserialize(deserializer)?;
        local_file::decode_path(bytes).ok_or_else(|| serde::de::Error::custom("Invalid path"))
    }
}
