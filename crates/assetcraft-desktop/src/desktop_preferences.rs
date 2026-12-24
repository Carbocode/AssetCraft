use std::sync::Arc;

use assetcraft::{ComputeDevicePreference, SearchMode, SemanticModelProfile};
use craft::egui::{Context, Ui};
use craft::theme::variant::Tone;
use craft::theme::{
    AppDefaults, AppSizes, ComponentSet, ContrastChoice, Mode, ModeChoice, MotionChoice, Size,
    TextSize, ThemeDef, ThemeId, ThemePair, TypeRole, Variants,
};
use craft::theme_store::ui::ThemeChip;
use craft::theme_store::{
    SelectionChange, StoreOptions, SuiteClient, SuiteDir, SuiteView, SuiteWatch,
};
use craft::ui::buttons::Button;
use craft::ui::choice::RadioGroup;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _};
use craft::ui::display::{Shade, Text};
use craft::ui::layout_components::Row;
use craft::ui::menu::Menu;
use craft::ui::patterns::preferences::{
    Closed, GroupSpec, PageSpec, PrefValue, PreferencesDraft, PreferencesModel, PreferencesState,
    PreferencesWindow, RowKind, RowSpec,
};
use craft::ui::runtime::env::{Env, RootEnv, Word};

use super::desktop_recents::{self, StartupBehavior};
use super::desktop_semantic::SemanticPerfProfile;
use super::desktop_shortcuts::{
    CaptureResult, KeyBinding, QuickPreviewMode, ShortcutAction, ShortcutMap,
};
use super::desktop_subtitles::{
    SubtitleBackground, SubtitleColor, SubtitleFontSize, SubtitlePosition, SubtitlePreferences,
};

/// Global preferences edited in the Preferences window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GlobalPreferences {
    pub(super) startup_behavior: StartupBehavior,
    pub(super) hover_preview: bool,
    pub(super) disable_all_ai: bool,
    pub(super) auto_ocr: bool,
    pub(super) semantic_profile: SemanticModelProfile,
    pub(super) semantic_perf: SemanticPerfProfile,
    pub(super) semantic_compute: ComputeDevicePreference,
    pub(super) semantic_search_mode: SearchMode,
    pub(super) shortcuts: ShortcutMap,
    pub(super) quick_preview_mode: QuickPreviewMode,
    pub(super) subtitles: SubtitlePreferences,
}

impl Default for GlobalPreferences {
    fn default() -> Self {
        Self {
            startup_behavior: StartupBehavior::FileBrowser,
            hover_preview: true,
            disable_all_ai: false,
            auto_ocr: true,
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

/// Immediate side-effect actions triggered from buttons inside Preferences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreferencesAction {
    OpenOnboarding,
    OpenOcrModels,
    DownloadSemanticModel(SemanticModelProfile),
    CancelSemanticDownload,
    ImportSemanticModels(SemanticModelProfile),
    DeleteSemanticModel(SemanticModelProfile),
    DownloadSemanticAudioAddon,
    DeleteSemanticAudioAddon,
    UnloadSemanticModels,
}

/// Live Craft suite theme store connection (shared via `ArtCraft/themes/selection.json`).
pub(super) struct SuiteThemeState {
    client: SuiteClient,
    defaults: AppDefaults,
    favorites: Vec<ThemeId>,
}

impl SuiteThemeState {
    pub(super) fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let client = if cfg!(test) {
            SuiteClient::memory()
        } else {
            let dir = SuiteDir::resolve(false);
            SuiteClient::new(SuiteWatch::open(
                &dir,
                StoreOptions::new("assetcraft"),
                wake,
            ))
        };
        let default_theme =
            ThemeId::parse("craft.graphite").unwrap_or_else(|_| ThemeId::suite_default());
        let defaults = AppDefaults {
            theme: ThemePair::same(default_theme),
            mode: ModeChoice::System,
            size: Size::Comfortable,
            sizes: AppSizes::default(),
            set: ComponentSet::Productivity,
        };
        Self {
            client,
            defaults,
            favorites: desktop_recents::favorite_themes(),
        }
    }

    pub(super) fn view(&self) -> SuiteView {
        self.client.view()
    }

    pub(super) fn favorites(&self) -> &[ThemeId] {
        &self.favorites
    }

    pub(super) fn toggle_favorite(&mut self, id: &ThemeId) {
        self.favorites = desktop_recents::toggle_favorite_theme(id);
    }

    pub(super) fn apply_change(&mut self, change: SelectionChange) {
        if !change.is_empty() {
            self.client.change(change);
        }
    }

    /// Synchronizes the suite store and applies the resolved appearance to `env`.
    pub(super) fn sync_into_env(&mut self, ctx: &Context, env: &mut RootEnv) {
        let _ = self.client.sync();
        let selection = self.client.shown().with_defaults(&self.defaults);
        env.mode = selection.mode;
        env.density = selection.size;
        env.text_size = selection.text_size;
        env.contrast = selection.contrast;
        env.motion = selection.motion;
        let dark = env.resolved(ctx).mode == Mode::Dark;
        let chosen_id = if dark {
            selection.theme.dark
        } else {
            selection.theme.light
        };
        let is_builtin = craft::theme::builtins()
            .iter()
            .any(|builtin| builtin.id == chosen_id);
        if is_builtin {
            env.set_theme(chosen_id);
        } else if let Some(def) = self.client.theme(&chosen_id) {
            let updated = env.clone().library_theme(Arc::new(def));
            *env = updated;
        } else {
            env.set_theme(chosen_id);
        }
    }
}

/// Live runtime info displayed inside Preferences custom rows.
pub(super) struct PreferencesContextInfo {
    pub(super) system_dark: bool,
    pub(super) semantic_loaded: bool,
    pub(super) semantic_memory_label: String,
    pub(super) semantic_compute_label: String,
    pub(super) shared_model_folders_count: usize,
    pub(super) semantic_downloading: bool,
    pub(super) semantic_offline_importing: bool,
    pub(super) semantic_download_file: String,
    pub(super) semantic_download_bytes: u64,
    pub(super) semantic_download_total: u64,
}

/// Active Preferences dialog state.
pub(super) struct PreferencesDialog {
    pub(super) state: PreferencesState,
    saved: GlobalPreferences,
    draft: GlobalPreferences,
    appearance_draft: SelectionChange,
    recording_shortcut: Option<ShortcutAction>,
}

impl PreferencesDialog {
    pub(super) fn open(saved: GlobalPreferences, initial_page: Option<&str>) -> Self {
        let mut state = PreferencesState::default();
        if let Some(page) = initial_page {
            if saved.disable_all_ai && matches!(page, "ocr" | "semantic") {
                state.selected = "general".to_owned();
            } else {
                state.selected = page.to_owned();
            }
        } else {
            state.selected = "appearance".to_owned();
        }
        Self {
            state,
            draft: saved.clone(),
            saved,
            appearance_draft: SelectionChange::default(),
            recording_shortcut: None,
        }
    }

    pub(super) fn sync_live_globals(&mut self, live: &GlobalPreferences) {
        macro_rules! sync_field {
            ($field:ident) => {
                if self.draft.$field == self.saved.$field {
                    self.draft.$field = live.$field.clone();
                    self.saved.$field = live.$field.clone();
                } else {
                    self.saved.$field = live.$field.clone();
                }
            };
        }
        sync_field!(startup_behavior);
        sync_field!(hover_preview);
        sync_field!(disable_all_ai);
        sync_field!(auto_ocr);
        sync_field!(semantic_profile);
        sync_field!(semantic_perf);
        sync_field!(semantic_compute);
        sync_field!(semantic_search_mode);
        sync_field!(shortcuts);
        sync_field!(subtitles);
        if self.draft.disable_all_ai && matches!(self.state.selected.as_str(), "ocr" | "semantic") {
            self.state.selected = "general".to_owned();
        }
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        theme_state: &mut SuiteThemeState,
        info: &PreferencesContextInfo,
    ) -> PreferencesDialogOutcome {
        let mut draft = self.draft.clone();
        let mut appearance_draft = self.appearance_draft.clone();
        let mut recording_shortcut = self.recording_shortcut;
        let suite_view = theme_state.view();
        let favorites = theme_state.favorites().to_vec();
        let mut model = PreferencesSessionModel {
            saved: &mut self.saved,
            draft: &mut draft,
            appearance_draft: &mut appearance_draft,
            recording_shortcut: &mut recording_shortcut,
            suite_view: &suite_view,
            favorites: &favorites,
            info,
            toggled_favorite: None,
            actions: Vec::new(),
            committed_globals: None,
            committed_appearance: None,
        };
        let output = PreferencesWindow::new(Bind::bound(&mut self.state))
            .embedded()
            .show(ui, &mut model);
        let toggled_favorite = model.toggled_favorite.take();
        let actions = std::mem::take(&mut model.actions);
        let committed_globals = model.committed_globals.take();
        let committed_appearance = model.committed_appearance.take();
        self.draft = draft;
        self.appearance_draft = appearance_draft;
        self.recording_shortcut = recording_shortcut;
        if self.draft.disable_all_ai && matches!(self.state.selected.as_str(), "ocr" | "semantic") {
            self.state.selected = "general".to_owned();
        }

        if let Some(fav_id) = toggled_favorite {
            theme_state.toggle_favorite(&fav_id);
        }
        if let Some(change) = committed_appearance {
            theme_state.apply_change(change);
        }

        PreferencesDialogOutcome {
            closed: output.closed,
            applied_globals: committed_globals,
            actions,
        }
    }
}

pub(super) struct PreferencesDialogOutcome {
    pub(super) closed: Option<Closed>,
    pub(super) applied_globals: Option<(GlobalPreferences, GlobalPreferences)>,
    pub(super) actions: Vec<PreferencesAction>,
}

struct PreferencesSessionModel<'a> {
    saved: &'a mut GlobalPreferences,
    draft: &'a mut GlobalPreferences,
    appearance_draft: &'a mut SelectionChange,
    recording_shortcut: &'a mut Option<ShortcutAction>,
    suite_view: &'a SuiteView,
    favorites: &'a [ThemeId],
    info: &'a PreferencesContextInfo,
    toggled_favorite: Option<ThemeId>,
    actions: Vec<PreferencesAction>,
    committed_globals: Option<(GlobalPreferences, GlobalPreferences)>,
    committed_appearance: Option<SelectionChange>,
}

impl PreferencesSessionModel<'_> {
    fn startup_id(behavior: StartupBehavior) -> &'static str {
        match behavior {
            StartupBehavior::FileBrowser => "file_browser",
            StartupBehavior::LastLibrary => "last_library",
        }
    }

    fn profile_id(profile: SemanticModelProfile) -> &'static str {
        match profile {
            SemanticModelProfile::CompactSiglip2 => "standard",
            SemanticModelProfile::MaxEmbeddingGemma2 => "max",
        }
    }

    fn perf_id(perf: SemanticPerfProfile) -> &'static str {
        match perf {
            SemanticPerfProfile::Off => "off",
            SemanticPerfProfile::Eco => "eco",
            SemanticPerfProfile::Balanced => "balanced",
            SemanticPerfProfile::Performance => "performance",
        }
    }

    fn compute_id(compute: ComputeDevicePreference) -> &'static str {
        match compute {
            ComputeDevicePreference::Auto => "auto",
            ComputeDevicePreference::Gpu => "gpu",
            ComputeDevicePreference::CpuOnly => "cpu",
        }
    }

    fn search_mode_id(mode: SearchMode) -> &'static str {
        match mode {
            SearchMode::Hybrid => "hybrid",
            SearchMode::Keyword => "keyword",
            SearchMode::Semantic => "semantic",
        }
    }

    fn mode_id(mode: ModeChoice) -> &'static str {
        match mode {
            ModeChoice::System => "system",
            ModeChoice::Dark => "dark",
            ModeChoice::Light => "light",
        }
    }

    fn size_id(size: Size) -> &'static str {
        match size {
            Size::Compact => "compact",
            Size::Comfortable => "comfortable",
        }
    }

    fn text_size_id(size: TextSize) -> &'static str {
        match size {
            TextSize::Tiny => "tiny",
            TextSize::Small => "small",
            TextSize::Medium => "medium",
            TextSize::Large => "large",
        }
    }

    fn contrast_id(contrast: ContrastChoice) -> &'static str {
        match contrast {
            ContrastChoice::System => "system",
            ContrastChoice::Standard => "standard",
            ContrastChoice::High => "high",
        }
    }

    fn motion_id(motion: MotionChoice) -> &'static str {
        match motion {
            MotionChoice::System => "system",
            MotionChoice::Full => "full",
            MotionChoice::Reduced => "reduced",
            _ => "system",
        }
    }

    fn subtitle_font_size_id(size: SubtitleFontSize) -> &'static str {
        match size {
            SubtitleFontSize::Small => "small",
            SubtitleFontSize::Medium => "medium",
            SubtitleFontSize::Large => "large",
            SubtitleFontSize::ExtraLarge => "extra_large",
        }
    }

    fn subtitle_position_id(pos: SubtitlePosition) -> &'static str {
        match pos {
            SubtitlePosition::Bottom => "bottom",
            SubtitlePosition::Top => "top",
        }
    }

    fn subtitle_background_id(bg: SubtitleBackground) -> &'static str {
        match bg {
            SubtitleBackground::SemiTransparent => "semi_transparent",
            SubtitleBackground::Solid => "solid",
            SubtitleBackground::OutlineOnly => "outline_only",
        }
    }

    fn subtitle_color_id(color: SubtitleColor) -> &'static str {
        match color {
            SubtitleColor::White => "white",
            SubtitleColor::Yellow => "yellow",
            SubtitleColor::Cyan => "cyan",
        }
    }

    fn suite_themes(&self) -> Vec<ThemeDef> {
        let library = self
            .suite_view
            .snapshot
            .index
            .iter()
            .map(|entry| &entry.theme);
        craft::theme::builtins()
            .iter()
            .chain(library)
            .cloned()
            .collect()
    }

    fn show_theme_chips(&mut self, ui: &mut Ui, dark: bool) -> bool {
        let shown = self.appearance_draft.applied_to(&self.suite_view.shown);
        let mode = shown.mode.unwrap_or(ModeChoice::System);
        let dark_active = match mode {
            ModeChoice::Light => false,
            ModeChoice::Dark => true,
            _ => self.info.system_dark,
        };
        let chosen = if dark {
            shown.theme_dark.as_ref()
        } else {
            shown.theme_light.as_ref()
        };
        let themes = self.suite_themes();
        let fits = |theme: &&ThemeDef| {
            matches!(
                (theme.variants, dark),
                (Variants::Both, _) | (Variants::DarkOnly, true) | (Variants::LightOnly, false)
            )
        };
        let group_label = if dark {
            Word::plain("Dark Theme")
        } else {
            Word::plain("Light Theme")
        };
        let mut flipped = None;
        let group = RadioGroup::new(group_label, Bind::given(chosen.cloned()))
            .id_salt(("prefs-theme-chips", dark))
            .show(ui, |ui, _| {
                Row::new().wrap(true).show(ui, |ui, _| {
                    for theme in themes.iter().filter(|theme| fits(theme)) {
                        let favorite = self.favorites.contains(&theme.id);
                        let chip = ThemeChip::new(theme, dark)
                            .favorite(favorite)
                            .id_salt(theme.id.as_str())
                            .show(ui);
                        if chip.favorite_clicked {
                            flipped = Some(theme.id.clone());
                        }
                        let action = if favorite {
                            Word::plain("Remove from Favorites")
                        } else {
                            Word::plain("Add to Favorites")
                        };
                        let entries = [Entry::new((), action)];
                        if Menu::context(action, &chip.response)
                            .id_salt(("prefs-theme-menu", dark, theme.id.as_str()))
                            .pick(ui, &entries)
                            .picked
                            .is_some()
                        {
                            flipped = Some(theme.id.clone());
                        }
                    }
                    if dark == dark_active {
                        Text::new(Word::plain("Active"))
                            .role(TypeRole::Caption)
                            .tone(Tone::Accent)
                            .show(ui);
                    }
                });
            });
        if let Some(fav) = flipped {
            self.toggled_favorite = Some(fav);
        }
        if let Some(Some(id)) = group.output.value()
            && Some(id) != chosen
        {
            if dark {
                self.appearance_draft.theme_dark = Some(id.clone());
            } else {
                self.appearance_draft.theme_light = Some(id.clone());
            }
            return true;
        }
        false
    }
}

impl PreferencesModel for PreferencesSessionModel<'_> {
    fn pages(&self) -> Vec<PageSpec<'_>> {
        let shown_suite = self.appearance_draft.applied_to(&self.suite_view.shown);
        let appearance_rows = vec![
            RowSpec::new(
                "appearance.mode",
                "Appearance Mode",
                RowKind::choice(
                    Self::mode_id(shown_suite.mode.unwrap_or(ModeChoice::System)),
                    vec![
                        Entry::new("system", Word::plain("Sync with system")),
                        Entry::new("dark", Word::plain("Dark")),
                        Entry::new("light", Word::plain("Light")),
                    ],
                ),
            )
            .pills(false)
            .keywords("mode dark light system appearance theme"),
            RowSpec::new("appearance.light_theme", "Light Theme", RowKind::Custom)
                .keywords("light theme swatch palette color craft suite"),
            RowSpec::new("appearance.dark_theme", "Dark Theme", RowKind::Custom)
                .keywords("dark theme swatch palette color craft suite"),
            RowSpec::new(
                "appearance.size",
                "Size",
                RowKind::choice(
                    Self::size_id(shown_suite.size.unwrap_or_default()),
                    vec![
                        Entry::new("compact", Word::plain("Compact")),
                        Entry::new("comfortable", Word::plain("Comfortable")),
                    ],
                ),
            )
            .pills(false)
            .keywords("size density compact comfortable spacing"),
            RowSpec::new(
                "appearance.text_size",
                "UI Font Size",
                RowKind::choice(
                    Self::text_size_id(shown_suite.text_size.unwrap_or_default()),
                    vec![
                        Entry::new("tiny", Word::plain("Tiny")),
                        Entry::new("small", Word::plain("Small")),
                        Entry::new("medium", Word::plain("Medium")),
                        Entry::new("large", Word::plain("Large")),
                    ],
                ),
            )
            .pills(false)
            .keywords("font text size scale tiny small medium large"),
            RowSpec::new(
                "appearance.contrast",
                "Contrast",
                RowKind::choice(
                    Self::contrast_id(shown_suite.contrast.unwrap_or(ContrastChoice::System)),
                    vec![
                        Entry::new("system", Word::plain("Sync with system")),
                        Entry::new("standard", Word::plain("Standard")),
                        Entry::new("high", Word::plain("High")),
                    ],
                ),
            )
            .pills(false)
            .keywords("contrast accessibility high standard system"),
            RowSpec::new(
                "appearance.motion",
                "Motion",
                RowKind::choice(
                    Self::motion_id(shown_suite.motion.unwrap_or(MotionChoice::System)),
                    vec![
                        Entry::new("system", Word::plain("Sync with system")),
                        Entry::new("full", Word::plain("Full")),
                        Entry::new("reduced", Word::plain("Reduced")),
                    ],
                ),
            )
            .pills(false)
            .keywords("motion animation reduced accessibility"),
        ];

        let appearance_page = PageSpec::new("appearance", "Appearance", vec![])
            .keywords(
                "theme dark light system mode color density compact comfortable font size contrast motion suite",
            )
            .group(GroupSpec::new(
                Some("Interface & Suite Theme"),
                appearance_rows,
            ));

        let general_page = PageSpec::new(
            "general",
            "General",
            vec![
                RowSpec::new(
                    "general.startup_behavior",
                    "On startup",
                    RowKind::choice(
                        Self::startup_id(self.draft.startup_behavior),
                        vec![
                            Entry::new("file_browser", Word::plain("Open File Browser")),
                            Entry::new("last_library", Word::plain("Reopen last library")),
                        ],
                    ),
                )
                .keywords("startup launch open last library file browser home")
                .help("Choose whether AssetCraft starts in the File Browser or reopens your most recent library."),
                RowSpec::new(
                    "general.hover_preview",
                    "Hover preview on thumbnails",
                    RowKind::Bool(self.draft.hover_preview),
                )
                .keywords("hover scrub preview thumbnail video gif animation")
                .help("Scrub video frames and preview animations when hovering over library thumbnails."),
                RowSpec::new(
                    "general.disable_all_ai",
                    "Disable all AI features",
                    RowKind::Bool(self.draft.disable_all_ai),
                )
                .keywords("ai disable turn off hide ocr semantic embeddings similar tags local models")
                .help("Hide all AI controls, semantic search modes, OCR triggers, tag suggestions, and AI onboarding prompts. Core browsing, keyword (FTS5) search, color search, and external MCP stay unaffected, and existing indexed data is kept if you re-enable AI later."),
                RowSpec::new("general.onboarding", "Welcome setup", RowKind::Custom)
                    .keywords("onboarding welcome wizard setup first launch"),
                RowSpec::new(
                    "general.subtitles.auto_load",
                    "Auto-load sidecar subtitles",
                    RowKind::Bool(self.draft.subtitles.auto_load),
                )
                .keywords("subtitles captions srt vtt sidecar auto load video")
                .help("Automatically enable matching .srt or .vtt sidecar subtitles when opening a video."),
                RowSpec::new(
                    "general.subtitles.font_size",
                    "Subtitle font size",
                    RowKind::choice(
                        Self::subtitle_font_size_id(self.draft.subtitles.font_size),
                        vec![
                            Entry::new("small", Word::plain("Small")),
                            Entry::new("medium", Word::plain("Medium")),
                            Entry::new("large", Word::plain("Large")),
                            Entry::new("extra_large", Word::plain("Extra Large")),
                        ],
                    ),
                )
                .keywords("subtitles captions font size scale text video"),
                RowSpec::new(
                    "general.subtitles.position",
                    "Subtitle position",
                    RowKind::choice(
                        Self::subtitle_position_id(self.draft.subtitles.position),
                        vec![
                            Entry::new("bottom", Word::plain("Bottom")),
                            Entry::new("top", Word::plain("Top")),
                        ],
                    ),
                )
                .keywords("subtitles captions position bottom top video"),
                RowSpec::new(
                    "general.subtitles.background",
                    "Subtitle background",
                    RowKind::choice(
                        Self::subtitle_background_id(self.draft.subtitles.background),
                        vec![
                            Entry::new("semi_transparent", Word::plain("Semi-transparent")),
                            Entry::new("solid", Word::plain("Solid")),
                            Entry::new("outline_only", Word::plain("Outline only")),
                        ],
                    ),
                )
                .keywords("subtitles captions background pill box outline video"),
                RowSpec::new(
                    "general.subtitles.color",
                    "Subtitle text color",
                    RowKind::choice(
                        Self::subtitle_color_id(self.draft.subtitles.color),
                        vec![
                            Entry::new("white", Word::plain("White")),
                            Entry::new("yellow", Word::plain("Yellow")),
                            Entry::new("cyan", Word::plain("Cyan")),
                        ],
                    ),
                )
                .keywords("subtitles captions color white yellow cyan text video"),
            ],
        )
        .keywords("general startup browsing hover preview ai disable onboarding subtitles captions");

        let ocr_page = PageSpec::new(
            "ocr",
            "Local OCR",
            vec![
                RowSpec::new(
                    "ocr.auto_ocr",
                    "Automatic background OCR",
                    RowKind::Bool(self.draft.auto_ocr),
                )
                .keywords("ocr text extraction automatic background scan pdf image")
                .help("Automatically extract searchable text from new or modified images and scanned PDFs once OCR models are installed."),
                RowSpec::new("ocr.models", "OCR models", RowKind::Custom)
                    .keywords("ocr ocrs rten download install cache shared models"),
            ],
        )
        .keywords("ocr optical character recognition text pdf image");

        let semantic_page = PageSpec::new(
            "semantic",
            "Semantic AI",
            vec![
                RowSpec::new(
                    "semantic.profile",
                    "Model profile",
                    RowKind::choice(
                        Self::profile_id(self.draft.semantic_profile),
                        vec![
                            Entry::new("standard", Word::plain("Standard — SigLIP 2 INT8 (~394 MB)")),
                            Entry::new("max", Word::plain("Max — EmbeddingGemma 2 FP16 (~868 MB)")),
                        ],
                    ),
                )
                .keywords("model siglip embeddinggemma standard max ai")
                .help("Standard is fast and lightweight on CPU and GPU. Max adds higher multilingual accuracy, 8K text context, and optional audio search."),
                RowSpec::new(
                    "semantic.perf",
                    "Background indexing",
                    RowKind::choice(
                        Self::perf_id(self.draft.semantic_perf),
                        vec![
                            Entry::new("off", Word::plain("Off")),
                            Entry::new("eco", Word::plain("Eco (low CPU/GPU impact)")),
                            Entry::new("balanced", Word::plain("Balanced")),
                            Entry::new("performance", Word::plain("Performance (fastest)")),
                        ],
                    ),
                )
                .keywords("performance eco balanced off background indexing scheduler")
                .help("Controls how aggressively AssetCraft computes local embeddings in the background when a library is open."),
                RowSpec::new(
                    "semantic.compute",
                    "Compute device",
                    RowKind::choice(
                        Self::compute_id(self.draft.semantic_compute),
                        vec![
                            Entry::new("auto", Word::plain("Auto (GPU with CPU fallback)")),
                            Entry::new("gpu", Word::plain("Force GPU (Vulkan / Metal)")),
                            Entry::new("cpu", Word::plain("CPU only")),
                        ],
                    ),
                )
                .keywords("gpu vulkan metal cpu burn wgpu device compute acceleration")
                .help("Auto uses dedicated GPUs and Apple Silicon via Vulkan/Metal and falls back safely to CPU if unavailable."),
                RowSpec::new(
                    "semantic.search_mode",
                    "Default search mode",
                    RowKind::choice(
                        Self::search_mode_id(self.draft.semantic_search_mode),
                        vec![
                            Entry::new("hybrid", Word::plain("Hybrid (Keyword + Semantic)")),
                            Entry::new("keyword", Word::plain("Keyword only")),
                            Entry::new("semantic", Word::plain("Semantic only")),
                        ],
                    ),
                )
                .keywords("search mode hybrid keyword semantic rrf"),
                RowSpec::new("semantic.models", "Installed models", RowKind::Custom)
                    .keywords("download import remove unload ram memory audio addon"),
            ],
        )
        .keywords("semantic ai embeddings search similar tags gpu");

        let mut shortcut_rows: Vec<RowSpec<'_>> = ShortcutAction::ALL
            .iter()
            .map(|&action| {
                RowSpec::new(action.pref_key(), action.label(), RowKind::Custom)
                    .keywords(action.keywords())
            })
            .collect();
        shortcut_rows.push(
            RowSpec::new("shortcuts.reset_all", "Reset shortcuts", RowKind::Custom)
                .keywords("reset default restore keyboard shortcuts"),
        );
        let quick_preview_mode_id = match self.draft.quick_preview_mode {
            QuickPreviewMode::Hybrid => "hybrid",
            QuickPreviewMode::Toggle => "toggle",
            QuickPreviewMode::Hold => "hold",
        };
        let shortcuts_page = PageSpec::new("shortcuts", "Keyboard Shortcuts", vec![])
            .keywords("keyboard shortcuts hotkeys keybindings space quick preview hold toggle hybrid")
            .group(GroupSpec::new(
                Some("Quick Preview"),
                vec![
                    RowSpec::new(
                        "shortcuts.quick_preview_mode",
                        "Quick Preview behavior",
                        RowKind::choice(
                            quick_preview_mode_id,
                            vec![
                                Entry::new("hybrid", Word::plain("Hybrid (tap or hold)")),
                                Entry::new("toggle", Word::plain("Toggle (press to open / close)")),
                                Entry::new("hold", Word::plain("Hold (release to close)")),
                            ],
                        ),
                    )
                    .keywords("quick preview spacebar hold toggle hybrid tap release")
                    .help("Choose whether Quick Preview toggles on tap, closes when you release the key (hold), or supports both automatically (hybrid)."),
                ],
            ))
            .group(GroupSpec::new(
                Some("Workspace & Browsing Shortcuts"),
                shortcut_rows,
            ));

        let mut pages = vec![
            appearance_page,
            PageSpec::new("general", "General", vec![])
                .keywords(general_page.keywords)
                .group(GroupSpec::new(
                    Some("Workspace & Browsing"),
                    general_page.groups[0].rows.clone(),
                )),
            shortcuts_page,
        ];
        if !self.draft.disable_all_ai {
            pages.push(
                PageSpec::new("ocr", "Local OCR", vec![])
                    .keywords(ocr_page.keywords)
                    .group(GroupSpec::new(
                        Some("Local Text Extraction"),
                        ocr_page.groups[0].rows.clone(),
                    )),
            );
            pages.push(
                PageSpec::new("semantic", "Semantic AI", vec![])
                    .keywords(semantic_page.keywords)
                    .group(GroupSpec::new(
                        Some("Multimodal Semantic Search"),
                        semantic_page.groups[0].rows.clone(),
                    )),
            );
        }
        pages
    }

    fn set(&mut self, key: &str, value: PrefValue) {
        match (key, value) {
            ("appearance.mode", PrefValue::Choice(choice)) => {
                self.appearance_draft.mode = Some(match choice.as_str() {
                    "dark" => ModeChoice::Dark,
                    "light" => ModeChoice::Light,
                    _ => ModeChoice::System,
                });
            }
            ("appearance.size", PrefValue::Choice(choice)) => {
                self.appearance_draft.size = Some(match choice.as_str() {
                    "compact" => Size::Compact,
                    _ => Size::Comfortable,
                });
            }
            ("appearance.text_size", PrefValue::Choice(choice)) => {
                self.appearance_draft.text_size = Some(match choice.as_str() {
                    "tiny" => TextSize::Tiny,
                    "small" => TextSize::Small,
                    "large" => TextSize::Large,
                    _ => TextSize::Medium,
                });
            }
            ("appearance.contrast", PrefValue::Choice(choice)) => {
                self.appearance_draft.contrast = Some(match choice.as_str() {
                    "standard" => ContrastChoice::Standard,
                    "high" => ContrastChoice::High,
                    _ => ContrastChoice::System,
                });
            }
            ("appearance.motion", PrefValue::Choice(choice)) => {
                self.appearance_draft.motion = Some(match choice.as_str() {
                    "full" => MotionChoice::Full,
                    "reduced" => MotionChoice::Reduced,
                    _ => MotionChoice::System,
                });
            }
            ("general.startup_behavior", PrefValue::Choice(choice)) => {
                self.draft.startup_behavior = match choice.as_str() {
                    "last_library" => StartupBehavior::LastLibrary,
                    _ => StartupBehavior::FileBrowser,
                };
            }
            ("general.hover_preview", PrefValue::Bool(enabled)) => {
                self.draft.hover_preview = enabled;
            }
            ("general.disable_all_ai", PrefValue::Bool(disabled)) => {
                self.draft.disable_all_ai = disabled;
            }
            ("general.subtitles.auto_load", PrefValue::Bool(enabled)) => {
                self.draft.subtitles.auto_load = enabled;
            }
            ("general.subtitles.font_size", PrefValue::Choice(choice)) => {
                self.draft.subtitles.font_size = match choice.as_str() {
                    "small" => SubtitleFontSize::Small,
                    "large" => SubtitleFontSize::Large,
                    "extra_large" => SubtitleFontSize::ExtraLarge,
                    _ => SubtitleFontSize::Medium,
                };
            }
            ("general.subtitles.position", PrefValue::Choice(choice)) => {
                self.draft.subtitles.position = match choice.as_str() {
                    "top" => SubtitlePosition::Top,
                    _ => SubtitlePosition::Bottom,
                };
            }
            ("general.subtitles.background", PrefValue::Choice(choice)) => {
                self.draft.subtitles.background = match choice.as_str() {
                    "solid" => SubtitleBackground::Solid,
                    "outline_only" => SubtitleBackground::OutlineOnly,
                    _ => SubtitleBackground::SemiTransparent,
                };
            }
            ("general.subtitles.color", PrefValue::Choice(choice)) => {
                self.draft.subtitles.color = match choice.as_str() {
                    "yellow" => SubtitleColor::Yellow,
                    "cyan" => SubtitleColor::Cyan,
                    _ => SubtitleColor::White,
                };
            }
            ("shortcuts.quick_preview_mode", PrefValue::Choice(choice)) => {
                self.draft.quick_preview_mode = match choice.as_str() {
                    "toggle" => QuickPreviewMode::Toggle,
                    "hold" => QuickPreviewMode::Hold,
                    _ => QuickPreviewMode::Hybrid,
                };
            }
            ("ocr.auto_ocr", PrefValue::Bool(enabled)) => {
                self.draft.auto_ocr = enabled;
            }
            ("semantic.profile", PrefValue::Choice(choice)) => {
                self.draft.semantic_profile = match choice.as_str() {
                    "max" => SemanticModelProfile::MaxEmbeddingGemma2,
                    _ => SemanticModelProfile::CompactSiglip2,
                };
            }
            ("semantic.perf", PrefValue::Choice(choice)) => {
                self.draft.semantic_perf = match choice.as_str() {
                    "off" => SemanticPerfProfile::Off,
                    "eco" => SemanticPerfProfile::Eco,
                    "performance" => SemanticPerfProfile::Performance,
                    _ => SemanticPerfProfile::Balanced,
                };
            }
            ("semantic.compute", PrefValue::Choice(choice)) => {
                self.draft.semantic_compute = match choice.as_str() {
                    "gpu" => ComputeDevicePreference::Gpu,
                    "cpu" => ComputeDevicePreference::CpuOnly,
                    _ => ComputeDevicePreference::Auto,
                };
            }
            ("semantic.search_mode", PrefValue::Choice(choice)) => {
                self.draft.semantic_search_mode = match choice.as_str() {
                    "keyword" => SearchMode::Keyword,
                    "semantic" => SearchMode::Semantic,
                    _ => SearchMode::Hybrid,
                };
            }
            _ => {}
        }
    }

    fn custom_page(&mut self, _ui: &mut Ui, _page: &str) -> bool {
        false
    }

    fn custom_row(&mut self, ui: &mut Ui, key: &str) -> bool {
        let gap = Env::of(ui).tokens.space.gap.row;
        match key {
            "appearance.light_theme" => {
                return self.show_theme_chips(ui, false);
            }
            "appearance.dark_theme" => {
                return self.show_theme_chips(ui, true);
            }
            "general.onboarding" => {
                let caption = if self.draft.disable_all_ai {
                    "Re-open the first-launch assistant to review appearance."
                } else {
                    "Re-open the first-launch assistant to review appearance and local AI models."
                };
                ui.vertical(|ui| {
                    Text::new(Word::plain(caption))
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .show(ui);
                    ui.add_space(gap);
                    if Button::new(Word::plain("Run welcome setup…"))
                        .id_salt("prefs-run-onboarding")
                        .show(ui)
                        .clicked()
                    {
                        self.actions.push(PreferencesAction::OpenOnboarding);
                    }
                });
            }
            "ocr.models" => {
                let status = assetcraft::ocrs_model_status();
                let mb = (status.total_download_bytes as f64) / (1024.0 * 1024.0);
                ui.vertical(|ui| {
                    if status.installed {
                        Text::new(Word::plain(
                            "Installed (100% offline, pure-Rust ocrs + rten)",
                        ))
                        .role(TypeRole::Caption)
                        .tone(Tone::Good)
                        .show(ui);
                    } else {
                        Text::new(format!(
                            "Not installed (~{mb:.1} MB download, SHA-256 verified)"
                        ))
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .show(ui);
                    }
                    if let Some(dir) = status.install_dir {
                        Text::new(format!("Cache: {}", dir.display()))
                            .role(TypeRole::Caption)
                            .shade(Shade::Muted)
                            .show(ui);
                    }
                    if self.info.shared_model_folders_count > 0 {
                        Text::new(format!(
                            "Shared ArtCraft model folders detected: {}",
                            self.info.shared_model_folders_count
                        ))
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .show(ui);
                    }
                    if !status.installed {
                        ui.add_space(gap);
                        if Button::new(format!("Download OCR models (~{mb:.0} MB)…"))
                            .id_salt("prefs-download-ocr")
                            .show(ui)
                            .clicked()
                        {
                            self.actions.push(PreferencesAction::OpenOcrModels);
                        }
                    }
                });
            }
            "semantic.models" => {
                let profile = self.draft.semantic_profile;
                let status = assetcraft::semantic_model_status(profile);
                let mb = (status.total_download_bytes as f64) / (1024.0 * 1024.0);
                let audio_status = assetcraft::semantic_audio_addon_status();
                let audio_mb = (audio_status.total_download_bytes as f64) / (1024.0 * 1024.0);
                let busy = self.info.semantic_downloading;
                ui.vertical(|ui| {
                    if status.installed {
                        Text::new(format!(
                            "Installed · {} · {}",
                            self.info.semantic_memory_label, self.info.semantic_compute_label
                        ))
                        .role(TypeRole::Caption)
                        .tone(Tone::Good)
                        .show(ui);
                    } else {
                        Text::new(format!(
                            "Selected profile not installed (~{mb:.0} MB download, SHA-256 verified)"
                        ))
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .show(ui);
                    }
                    if let Some(dir) = status.install_dir {
                        Text::new(format!("Cache: {}", dir.display()))
                            .role(TypeRole::Caption)
                            .shade(Shade::Muted)
                            .show(ui);
                    }
                    if busy {
                        ui.add_space(gap);
                        let pct = if self.info.semantic_download_total > 0 {
                            (self.info.semantic_download_bytes as f32
                                / self.info.semantic_download_total as f32)
                                .clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let label = if self.info.semantic_offline_importing {
                            "Importing models from folder…".to_owned()
                        } else if self.info.semantic_download_file.is_empty() {
                            format!("Downloading… {:.0}%", pct * 100.0)
                        } else {
                            format!(
                                "Downloading {} ({:.0}%)",
                                self.info.semantic_download_file,
                                pct * 100.0
                            )
                        };
                        Text::new(label).role(TypeRole::Caption).show(ui);
                        ui.add(craft::egui::ProgressBar::new(pct).animate(true));
                        if !self.info.semantic_offline_importing {
                            ui.add_space(gap);
                            if Button::new(Word::plain("Cancel download"))
                                .id_salt("prefs-cancel-semantic-download")
                                .show(ui)
                                .clicked()
                            {
                                self.actions.push(PreferencesAction::CancelSemanticDownload);
                            }
                        }
                    } else {
                        ui.add_space(gap);
                        ui.horizontal_wrapped(|ui| {
                            if !status.installed
                                && Button::new(format!("Download (~{mb:.0} MB)"))
                                    .id_salt("prefs-download-semantic")
                                    .show(ui)
                                    .clicked()
                            {
                                self.actions
                                    .push(PreferencesAction::DownloadSemanticModel(profile));
                            }
                            if Button::new(Word::plain("Import from folder…"))
                                .id_salt("prefs-import-semantic")
                                .show(ui)
                                .clicked()
                            {
                                self.actions
                                    .push(PreferencesAction::ImportSemanticModels(profile));
                            }
                            if status.installed
                                && Button::new(Word::plain("Remove cached model"))
                                    .id_salt("prefs-delete-semantic")
                                    .show(ui)
                                    .clicked()
                            {
                                self.actions
                                    .push(PreferencesAction::DeleteSemanticModel(profile));
                            }
                            if self.info.semantic_loaded
                                && Button::new(Word::plain("Unload from RAM"))
                                    .id_salt("prefs-unload-semantic")
                                    .show(ui)
                                    .clicked()
                            {
                                self.actions.push(PreferencesAction::UnloadSemanticModels);
                            }
                        });
                        if profile == SemanticModelProfile::MaxEmbeddingGemma2 && status.installed {
                            ui.add_space(gap);
                            ui.horizontal_wrapped(|ui| {
                                let audio_label = if audio_status.installed {
                                    "Audio search add-on: Installed"
                                } else {
                                    "Optional audio search add-on: Not installed"
                                };
                                Text::new(Word::plain(audio_label))
                                    .role(TypeRole::Caption)
                                    .shade(Shade::Muted)
                                    .show(ui);
                                if audio_status.installed {
                                    if Button::new(Word::plain("Remove audio add-on"))
                                        .id_salt("prefs-delete-semantic-audio")
                                        .show(ui)
                                        .clicked()
                                    {
                                        self.actions
                                            .push(PreferencesAction::DeleteSemanticAudioAddon);
                                    }
                                } else if Button::new(format!(
                                    "Download audio add-on (~{audio_mb:.0} MB)"
                                ))
                                .id_salt("prefs-download-semantic-audio")
                                .show(ui)
                                .clicked()
                                {
                                    self.actions
                                        .push(PreferencesAction::DownloadSemanticAudioAddon);
                                }
                            });
                        }
                    }
                });
            }
            "shortcuts.reset_all" => {
                let mut reset_clicked = false;
                ui.horizontal_wrapped(|ui| {
                    if Button::new(Word::plain("Reset all shortcuts to defaults"))
                        .id_salt("prefs-reset-all-shortcuts")
                        .enabled(self.draft.shortcuts.any_customized())
                        .show(ui)
                        .clicked()
                    {
                        self.draft.shortcuts.reset_all();
                        *self.recording_shortcut = None;
                        reset_clicked = true;
                    }
                });
                return reset_clicked;
            }
            key if ShortcutAction::from_pref_key(key).is_some() => {
                if let Some(action) = ShortcutAction::from_pref_key(key) {
                    let is_recording = *self.recording_shortcut == Some(action);
                    let mut changed = false;
                    if is_recording {
                        match KeyBinding::capture_from_ui(ui) {
                            CaptureResult::Captured(binding) => {
                                self.draft.shortcuts.set(action, binding);
                                *self.recording_shortcut = None;
                                changed = true;
                            }
                            CaptureResult::Cancelled => {
                                *self.recording_shortcut = None;
                            }
                            CaptureResult::None => {}
                        }
                    }
                    let binding = self.draft.shortcuts.binding(action);
                    let conflict = self.draft.shortcuts.conflict(action, &binding);
                    ui.vertical(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            let label = if is_recording {
                                "Press keys… (Esc to cancel)".to_owned()
                            } else {
                                binding.display_label()
                            };
                            if Button::new(label)
                                .id_salt(("prefs-shortcut-capture", key))
                                .show(ui)
                                .clicked()
                            {
                                *self.recording_shortcut =
                                    if is_recording { None } else { Some(action) };
                            }
                            if !self.draft.shortcuts.is_default(action)
                                && Button::new(Word::plain("Reset"))
                                    .id_salt(("prefs-shortcut-reset", key))
                                    .show(ui)
                                    .clicked()
                            {
                                self.draft.shortcuts.reset(action);
                                if is_recording {
                                    *self.recording_shortcut = None;
                                }
                                changed = true;
                            }
                        });
                        if let Some(other) = conflict {
                            Text::new(format!("Conflicts with {}", other.label()))
                                .role(TypeRole::Caption)
                                .tone(Tone::Warn)
                                .show(ui);
                        }
                    });
                    return changed;
                }
            }
            _ => {}
        }
        false
    }

    fn reset_page(&mut self, page: &str) {
        let defaults = GlobalPreferences::default();
        match page {
            "appearance" => {
                let default_theme =
                    ThemeId::parse("craft.graphite").unwrap_or_else(|_| ThemeId::suite_default());
                self.appearance_draft.mode = Some(ModeChoice::System);
                self.appearance_draft.theme_light = Some(default_theme.clone());
                self.appearance_draft.theme_dark = Some(default_theme);
                self.appearance_draft.size = Some(Size::Comfortable);
                self.appearance_draft.text_size = Some(craft::theme::TextSize::default());
                self.appearance_draft.contrast = Some(craft::theme::ContrastChoice::System);
                self.appearance_draft.motion = Some(craft::theme::MotionChoice::System);
            }
            "general" => {
                self.draft.startup_behavior = defaults.startup_behavior;
                self.draft.hover_preview = defaults.hover_preview;
                self.draft.disable_all_ai = defaults.disable_all_ai;
                self.draft.subtitles = defaults.subtitles;
            }
            "shortcuts" => {
                self.draft.shortcuts.reset_all();
                *self.recording_shortcut = None;
            }
            "ocr" => {
                self.draft.auto_ocr = defaults.auto_ocr;
            }
            "semantic" => {
                self.draft.semantic_profile = defaults.semantic_profile;
                self.draft.semantic_perf = defaults.semantic_perf;
                self.draft.semantic_compute = defaults.semantic_compute;
                self.draft.semantic_search_mode = defaults.semantic_search_mode;
            }
            _ => {}
        }
    }
}

impl PreferencesDraft for PreferencesSessionModel<'_> {
    fn differs(&self) -> bool {
        *self.draft != *self.saved || !self.appearance_draft.is_empty()
    }

    fn apply(&mut self) -> Result<(), String> {
        if *self.draft != *self.saved {
            let prev = self.saved.clone();
            *self.saved = self.draft.clone();
            self.committed_globals = Some((prev, self.draft.clone()));
        }
        if !self.appearance_draft.is_empty() {
            self.committed_appearance = Some(std::mem::take(self.appearance_draft));
        }
        Ok(())
    }

    fn cancel(&mut self) {
        *self.draft = self.saved.clone();
        *self.appearance_draft = SelectionChange::default();
        *self.recording_shortcut = None;
    }
}
