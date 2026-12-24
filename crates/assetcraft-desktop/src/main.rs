#![deny(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod desktop_animation;
#[path = "desktop_animation/presentation.rs"]
mod desktop_animation_presentation;
mod desktop_apng;
mod desktop_audio;
mod desktop_background_jobs;
mod desktop_cad_gpu;
mod desktop_clipboard;
mod desktop_command;
mod desktop_comments;
mod desktop_dialogs;
mod desktop_directory_watch;
mod desktop_documents;
mod desktop_drag_out;
#[cfg(any(target_os = "linux", test))]
mod desktop_drag_out_linux;
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod desktop_drag_out_wayland;
mod desktop_extensions;
mod desktop_extra;
mod desktop_file_browser;
#[cfg(target_os = "linux")]
mod desktop_file_transfer_linux;
#[cfg(target_os = "macos")]
mod desktop_file_transfer_macos;
mod desktop_files;
mod desktop_gpu_common;
mod desktop_hdr_gpu;
mod desktop_models;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod desktop_move_recovery;
mod desktop_movie_audio;
mod desktop_ocr;
mod desktop_onboarding;
mod desktop_operations;
mod desktop_player;
mod desktop_preferences;
mod desktop_recents;
mod desktop_scene_gpu;
mod desktop_scene_gpu_thumb;
mod desktop_scene_render;
mod desktop_scene_viewer;
mod desktop_semantic;
mod desktop_shell;
mod desktop_shortcuts;
mod desktop_sound;
mod desktop_subtitles;
mod desktop_text_page;
mod desktop_text_syntax;
mod desktop_texture_gpu;
mod desktop_textures;
mod desktop_thumbnails;
mod desktop_transport;
mod desktop_trash;
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod desktop_trash_windows;
mod desktop_undo;
mod desktop_video;
mod desktop_video_gpu;
mod desktop_viewer;
mod desktop_watch_folders;

use assetcraft::{
    Added, Appearance, Asset, AssetState, AssetView, Catalog, Category, EmptyTrash, Error, Format,
    Library, LibraryKind, ManagedAssetFile, ManagedDependent, MetadataEdit, Organization,
    RelinkPlan, WatchFolder,
};
use craft::behavior::{
    ColumnKey, ColumnWidth, DisplayOrder, EditPolicy, Flow, IconId, ItemSource, SizeHint, keyed,
    placement::Defaults,
    selection::{Selection, SelectionChange},
};
use craft::color_ui::ui::{ColorPicker, PickedColor};
use craft::dialogs::service::{FilePanels, FileService};
use craft::egui::{Align, Context, Frame, Layout, Margin, Rect, Ui, UiBuilder, ViewportCommand};
use craft::host::queue::{JobQueue, Priority, QueueOptions};
use craft::host::{AppInfo, Host, Wake};
use craft::host::{PickId, PickRequest, Picked};
use craft::i18n::Word;
use craft::theme::ControlSize;
use craft::theme::variant::{Tone, Variant};
use craft::theme::{LabelColor, ModeChoice, ThemeId, TypeRole};
use craft::ui::buttons::{Button, IconButton, PopupMark};
use craft::ui::choice::{Checkbox, Rating, Segmented, Switch};
use craft::ui::contract::{
    ActivateOn, Bind, CollectionEvent, ColumnSpec, DropAt, DropKind, DropPlace, Entry, Pad,
    PaneEdge, Props, RowHeight, RowPreview, Scroll, SelectMode, ShellPane, Show, ShowCollection,
    ShowContainer, Sizing, Trigger,
};
use craft::ui::dialog::{Dialog, DialogHost};
use craft::ui::display::{Divider, Elide, Icon, Picture, Shade, Text};
use craft::ui::layout_components::{Row as ControlRow, Stack};
use craft::ui::list::{
    List, ListRow, ListWords, OpenSet, ThumbAspect, ThumbSize, TreeLeaves, label_color_label,
};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::popover::{DropVeil, Popover};
use craft::ui::primitives::{ContentPainterCx, IconSpec, TextRun};
use craft::ui::runtime::access::{Politeness, PopupKind, announce};
use craft::ui::runtime::drag::{self, OsFiles};
use craft::ui::runtime::env::{Env, RootEnv, WindowKey};
use craft::ui::runtime::focus::FocusRequest;
use craft::ui::runtime::frame::FrameInput;
use craft::ui::runtime::toast::{self, Toast};
use craft::ui::sections::{DialogRole, FooterButton, Section};
use craft::ui::shell::app::{AppSpec, ShellApp};
use craft::ui::shell::embed::CloseDecision;
use craft::ui::shell::{AppShell, ShellRegion, TitleBar};
use craft::ui::style::{DataColor, GlyphRole, Ink, StyleCx, UiTokens};
use craft::ui::table::Table;
use craft::ui::text::{SelectableText, TextField};
use craft::ui::tile_grid::{
    CaptionPlace, GridEvent, GridZoom, Tile, TileGrid, TileGroup, TileStatus, TileZoom, ZoomStep,
};
use craft::ui::value_drag::Slider;
use craft::window::Prefix;
use craft::window::policy::{
    Backend, Frame as WindowFrame, Os, Runtime, TitleBarPref, WindowKind, decide, decide_for,
};
use desktop_background_jobs::{BackgroundJobManager, IncrementalTask};
use desktop_comments::{CommentChange, CommentEdit};
use desktop_file_browser::FileBrowser;
use desktop_files::{Directory, Edit as FileEdit};
use desktop_ocr::{AssetTextLoadJob, OcrModelDownloadDialog, OnDemandOcrJob, PendingOcrAction};
use desktop_onboarding::{OnboardingDialog, OnboardingFinishAction};
#[cfg(test)]
use desktop_operations::{convert_library, publish_converted_library};
use desktop_operations::{default_library_location, library_package_folder};
use desktop_preferences::{
    GlobalPreferences, PreferencesAction, PreferencesContextInfo, PreferencesDialog,
    SuiteThemeState,
};
use desktop_recents::{RecentLibrary, StartupBehavior};
use desktop_semantic::{
    OnDemandTagSuggestJob, PendingSemanticAction, SemanticModelDialog, SemanticPerfProfile,
    SharedSemanticEngine,
};
use desktop_shortcuts::{QuickPreviewMode, ShortcutAction, ShortcutMap};
use desktop_thumbnails::{
    ManagedPreview, PreviewSurface, Previews, SelectionPreview, paint_file_icon,
    paint_selection_ring,
};
use desktop_viewer::{Viewer, ViewerAction};
use futures_executor::block_on;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

const APP_ID: &str = "assetcraft";
const APP_ICON_PNG: &[u8] = include_bytes!("../../../assets/icon.png");
const LIBRARY_CATALOG: &str = "catalog.sqlite";

enum Pick {
    Open,
    OpenLibraryFolder,
    CreateLocation,
    ConversionLocation,
    Add,
    ImportEagleLibrary,
    ImportEaglePack,
    ImportEaglePackExtractDir(PathBuf),
    RelinkFolder(PathBuf),
    SearchByImage,
    ImportSemanticModels,
    WatchFolder,
    ExtensionSourceDest,
    SubtitleFile,
    ExportPalette {
        content: String,
        format_label: &'static str,
    },
}

#[derive(Clone)]
struct SemanticSearchCtx {
    engine: SharedSemanticEngine,
    profile: assetcraft::SemanticModelProfile,
    eg2_soft_tokens: usize,
    compute: assetcraft::ComputeDevicePreference,
    mode: assetcraft::SearchMode,
}

enum Operation {
    ReadDirectory(PathBuf, Option<usize>, Option<std::ffi::OsString>),
    RefreshDirectory(PathBuf),
    ReadTrash,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    EmptySystemTrash,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    RestoreTrash(desktop_trash::RestoreItem),
    MoveInto(Vec<PathBuf>, PathBuf, PathBuf),
    OpenFile(PathBuf),
    OpenManagedAsset(PathBuf, Uuid, PathBuf),
    PrepareManagedPreview(ManagedPreview, bool),
    ReadManagedResources(PathBuf, Uuid, [u8; 32]),
    InspectFile(PathBuf, usize),
    EditDisk(PathBuf, FileEdit),
    BatchDiskEdit(PathBuf, PathBuf, Vec<FileEdit>, &'static str),
    CopyLibraryAssetsToClipboard {
        catalog: PathBuf,
        library_kind: LibraryKind,
        assets: Vec<desktop_clipboard::CopiedLibraryAsset>,
        cut_from_category: Option<Uuid>,
    },
    ExportLibraryAssetsToFolder {
        catalog: PathBuf,
        assets: Vec<desktop_clipboard::CopiedLibraryAsset>,
        destination: PathBuf,
        current_dir: PathBuf,
    },
    SaveClipboardImageToFolder {
        folder: PathBuf,
        current_dir: PathBuf,
        png_bytes: Vec<u8>,
    },
    ImportClipboardImage {
        catalog: PathBuf,
        library_kind: LibraryKind,
        png_bytes: Vec<u8>,
        browse: Browse,
    },
    ApplyLibrarySteps {
        catalog: PathBuf,
        steps: Vec<desktop_undo::LibraryCatalogStep>,
        browse: Browse,
        semantic_ctx: Option<SemanticSearchCtx>,
        label: String,
        history_entry: Option<desktop_undo::LibraryUndoEntry>,
        is_undo: Option<bool>,
    },
    RunFileHistory {
        entry: desktop_undo::FileUndoEntry,
        is_undo: bool,
        current_dir: PathBuf,
    },
    Open(PathBuf),
    Upgrade(PathBuf, bool),
    Create(LibraryDraft),
    Add(ImportDraft, bool),
    ImportEagle(PathBuf, PathBuf, assetcraft::EagleImportOptions, Browse),
    CheckRelink(PathBuf, PathBuf, PathBuf),
    ApplyRelink(PathBuf, RelinkPlan, Browse),
    Find(PathBuf, Browse, Option<SemanticSearchCtx>, bool),
    FindSimilarAsset(PathBuf, Uuid, String, SemanticSearchCtx, Browse),
    FindSimilarImage(PathBuf, PathBuf, SemanticSearchCtx, Browse),
    ApplySuggestedTags(
        PathBuf,
        Vec<Uuid>,
        Vec<String>,
        Browse,
        Option<SemanticSearchCtx>,
    ),
    CreateCategory(PathBuf, Category),
    SetCategoryAppearance(PathBuf, Uuid, Appearance),
    MoveCategory(
        PathBuf,
        Uuid,
        Option<Uuid>,
        usize,
        Browse,
        Option<SemanticSearchCtx>,
    ),
    SetLibraryAppearance(PathBuf, Appearance),
    ForgetLibrary(PathBuf),
    ForgetMissingLibraries(Vec<PathBuf>),
    DeleteLibrary(PathBuf),
    ConvertLibrary(PathBuf, PathBuf, bool),
    EmptyTrash(PathBuf, LibraryKind, Browse),
    Edit(PathBuf, Uuid, AssetEdit, Browse, Option<SemanticSearchCtx>),
    Metadata(
        PathBuf,
        Vec<Uuid>,
        MetadataEdit,
        Browse,
        Option<SemanticSearchCtx>,
    ),
    UpdateLicense(
        PathBuf,
        Vec<Uuid>,
        assetcraft::LicenseUpdate,
        Browse,
        Option<SemanticSearchCtx>,
    ),
    DeleteCategory(PathBuf, Uuid, Browse),
    CreateSmartFolder(PathBuf, String, Appearance, assetcraft::SmartFolderRules),
    UpdateSmartFolder(
        PathBuf,
        Uuid,
        String,
        Appearance,
        assetcraft::SmartFolderRules,
        Browse,
    ),
    DeleteSmartFolder(PathBuf, Uuid, Browse),
    FindDuplicates(PathBuf, assetcraft::DuplicateKind),
    MergeDuplicates(PathBuf, Uuid, Vec<Uuid>, bool, Browse),
    CreateTag(PathBuf, String, Option<String>, Option<String>, Vec<String>),
    UpdateTag(
        PathBuf,
        String,
        String,
        Option<String>,
        Option<String>,
        Vec<String>,
    ),
    SaveNote(PathBuf, Uuid, String),
    EditComment(PathBuf, Uuid, CommentEdit),
    ListWatchFolders(PathBuf),
    AddWatchFolder(PathBuf, PathBuf, Option<Uuid>, bool),
    RemoveWatchFolder(PathBuf, Uuid),
    SetWatchFolderEnabled(PathBuf, Uuid, bool),
    ScanWatchFolder(PathBuf, Option<Uuid>),
    ExportAssetsToFolder(PathBuf, LibraryKind, Vec<Uuid>, PathBuf),
    RunExtensionAction {
        catalog: PathBuf,
        extension: assetcraft::InstalledExtension,
        action_id: String,
        asset_ids: Vec<Uuid>,
        options: BTreeMap<String, serde_json::Value>,
        browse: Browse,
    },
    SearchExtensionSource {
        extension: assetcraft::InstalledExtension,
        source_id: String,
        query: String,
        filters: BTreeMap<String, serde_json::Value>,
        generation: u64,
    },
    ImportFromExtensionSource {
        catalog: PathBuf,
        extension: assetcraft::InstalledExtension,
        source_id: String,
        item_id: String,
        variant_id: Option<String>,
        linked_dest_dir: Option<PathBuf>,
        browse: Browse,
    },
    ExtensionSourceAuthStart {
        extension: assetcraft::InstalledExtension,
        source_id: String,
        generation: u64,
    },
    ExtensionSourceAuthComplete {
        extension: assetcraft::InstalledExtension,
        source_id: String,
        code: String,
        generation: u64,
    },
}

enum AssetEdit {
    Favorite(bool),
    Trash(bool),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileFilter {
    Video,
    Audio,
    Model,
    Cad,
    Exact(Format),
}

impl FileFilter {
    fn label(self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Model => "3D Model",
            Self::Cad => "CAD",
            Self::Exact(fmt) => fmt.name(),
        }
    }

    fn matches(self, format: Format) -> bool {
        match self {
            Self::Video => format.is_video(),
            Self::Audio => format.is_audio(),
            Self::Model => format.is_model(),
            Self::Cad => format.is_cad(),
            Self::Exact(expected) => expected == format,
        }
    }

    fn expand_formats(self) -> Vec<String> {
        Format::ALL
            .iter()
            .copied()
            .filter(|&fmt| self.matches(fmt))
            .map(|fmt| fmt.as_str().to_owned())
            .collect()
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Filters {
    format: Option<FileFilter>,
    available: Option<bool>,
    tag: Option<String>,
    color: Option<[u8; 3]>,
    orientation: Option<assetcraft::OrientationFilter>,
    min_rating: Option<u8>,
    has_alpha: bool,
    is_animated: bool,
    is_hdr: bool,
    has_text: bool,
    has_c2pa: bool,
    is_ai_generated: bool,
    license: Option<String>,
}

impl Filters {
    fn to_rules(&self) -> Option<assetcraft::SmartFolderRules> {
        let mut rules = assetcraft::SmartFolderRules::default();
        let mut any = false;
        if let Some(filter) = self.format {
            // Constrain the semantic candidate set before ranking so the relative cutoff is
            // computed only over formats the browse view can actually display.
            rules.formats = filter.expand_formats();
            any = true;
        }
        if let Some([r, g, b]) = self.color
            && let Some(cf) = assetcraft::ColorFilter::from_hex(
                &format!("#{r:02x}{g:02x}{b:02x}"),
                assetcraft::search::DEFAULT_COLOR_TOLERANCE,
            )
        {
            rules.colors.push(cf);
            any = true;
        }
        if let Some(orient) = self.orientation {
            rules.orientation = Some(orient);
            any = true;
        }
        if let Some(min_rating) = self.min_rating {
            rules.min_rating = Some(min_rating);
            any = true;
        }
        if self.has_alpha {
            rules.has_alpha = Some(true);
            any = true;
        }
        if self.is_animated {
            rules.is_animated = Some(true);
            any = true;
        }
        if self.is_hdr {
            rules.is_hdr = Some(true);
            any = true;
        }
        if self.has_text {
            rules.has_text = Some(true);
            any = true;
        }
        if self.has_c2pa {
            rules.has_c2pa = Some(true);
            any = true;
        }
        if self.is_ai_generated {
            rules.is_ai_generated = Some(true);
            any = true;
        }
        if let Some(ref license) = self.license
            && !license.trim().is_empty()
        {
            rules.license = license.clone();
            any = true;
        }
        any.then_some(rules)
    }
}

const STANDARD_FILTER_COLORS: [(&str, [u8; 3]); 12] = [
    ("Red", [229, 57, 53]),
    ("Orange", [251, 140, 0]),
    ("Yellow", [253, 216, 53]),
    ("Green", [67, 160, 71]),
    ("Teal", [0, 172, 193]),
    ("Blue", [30, 136, 229]),
    ("Purple", [142, 36, 170]),
    ("Pink", [216, 27, 96]),
    ("Brown", [109, 76, 65]),
    ("White", [245, 245, 245]),
    ("Gray", [117, 117, 117]),
    ("Black", [33, 33, 33]),
];

fn rgb_to_hsl(rgb: [u8; 3]) -> (u16, u8, u8) {
    let r = f32::from(rgb[0]) / 255.0;
    let g = f32::from(rgb[1]) / 255.0;
    let b = f32::from(rgb[2]) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d <= 1e-6 {
        return (0, 0, (l * 100.0).round() as u8);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if (max - r).abs() <= 1e-6 {
        ((g - b) / d).rem_euclid(6.0) * 60.0
    } else if (max - g).abs() <= 1e-6 {
        (((b - r) / d) + 2.0) * 60.0
    } else {
        (((r - g) / d) + 4.0) * 60.0
    };
    (
        h.round().rem_euclid(360.0) as u16,
        (s * 100.0).round().clamp(0.0, 100.0) as u8,
        (l * 100.0).round().clamp(0.0, 100.0) as u8,
    )
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum AssetOrder {
    #[default]
    ViewDefault,
    Name,
    NameDescending,
    Newest,
    Oldest,
    Random,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Browse {
    view: AssetView,
    query: String,
    filters: Filters,
    order: AssetOrder,
    shuffle: Uuid,
    hide_subcategories: bool,
}

impl Browse {
    fn category(&self) -> Option<Uuid> {
        match self.view {
            AssetView::Category(id) => Some(id),
            _ => None,
        }
    }
}

#[derive(Clone, Default)]
struct LibraryDraft {
    name: String,
    kind: LibraryKind,
    location: Option<PathBuf>,
    focus_name: bool,
    appearance: Appearance,
}

struct ImportDraft {
    catalog: PathBuf,
    paths: Vec<PathBuf>,
    browse: Browse,
}

struct ManagedResources {
    files: Vec<ManagedAssetFile>,
    dependents: Vec<ManagedDependent>,
}

struct DraggedAssets(Vec<Uuid>);

struct DraggedFiles {
    paths: Vec<PathBuf>,
    preview_folders: [bool; 3],
}

struct CategoryDraft {
    category: Category,
    focus: bool,
}

const CATEGORY_NAME: ColumnKey = ColumnKey::new("category-name");
const DRAFT_CATEGORY: Uuid = Uuid::nil();
const APPEARANCE_ICONS: &[(&str, &str)] = &[
    ("folder", "Category"),
    ("image", "Image"),
    ("star", "Star"),
    ("bookmark", "Bookmark"),
    ("palette", "Palette"),
    ("brush", "Brush"),
    ("file", "Document"),
    ("play", "Play"),
    ("scan", "Scan"),
    ("pen_tool", "Vector"),
    ("text", "Typography"),
    ("layers", "Layers"),
    ("swatch_book", "Swatches"),
    ("diamond", "Geometry"),
    ("ruler", "Measurement"),
    ("chart_line", "Signal"),
    ("keyframe_linear", "Keyframe"),
    ("globe", "World"),
];

fn tag_icon(tag_infos: &BTreeMap<String, assetcraft::TagInfo>, tag: &str) -> IconSpec<'static> {
    if let Some(hex) = tag_infos.get(tag).and_then(|info| info.color.as_deref())
        && let Some([r, g, b]) = assetcraft::palette::parse_hex_color(hex)
    {
        IconSpec::swatch(craft::theme::Srgba::rgb(
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
        ))
    } else {
        IconSpec::svg(IconId::new("bookmark"))
    }
}

fn appearance_icon(appearance: &Appearance) -> IconSpec<'static> {
    let id = APPEARANCE_ICONS
        .iter()
        .find(|(id, _)| *id == appearance.icon)
        .map_or("folder", |(id, _)| *id);
    let icon = IconSpec::svg(IconId::new(id));
    let color = LabelColor::ALL
        .into_iter()
        .find(|color| Some(color.name()) == appearance.color.as_deref());
    match color {
        Some(color) => icon.data_color(DataColor::new(
            craft::theme::Srgba::from(color.swatch()).into(),
        )),
        None => icon,
    }
}

fn appearance_menu(ui: &mut Ui, current: &Appearance) -> Option<Appearance> {
    let mut appearance = current.clone();
    Menu::submenu_row(ui, Word::plain("Icon"), |ui, _| {
        for &(id, name) in APPEARANCE_ICONS {
            if MenuItem::new(Word::plain(name))
                .icon(IconSpec::svg(IconId::new(id)))
                .check(current.icon == id)
                .show(ui)
                .ran
            {
                appearance.icon = id.to_owned();
            }
        }
    });
    Menu::submenu_row(ui, Word::plain("Color"), |ui, _| {
        let words = ListWords::default();
        for color in std::iter::once(None).chain(LabelColor::ALL.into_iter().map(Some)) {
            let name = color.map(LabelColor::name);
            let icon = color.map_or_else(IconSpec::empty_swatch, |color| {
                IconSpec::swatch(color.swatch().into())
            });
            if MenuItem::new(label_color_label(color, &words))
                .icon(icon)
                .check(current.color.as_deref() == name)
                .show(ui)
                .ran
            {
                appearance.color = name.map(str::to_owned);
            }
        }
    });
    (appearance != *current).then_some(appearance)
}

const SHOW_IN_FILE_MANAGER: Word = Word::plain("Show in File Manager");

#[allow(clippy::too_many_arguments)]
fn library_dropdown(
    ui: &mut Ui,
    appearance: Option<&Appearance>,
    idle: bool,
    catalog_idle: bool,
    reveal_folder: Option<&std::path::Path>,
    ai_enabled: bool,
    auto_ocr: bool,
    hover_preview: bool,
    semantic_perf: SemanticPerfProfile,
    semantic_loaded: bool,
) -> Option<LibraryMenuAction> {
    let icon = match appearance {
        Some(appearance) => appearance_icon(appearance),
        _ => IconSpec::svg(IconId::new("bookmark")),
    };
    let opener = chrome_icon_with(icon, "Library actions")
        .popup(PopupKind::Menu)
        .popup_mark(PopupMark::Menu)
        .show(ui);
    let mut action = None;
    let _ = Menu::new(Word::plain("Library"))
        .opened_by(&opener, Trigger::Click)
        .show(ui, |ui, _| {
            if appearance.is_none() {
                if MenuItem::new(Word::plain("Create library…"))
                    .enabled(catalog_idle)
                    .icon(IconSpec::svg(IconId::new("plus")))
                    .show(ui)
                    .ran
                {
                    action = Some(LibraryMenuAction::Create);
                }
                Menu::submenu_row(ui, Word::plain("Import…"), |ui, _| {
                    if MenuItem::new(Word::plain("Library folder…"))
                        .enabled(catalog_idle)
                        .show(ui)
                        .ran
                    {
                        action = Some(LibraryMenuAction::OpenFolder);
                    }
                    if MenuItem::new(Word::plain("Catalog file…"))
                        .enabled(catalog_idle)
                        .show(ui)
                        .ran
                    {
                        action = Some(LibraryMenuAction::Open);
                    }
                });
            }
            if let Some(folder) = reveal_folder
                && MenuItem::new(SHOW_IN_FILE_MANAGER)
                    .enabled(idle)
                    .icon(IconSpec::svg(IconId::new("folder_open")))
                    .show(ui)
                    .ran
            {
                let folder = folder.to_path_buf();
                action = Some(if appearance.is_some() {
                    LibraryMenuAction::Reveal(folder)
                } else {
                    LibraryMenuAction::RevealDefault(folder)
                });
            }
            if MenuItem::new(Word::plain("Animated hover previews"))
                .check(hover_preview)
                .show(ui)
                .ran
            {
                action = Some(LibraryMenuAction::ToggleHoverPreview);
            }
            if MenuItem::new(Word::plain("Extensions…"))
                .icon(IconSpec::svg(IconId::new("sparkles")))
                .show(ui)
                .ran
            {
                action = Some(LibraryMenuAction::ManageExtensions);
            }
            let Some(appearance) = appearance else {
                return;
            };
            if catalog_idle {
                if MenuItem::new(Word::plain("Browse Extension Sources…"))
                    .icon(IconSpec::svg(IconId::new("search")))
                    .show(ui)
                    .ran
                {
                    action = Some(LibraryMenuAction::BrowseExtensionSources);
                }
                Menu::submenu_row(ui, Word::plain("Import from Eagle…"), |ui, _| {
                    if MenuItem::new(Word::plain("Eagle library (.library)…"))
                        .icon(IconSpec::svg(IconId::new("folder_open")))
                        .show(ui)
                        .ran
                    {
                        action = Some(LibraryMenuAction::ImportEagleLibrary);
                    }
                    if MenuItem::new(Word::plain("Eagle pack (.eaglepack)…"))
                        .icon(IconSpec::svg(IconId::new("plus")))
                        .show(ui)
                        .ran
                    {
                        action = Some(LibraryMenuAction::ImportEaglePack);
                    }
                });
                if MenuItem::new(Word::plain("Re-index library"))
                    .icon(IconSpec::svg(IconId::new("refresh")))
                    .show(ui)
                    .ran
                {
                    action = Some(LibraryMenuAction::Reindex);
                }
                if ai_enabled {
                    if MenuItem::new(Word::plain("Run OCR on library"))
                        .icon(IconSpec::svg(IconId::new("search")))
                        .show(ui)
                        .ran
                    {
                        action = Some(LibraryMenuAction::RunOcr);
                    }
                    if MenuItem::new(Word::plain("Auto-OCR in background"))
                        .check(auto_ocr)
                        .show(ui)
                        .ran
                    {
                        action = Some(LibraryMenuAction::ToggleAutoOcr);
                    }
                    Menu::submenu_row(ui, Word::plain("Semantic AI"), |ui, _| {
                        if MenuItem::new(Word::plain("Run semantic indexing"))
                            .icon(IconSpec::svg(IconId::new("search")))
                            .show(ui)
                            .ran
                        {
                            action = Some(LibraryMenuAction::RunSemantic);
                        }
                        if MenuItem::new(Word::plain("Re-index semantic embeddings"))
                            .icon(IconSpec::svg(IconId::new("refresh")))
                            .show(ui)
                            .ran
                        {
                            action = Some(LibraryMenuAction::ReindexSemantic);
                        }
                        if MenuItem::new(Word::plain("Manage semantic models…"))
                            .show(ui)
                            .ran
                        {
                            action = Some(LibraryMenuAction::ManageSemanticModels);
                        }
                        Divider::horizontal().show(ui);
                        Menu::submenu_row(ui, Word::plain("Background profile"), |ui, _| {
                            for perf in SemanticPerfProfile::ALL {
                                if MenuItem::new(Word::plain(perf.label()))
                                    .check(semantic_perf == perf)
                                    .show(ui)
                                    .ran
                                {
                                    action = Some(LibraryMenuAction::SetSemanticPerf(perf));
                                }
                            }
                        });
                        if semantic_loaded
                            && MenuItem::new(Word::plain("Unload AI models from RAM"))
                                .show(ui)
                                .ran
                        {
                            action = Some(LibraryMenuAction::UnloadSemanticModels);
                        }
                    });
                }
                if MenuItem::new(Word::plain("Find duplicates…"))
                    .icon(IconSpec::svg(IconId::new("search")))
                    .show(ui)
                    .ran
                {
                    action = Some(LibraryMenuAction::FindDuplicates);
                }
                if MenuItem::new(Word::plain("Watched Folders…"))
                    .icon(IconSpec::svg(IconId::new("folder_open")))
                    .show(ui)
                    .ran
                {
                    action = Some(LibraryMenuAction::WatchFolders);
                }
                Menu::submenu_row(ui, Word::plain("Edit"), |ui, _| {
                    if let Some(appearance) = appearance_menu(ui, appearance) {
                        action = Some(LibraryMenuAction::SetAppearance(appearance));
                    }
                });
            }
        });
    action
}

const NAVIGATION_ITEMS: [(Option<AssetView>, &str, &str); 7] = [
    (Some(AssetView::All), "All assets", "layout_grid"),
    (Some(AssetView::Random), "Random", "refresh"),
    (Some(AssetView::Recent), "Recently added", "clock"),
    (Some(AssetView::Favorites), "Favorites", "star"),
    (Some(AssetView::Untagged), "Untagged", "bookmark"),
    (None, "All Tags", "bookmark"),
    (Some(AssetView::Trash), "Trash", "trash"),
];

fn category_is_descendant(categories: &[Category], candidate: Uuid, ancestor: Uuid) -> bool {
    let mut cursor = Some(candidate);
    let mut visited = HashSet::new();
    while let Some(id) = cursor {
        if id == ancestor {
            return true;
        }
        if !visited.insert(id) {
            break;
        }
        cursor = categories
            .iter()
            .find(|c| c.id == id)
            .and_then(|c| c.parent);
    }
    false
}

fn category_sibling_position(categories: &[Category], id: Uuid) -> Option<(Option<Uuid>, usize)> {
    let parent = categories.iter().find(|c| c.id == id)?.parent;
    let index = categories
        .iter()
        .filter(|c| c.parent == parent)
        .position(|c| c.id == id)?;
    Some((parent, index))
}

fn resolve_category_reorder(
    categories: &[Category],
    tree_rows: &[(Uuid, Option<Uuid>)],
    open: &OpenSet<Uuid>,
    dragged: Uuid,
    new_parent: Option<Uuid>,
    to_display_index: usize,
) -> Option<(Option<Uuid>, usize)> {
    if dragged == DRAFT_CATEGORY {
        return None;
    }
    if new_parent == Some(DRAFT_CATEGORY)
        || new_parent == Some(dragged)
        || new_parent.is_some_and(|p| category_is_descendant(categories, p, dragged))
    {
        return None;
    }
    let (old_parent, old_index) = category_sibling_position(categories, dragged)?;

    // Build the display order with `dragged` (and its subtree) removed, matching `ReorderMove::to`.
    let remaining: Vec<(Uuid, Option<Uuid>)> = tree_rows
        .iter()
        .copied()
        .filter(|&(id, _)| {
            id != DRAFT_CATEGORY
                && id != dragged
                && !category_is_descendant(categories, id, dragged)
        })
        .collect();
    let clamped = to_display_index.min(remaining.len());

    // If dropping into a collapsed parent category, append at the end of its existing children;
    // otherwise place at the exact sibling position corresponding to the display drop index.
    let new_index = if let Some(parent) = new_parent
        && !open.is_open(&parent)
    {
        categories
            .iter()
            .filter(|c| c.parent == Some(parent) && c.id != dragged)
            .count()
    } else {
        remaining[..clamped]
            .iter()
            .filter(|&&(_, parent)| parent == new_parent)
            .count()
    };

    if new_parent == old_parent && new_index == old_index {
        return None;
    }
    Some((new_parent, new_index))
}

struct CategoryTree<'a> {
    rows: Vec<(&'a Category, usize)>,
    children: HashMap<Option<Uuid>, Vec<&'a Category>>,
    open: &'a OpenSet<Uuid>,
    /// While dragging a category, report every non-draft category as a valid group container
    /// so `craft`'s native `ReorderRule::into_groups()` allows dropping onto leaf subcategories too.
    allow_drop_into_leaves: bool,
}

impl<'a> CategoryTree<'a> {
    fn new(
        categories: &'a [Category],
        draft: Option<&'a Category>,
        open: &'a OpenSet<Uuid>,
        allow_drop_into_leaves: bool,
    ) -> Self {
        let mut children: HashMap<_, Vec<_>> = HashMap::new();
        for category in categories.iter().chain(draft) {
            children.entry(category.parent).or_default().push(category);
        }
        let mut rows = Vec::new();
        let mut pending = Vec::new();
        if let Some(roots) = children.get(&None) {
            pending.extend(roots.iter().rev().map(|&category| (category, 0)));
        }
        while let Some((category, depth)) = pending.pop() {
            rows.push((category, depth));
            if open.is_open(&category.id)
                && let Some(branch) = children.get(&Some(category.id))
            {
                pending.extend(branch.iter().rev().map(|&child| (child, depth + 1)));
            }
        }
        Self {
            rows,
            children,
            open,
            allow_drop_into_leaves,
        }
    }

    fn has_real_children(&self, at: usize) -> bool {
        self.children.contains_key(&Some(self.key(at)))
    }
}

impl DisplayOrder<Uuid> for CategoryTree<'_> {
    fn len(&self) -> usize {
        self.rows.len()
    }
    fn key(&self, at: usize) -> Uuid {
        self.rows[at].0.id
    }
    fn index_of(&self, key: &Uuid) -> Option<usize> {
        self.rows
            .iter()
            .position(|(category, _)| category.id == *key)
    }
    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        Some(Cow::Borrowed(&self.rows[at].0.name))
    }
    fn depth(&self, at: usize) -> usize {
        self.rows[at].1
    }
    fn has_children(&self, at: usize) -> bool {
        if self.allow_drop_into_leaves {
            self.key(at) != DRAFT_CATEGORY
        } else {
            self.has_real_children(at)
        }
    }
    fn open(&self, at: usize) -> bool {
        self.open.is_open(&self.key(at))
    }
}

impl ItemSource<Uuid> for CategoryTree<'_> {}

struct Row {
    preview_path: PathBuf,
    asset: Asset,
    available: bool,
    file: Option<FileInfo>,
    state: AssetState,
}

struct FileInfo {
    bytes: u64,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum GridEntry {
    Asset { id: Uuid, category: Option<Uuid> },
    Category(Uuid),
}

impl GridEntry {
    fn asset(self) -> Option<Uuid> {
        match self {
            Self::Asset { id, .. } => Some(id),
            Self::Category(_) => None,
        }
    }
}

fn unique_assets(entries: &[GridEntry]) -> Vec<Uuid> {
    let mut seen = HashSet::new();
    entries
        .iter()
        .filter_map(|entry| entry.asset())
        .filter(|id| seen.insert(*id))
        .collect()
}

struct LibraryList<'a> {
    entries: Vec<GridEntry>,
    index: HashMap<GridEntry, usize>,
    rows: &'a [Row],
    positions: &'a HashMap<Uuid, usize>,
    categories: &'a [Category],
    category_positions: HashMap<Uuid, usize>,
    organization: &'a Organization,
}

impl<'a> LibraryList<'a> {
    fn new(
        grid: &AssetGrid,
        rows: &'a [Row],
        positions: &'a HashMap<Uuid, usize>,
        categories: &'a [Category],
        organization: &'a Organization,
    ) -> Self {
        let entries: Vec<_> = grid
            .groups
            .iter()
            .filter(|group| group.depth == 0)
            .map(|group| group.key)
            .chain(grid.direct_entries().iter().copied())
            .collect();
        let index = entries
            .iter()
            .enumerate()
            .map(|(at, key)| (*key, at))
            .collect();
        let category_positions = categories
            .iter()
            .enumerate()
            .map(|(at, category)| (category.id, at))
            .collect();
        Self {
            entries,
            index,
            rows,
            positions,
            categories,
            category_positions,
            organization,
        }
    }

    fn category(&self, id: Uuid) -> Option<&Category> {
        self.category_positions
            .get(&id)
            .and_then(|at| self.categories.get(*at))
    }

    fn count(&self, id: Uuid) -> u64 {
        self.organization
            .counts
            .get(&AssetView::Category(id))
            .copied()
            .unwrap_or(0)
    }
}

impl DisplayOrder<GridEntry> for LibraryList<'_> {
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn key(&self, at: usize) -> GridEntry {
        self.entries[at]
    }

    fn index_of(&self, key: &GridEntry) -> Option<usize> {
        self.index.get(key).copied()
    }

    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        match self.key(at) {
            GridEntry::Category(id) => self
                .category(id)
                .map(|category| Cow::Borrowed(category.name.as_str())),
            GridEntry::Asset { id, .. } => self
                .positions
                .get(&id)
                .and_then(|at| self.rows.get(*at))
                .map(|row| Cow::Borrowed(row.asset.display_name.as_str())),
        }
    }
}

impl ItemSource<GridEntry> for LibraryList<'_> {}

#[test]
fn library_list_keeps_direct_assets_and_immediate_subcategory_rows() {
    let parent = Uuid::new_v4();
    let child = GridEntry::Category(Uuid::new_v4());
    let grandchild = GridEntry::Category(Uuid::new_v4());
    let direct = GridEntry::Asset {
        id: Uuid::new_v4(),
        category: Some(parent),
    };
    let nested = GridEntry::Asset {
        id: Uuid::new_v4(),
        category: None,
    };
    let grid = AssetGrid {
        entries: vec![direct, nested],
        groups: vec![
            TileGroup::new(child, 1, 0, "Child"),
            TileGroup::new(grandchild, 1, 1, "Grandchild").depth(1),
        ],
        ..Default::default()
    };
    let positions = HashMap::new();
    let organization = Organization::default();
    let list = LibraryList::new(&grid, &[], &positions, &[], &organization);
    assert_eq!(list.entries, [child, direct]);
    assert_eq!(grid.direct_entries(), [direct]);
}

#[derive(Default)]
struct AssetGrid {
    entries: Vec<GridEntry>,
    positions: HashMap<GridEntry, usize>,
    groups: Vec<TileGroup<GridEntry>>,
    visible_assets: Vec<Uuid>,
    visible_positions: HashMap<Uuid, usize>,
}

impl AssetGrid {
    fn direct_entries(&self) -> &[GridEntry] {
        let end = self
            .groups
            .first()
            .map_or(self.entries.len(), |group| group.start);
        &self.entries[..end]
    }

    fn prepare(
        rows: &[Row],
        browse: &Browse,
        categories: &[Category],
        organization: &Organization,
        collapsed: &HashSet<Uuid>,
    ) -> Self {
        let parent = browse.category();
        let sections = parent
            .filter(|_| !browse.hide_subcategories)
            .map_or_else(Vec::new, |parent| {
                category_sections(categories, parent, collapsed)
            });
        let (entries, groups) = if sections.is_empty() {
            let entries = rows
                .iter()
                .map(|row| GridEntry::Asset {
                    id: row.asset.id,
                    category: parent,
                })
                .collect::<Vec<_>>();
            (entries, Vec::new())
        } else {
            let indices: HashMap<_, _> = sections
                .iter()
                .enumerate()
                .filter(|(_, (category, _))| !collapsed.contains(&category.id))
                .map(|(at, (category, _))| (category.id, at + 1))
                .chain(parent.map(|id| (id, 0)))
                .collect();
            let mut entries = vec![Vec::new(); sections.len() + 1];
            for row in rows {
                let id = row.asset.id;
                if let Some(details) = organization.assets.get(&id) {
                    for category in &details.categories {
                        if let Some(&at) = indices.get(category) {
                            entries[at].push(GridEntry::Asset {
                                id,
                                category: Some(*category),
                            });
                        }
                    }
                } else {
                    entries[0].push(GridEntry::Asset {
                        id,
                        category: parent,
                    });
                }
            }
            let mut groups = Vec::with_capacity(sections.len());
            let mut start = entries[0].len();
            for ((category, depth), members) in sections.into_iter().zip(&entries[1..]) {
                groups.push(
                    TileGroup::new(
                        GridEntry::Category(category.id),
                        start,
                        members.len(),
                        &category.name,
                    )
                    .open(!collapsed.contains(&category.id))
                    .depth(depth)
                    .icon(IconId::from(Cow::Owned(category.appearance.icon.clone()))),
                );
                start += members.len();
            }
            (entries.into_iter().flatten().collect(), groups)
        };
        let positions = entries
            .iter()
            .enumerate()
            .map(|(at, key)| (*key, at))
            .collect();
        let visible_assets = unique_assets(&entries);
        let visible_positions = visible_assets
            .iter()
            .copied()
            .enumerate()
            .map(|(at, id)| (id, at))
            .collect();
        Self {
            entries,
            positions,
            groups,
            visible_assets,
            visible_positions,
        }
    }

    fn retain_selection(&self, selection: &mut Selection<GridEntry>) {
        if selection.items.is_empty() && selection.lead.is_none() && selection.anchor.is_none() {
            return;
        }
        let mut first_placements = HashMap::new();
        let mut restore = |key: GridEntry| {
            if self.positions.contains_key(&key) || self.groups.iter().any(|group| group.key == key)
            {
                return Some(key);
            }
            let id = key.asset()?;
            if first_placements.is_empty() {
                for &entry in &self.entries {
                    if let Some(id) = entry.asset() {
                        first_placements.entry(id).or_insert(entry);
                    }
                }
            }
            first_placements.get(&id).copied()
        };
        let mut seen = HashSet::new();
        selection.items = selection
            .items
            .iter()
            .copied()
            .filter_map(&mut restore)
            .filter(|key| seen.insert(*key))
            .collect();
        selection.lead = selection.lead.and_then(&mut restore);
        selection.anchor = selection.anchor.and_then(restore);
    }
}

fn category_sections<'a>(
    categories: &'a [Category],
    parent: Uuid,
    collapsed: &HashSet<Uuid>,
) -> Vec<(&'a Category, usize)> {
    let mut children: HashMap<Uuid, Vec<&Category>> = HashMap::new();
    for category in categories {
        if let Some(above) = category.parent {
            children.entry(above).or_default().push(category);
        }
    }
    let mut pending: Vec<_> = children
        .remove(&parent)
        .into_iter()
        .flatten()
        .rev()
        .map(|category| (category, 0))
        .collect();
    let mut sections = Vec::new();
    while let Some((category, depth)) = pending.pop() {
        if !collapsed.contains(&category.id)
            && let Some(branch) = children.remove(&category.id)
        {
            pending.extend(branch.into_iter().rev().map(|child| (child, depth + 1)));
        }
        sections.push((category, depth));
    }
    sections
}

const MIN_JUSTIFIED_ASPECT: f32 = 0.45;
const MAX_JUSTIFIED_ASPECT: f32 = 3.0;

pub(crate) fn justified_max_aspect(content_width: f32, row_height: f32, around_width: f32) -> f32 {
    if !content_width.is_finite() || !row_height.is_finite() || !around_width.is_finite() {
        return MAX_JUSTIFIED_ASPECT;
    }
    ((content_width - around_width).max(1.0) / row_height.max(1.0))
        .clamp(MIN_JUSTIFIED_ASPECT, MAX_JUSTIFIED_ASPECT)
}

pub(crate) fn clamped_justified_aspect(width: u32, height: u32, max_aspect: f32) -> f32 {
    if width == 0 || height == 0 {
        return 1.0;
    }
    let ratio = width as f32 / height as f32;
    if !ratio.is_finite() || ratio <= 0.0 {
        return 1.0;
    }
    let upper = if max_aspect.is_finite() {
        max_aspect.max(MIN_JUSTIFIED_ASPECT)
    } else {
        MAX_JUSTIFIED_ASPECT
    };
    ratio.clamp(MIN_JUSTIFIED_ASPECT, upper)
}

pub(crate) fn thumb_aspect_from_size(width: u32, height: u32) -> ThumbAspect {
    if width == 0 || height == 0 {
        return ThumbAspect::SQUARE;
    }
    let max_dim = width.max(height);
    let (w, h) = if max_dim <= 4096 {
        (width as u16, height as u16)
    } else {
        let scale = 4096.0 / max_dim as f64;
        (
            ((width as f64 * scale).round() as u32).clamp(1, 4096) as u16,
            ((height as f64 * scale).round() as u32).clamp(1, 4096) as u16,
        )
    };
    ThumbAspect::new(w.max(1), h.max(1))
}

fn asset_dimensions(
    previews: &Previews,
    organization: &Organization,
    row: &Row,
) -> Option<(u32, u32)> {
    if let Some(size) = previews.dimensions(&row.preview_path)
        && size.width > 0
        && size.height > 0
    {
        return Some((size.width, size.height));
    }
    organization
        .assets
        .get(&row.asset.id)
        .and_then(|details| details.meta.as_ref())
        .and_then(|meta| Some((meta.width?, meta.height?)))
        .filter(|&(w, h)| w > 0 && h > 0)
}

struct Assets<'a> {
    rows: &'a [Row],
    positions: &'a HashMap<Uuid, usize>,
    grid: &'a AssetGrid,
    previews: &'a Previews,
    organization: &'a Organization,
    max_justified_aspect: f32,
}

impl Assets<'_> {
    fn row(&self, key: &GridEntry) -> Option<&Row> {
        let at = self.positions.get(&key.asset()?)?;
        self.rows.get(*at)
    }
}

impl DisplayOrder<GridEntry> for Assets<'_> {
    fn len(&self) -> usize {
        self.grid.entries.len()
    }

    fn key(&self, at: usize) -> GridEntry {
        self.grid.entries[at]
    }

    fn index_of(&self, key: &GridEntry) -> Option<usize> {
        self.grid.positions.get(key).copied()
    }

    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        self.row(&self.key(at))
            .map(|row| Cow::Borrowed(row.asset.display_name.as_str()))
    }
}

impl ItemSource<GridEntry> for Assets<'_> {
    fn size_hint(&self, at: usize) -> SizeHint {
        self.row(&self.key(at))
            .and_then(|row| asset_dimensions(self.previews, self.organization, row))
            .map_or(SizeHint::Auto, |(w, h)| {
                SizeHint::Aspect(clamped_justified_aspect(w, h, self.max_justified_aspect))
            })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DisplayMode {
    #[default]
    Grid,
    Justified,
    List,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sidebar {
    Navigation,
    Inspector,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum SidebarSelection {
    #[default]
    None,
    Location(PathBuf),
    Trash,
    View(AssetView),
    Tags,
    Library(PathBuf),
}

enum LibraryMenuAction {
    Create,
    Open,
    OpenFolder,
    Reveal(PathBuf),
    RevealDefault(PathBuf),
    SetAppearance(Appearance),
    ImportEagleLibrary,
    ImportEaglePack,
    Reindex,
    RunOcr,
    ToggleAutoOcr,
    ToggleHoverPreview,
    RunSemantic,
    ReindexSemantic,
    ManageSemanticModels,
    SetSemanticPerf(SemanticPerfProfile),
    UnloadSemanticModels,
    FindDuplicates,
    WatchFolders,
    ManageExtensions,
    BrowseExtensionSources,
}

struct OpenLibrary {
    path: PathBuf,
    library: Library,
    watch_folders: Vec<WatchFolder>,
}

struct RelinkReview {
    catalog: PathBuf,
    source: PathBuf,
    plan: RelinkPlan,
}

enum Update {
    UpgradeRequired(PathBuf),
    DirectoryRead(Directory, Option<usize>, Option<std::ffi::OsString>),
    DirectoryRefreshed(std::io::Result<Directory>),
    TrashRead(std::io::Result<desktop_trash::TrashListing>),
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    SystemTrashEmptied(
        std::io::Result<()>,
        std::io::Result<desktop_trash::TrashListing>,
    ),
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    TrashRestored(
        std::io::Result<Option<std::io::Error>>,
        std::io::Result<desktop_trash::TrashListing>,
    ),
    FileOpened,
    ManagedAssetOpened(tempfile::TempDir),
    ManagedResourcesRead(ManagedResources),
    FileInspected(PathBuf, usize, Option<Format>),
    ManagedPreviewReady(Uuid, tempfile::TempDir, PathBuf, bool),
    DiskEdited(
        bool,
        std::io::Result<Directory>,
        Option<String>,
        Option<desktop_undo::FileUndoEntry>,
    ),
    DiskBatchEdited {
        summary: &'static str,
        succeeded: u64,
        moved: bool,
        directory: std::io::Result<Directory>,
        failures: Vec<String>,
        undo_entry: Option<desktop_undo::FileUndoEntry>,
    },
    FilesMoved(
        u64,
        std::io::Result<Directory>,
        Vec<String>,
        Option<desktop_undo::FileUndoEntry>,
    ),
    LibraryAssetsCopiedToClipboard {
        catalog: PathBuf,
        library_kind: LibraryKind,
        assets: Vec<desktop_clipboard::CopiedLibraryAsset>,
        cut_from_category: Option<Uuid>,
        os_paths: Vec<PathBuf>,
        staged_managed: Option<tempfile::TempDir>,
    },
    LibraryAssetsExportedToFolder {
        copied: u64,
        directory: std::io::Result<Directory>,
        failures: Vec<String>,
    },
    ClipboardImageSavedToFolder {
        path: PathBuf,
        directory: std::io::Result<Directory>,
    },
    ExtensionActionFinished {
        catalog: PathBuf,
        report: assetcraft::ActionExecutionReport,
        rows: Vec<Row>,
        categories: Vec<Category>,
        organization: Organization,
        search_mode: assetcraft::SearchMode,
    },
    ExtensionSourceSearched {
        extension_id: String,
        source_id: String,
        generation: u64,
        result: assetcraft::SourceSearchResult,
    },
    ExtensionSourceImported {
        catalog: PathBuf,
        report: assetcraft::SourceImportReport,
        rows: Vec<Row>,
        categories: Vec<Category>,
        organization: Organization,
        search_mode: assetcraft::SearchMode,
    },
    ExtensionSourceAuthStarted {
        extension_id: String,
        source_id: String,
        generation: u64,
        start: assetcraft::SourceAuthStart,
    },
    ExtensionSourceAuthCompleted {
        extension_id: String,
        source_id: String,
        generation: u64,
        status: assetcraft::SourceAuthStatus,
    },
    LibraryStepsApplied {
        label: String,
        history_entry: Option<desktop_undo::LibraryUndoEntry>,
        is_undo: Option<bool>,
        categories: Option<Vec<Category>>,
        result: Result<(Vec<Row>, Organization, assetcraft::SearchMode), Error>,
    },
    FileHistoryApplied {
        entry: desktop_undo::FileUndoEntry,
        is_undo: bool,
        result: std::io::Result<()>,
        directory: std::io::Result<Directory>,
    },
    Opened(
        OpenLibrary,
        Vec<Row>,
        Vec<Category>,
        Organization,
        Vec<String>,
        bool,
        Result<Vec<RecentLibrary>, craft::settings::SettingsError>,
    ),
    Found {
        browse: Browse,
        rows: Vec<Row>,
        categories: Vec<Category>,
        organization: Organization,
        search_mode: assetcraft::SearchMode,
        preserve_workspace: bool,
    },
    SimilarFound {
        label: String,
        thumb: Option<(Vec<u8>, u32, u32)>,
        scores: HashMap<Uuid, f32>,
        rows: Vec<Row>,
        categories: Vec<Category>,
        organization: Organization,
    },
    CategoryCreated(Uuid, Option<Uuid>, Vec<Category>),
    CategoryMoved(
        Vec<Category>,
        Result<(Vec<Row>, Organization, assetcraft::SearchMode), Error>,
    ),
    CategoryAppearanceChanged(Uuid, Appearance),
    LibraryAppearanceChanged(
        PathBuf,
        Library,
        Result<Vec<RecentLibrary>, craft::settings::SettingsError>,
    ),
    LibraryForgotten(
        PathBuf,
        bool,
        Result<Vec<RecentLibrary>, craft::settings::SettingsError>,
    ),
    MissingLibrariesForgotten(Result<Vec<RecentLibrary>, craft::settings::SettingsError>),
    Edited(
        &'static str,
        Result<(Vec<Row>, Organization, assetcraft::SearchMode), Error>,
    ),
    Added(
        Vec<Added>,
        Result<(Vec<Row>, Organization), Error>,
        Vec<String>,
    ),
    EagleImported(
        assetcraft::EagleImportReport,
        Result<Vec<Category>, Error>,
        Result<(Vec<Row>, Organization), Error>,
    ),
    TrashEmptied(EmptyTrash, Result<(Vec<Row>, Organization), Error>),
    RelinkReview(RelinkReview),
    Relinked(usize, Result<(Vec<Row>, Organization), Error>),
    CategoryDeleted(Vec<Category>, Browse, Vec<Row>, Organization),
    SmartFolderSaved(
        Box<assetcraft::SmartFolder>,
        Organization,
        Option<(Browse, Vec<Row>)>,
    ),
    SmartFolderDeleted(Browse, Vec<Row>, Organization),
    DuplicatesFound(
        PathBuf,
        assetcraft::DuplicateKind,
        Vec<assetcraft::DuplicateGroup>,
    ),
    DuplicatesMerged(
        PathBuf,
        usize,
        bool,
        Result<(Vec<Row>, Organization), Error>,
    ),
    TagCreated(String, Organization),
    TagsUpdated(Organization, &'static str),
    NoteSaved(PathBuf, Uuid, String, Result<(), Error>),
    CommentChanged(Uuid, Option<i64>, Result<CommentChange, Error>),
    WatchFolders(PathBuf, Vec<WatchFolder>, Option<String>),
    WatchScanned(PathBuf, Vec<WatchFolder>, usize, usize, Vec<String>),
    ExportedAssets(usize, PathBuf),
}

#[derive(Default)]
struct FileTransfer {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    recovery: std::sync::Mutex<Vec<desktop_move_recovery::MoveRecord>>,
    cancel: craft::host::queue::Cancel,
    bytes: AtomicU64,
    preview: Vec<(PathBuf, bool)>,
    count: usize,
}

impl FileTransfer {
    fn advance(&self, bytes: u64) -> std::io::Result<()> {
        if self.cancel.is_cancelled() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "Transfer cancelled",
            ));
        }
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        Ok(())
    }
}

struct CatalogJob {
    title: Word,
    catalog: PathBuf,
    library_name: String,
    protected_paths: Vec<PathBuf>,
}

fn catalog_protected_root(catalog: &std::path::Path) -> PathBuf {
    if let Some(parent) = catalog.parent()
        && parent
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("assetcraft"))
    {
        return parent.to_path_buf();
    }
    catalog.to_path_buf()
}

fn normalize_guard_path(path: &std::path::Path) -> PathBuf {
    path.canonicalize()
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

fn paths_overlap(left: &std::path::Path, right: &std::path::Path) -> bool {
    let left = normalize_guard_path(left);
    let right = normalize_guard_path(right);
    left.starts_with(&right) || right.starts_with(&left)
}

impl CatalogJob {
    fn label(&self) -> String {
        format!(
            "{} · {}",
            self.title.english.trim_end_matches('…'),
            self.library_name
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn filter_menu(
    ui: &mut Ui,
    filters: &mut Filters,
    tags: &BTreeMap<String, u64>,
    licenses: &BTreeMap<String, u64>,
    open_custom_color: &mut bool,
    can_save_smart_folder: bool,
    save_smart_folder: &mut bool,
    ai_enabled: bool,
    search_mode: &mut assetcraft::SearchMode,
    search_by_image: &mut bool,
) {
    Menu::submenu_row(ui, Word::plain("File type"), |ui, _| {
        let groups = [
            (None, "All formats"),
            (Some(FileFilter::Video), "Video"),
            (Some(FileFilter::Audio), "Audio"),
            (Some(FileFilter::Model), "3D"),
            (Some(FileFilter::Cad), "CAD"),
        ];
        let formats = Format::ALL
            .iter()
            .copied()
            .map(|format| (Some(FileFilter::Exact(format)), format.name()));
        for (filter, label) in groups.into_iter().chain(formats) {
            if MenuItem::new(Word::plain(label))
                .check(filters.format == filter)
                .show(ui)
                .ran
            {
                filters.format = filter;
            }
        }
    });
    Divider::horizontal().show(ui);
    MenuItem::heading(Word::plain("Original file")).show(ui);
    for (available, text) in [
        (None, "Any availability"),
        (Some(true), "Available"),
        (Some(false), "Missing"),
    ] {
        if MenuItem::new(Word::plain(text))
            .check(filters.available == available)
            .show(ui)
            .ran
        {
            filters.available = available;
        }
    }
    if !tags.is_empty() {
        Divider::horizontal().show(ui);
        Menu::submenu_row(ui, Word::plain("Tags"), |ui, _| {
            if MenuItem::new(Word::plain("Any tag"))
                .check(filters.tag.is_none())
                .show(ui)
                .ran
            {
                filters.tag = None;
            }
            for tag in tags.keys() {
                if MenuItem::new(tag.clone())
                    .check(filters.tag.as_ref() == Some(tag))
                    .show(ui)
                    .ran
                {
                    filters.tag = Some(tag.clone());
                }
            }
        });
    }
    Divider::horizontal().show(ui);
    Menu::submenu_row(ui, Word::plain("Color"), |ui, _| {
        if MenuItem::new(Word::plain("Any color"))
            .check(filters.color.is_none())
            .show(ui)
            .ran
        {
            filters.color = None;
        }
        for &(label, rgb) in &STANDARD_FILTER_COLORS {
            let swatch = IconSpec::swatch(craft::theme::Srgba::rgb(
                f32::from(rgb[0]) / 255.0,
                f32::from(rgb[1]) / 255.0,
                f32::from(rgb[2]) / 255.0,
            ));
            if MenuItem::new(Word::plain(label))
                .icon(swatch)
                .check(filters.color == Some(rgb))
                .show(ui)
                .ran
            {
                filters.color = Some(rgb);
            }
        }
        Divider::horizontal().show(ui);
        let custom_selected = filters.color.is_some_and(|rgb| {
            !STANDARD_FILTER_COLORS
                .iter()
                .any(|&(_, preset)| preset == rgb)
        });
        let mut custom_item = MenuItem::new(Word::plain("Custom color…")).check(custom_selected);
        if let Some([r, g, b]) = filters.color.filter(|_| custom_selected) {
            custom_item = custom_item.icon(IconSpec::swatch(craft::theme::Srgba::rgb(
                f32::from(r) / 255.0,
                f32::from(g) / 255.0,
                f32::from(b) / 255.0,
            )));
        }
        if custom_item.show(ui).ran {
            *open_custom_color = true;
        }
    });
    Menu::submenu_row(ui, Word::plain("Orientation"), |ui, _| {
        for (orient, label) in [
            (None, "Any orientation"),
            (Some(assetcraft::OrientationFilter::Landscape), "Landscape"),
            (Some(assetcraft::OrientationFilter::Portrait), "Portrait"),
            (Some(assetcraft::OrientationFilter::Square), "Square"),
        ] {
            if MenuItem::new(Word::plain(label))
                .check(filters.orientation == orient)
                .show(ui)
                .ran
            {
                filters.orientation = orient;
            }
        }
    });
    Menu::submenu_row(ui, Word::plain("Rating"), |ui, _| {
        for (rating, label) in [
            (None, "Any rating"),
            (Some(1), "1+ stars"),
            (Some(2), "2+ stars"),
            (Some(3), "3+ stars"),
            (Some(4), "4+ stars"),
            (Some(5), "5 stars"),
        ] {
            if MenuItem::new(Word::plain(label))
                .check(filters.min_rating == rating)
                .show(ui)
                .ran
            {
                filters.min_rating = rating;
            }
        }
    });
    Menu::submenu_row(ui, Word::plain("Properties"), |ui, _| {
        if MenuItem::new(Word::plain("Transparent (alpha)"))
            .check(filters.has_alpha)
            .show(ui)
            .ran
        {
            filters.has_alpha = !filters.has_alpha;
        }
        if MenuItem::new(Word::plain("Animated"))
            .check(filters.is_animated)
            .show(ui)
            .ran
        {
            filters.is_animated = !filters.is_animated;
        }
        if MenuItem::new(Word::plain("HDR"))
            .check(filters.is_hdr)
            .show(ui)
            .ran
        {
            filters.is_hdr = !filters.is_hdr;
        }
        if MenuItem::new(Word::plain("Has text"))
            .check(filters.has_text)
            .show(ui)
            .ran
        {
            filters.has_text = !filters.has_text;
        }
    });
    Menu::submenu_row(ui, Word::plain("Provenance"), |ui, _| {
        if MenuItem::new(Word::plain("Has C2PA"))
            .check(filters.has_c2pa)
            .show(ui)
            .ran
        {
            filters.has_c2pa = !filters.has_c2pa;
        }
        if MenuItem::new(Word::plain("AI-generated"))
            .check(filters.is_ai_generated)
            .show(ui)
            .ran
        {
            filters.is_ai_generated = !filters.is_ai_generated;
        }
    });
    Menu::submenu_row(ui, Word::plain("License"), |ui, _| {
        if MenuItem::new(Word::plain("Any license"))
            .check(filters.license.is_none())
            .show(ui)
            .ran
        {
            filters.license = None;
        }
        if MenuItem::new(Word::plain("With license"))
            .check(filters.license.as_deref() == Some("any"))
            .show(ui)
            .ran
        {
            filters.license = Some("any".to_owned());
        }
        if MenuItem::new(Word::plain("Unspecified"))
            .check(filters.license.as_deref() == Some("none"))
            .show(ui)
            .ran
        {
            filters.license = Some("none".to_owned());
        }
        Divider::horizontal().show(ui);
        let mut options: BTreeSet<String> = assetcraft::LICENSE_PRESETS
            .iter()
            .copied()
            .filter(|&p| p != "Unspecified" && p != "Custom")
            .map(str::to_owned)
            .collect();
        options.extend(licenses.keys().cloned());
        for lic in options {
            let label = match licenses.get(&lic) {
                Some(&count) if count > 0 => format!("{lic} ({count})"),
                _ => lic.clone(),
            };
            if MenuItem::new(label)
                .check(filters.license.as_deref() == Some(lic.as_str()))
                .show(ui)
                .ran
            {
                filters.license = Some(lic);
            }
        }
    });
    if ai_enabled {
        Divider::horizontal().show(ui);
        Menu::submenu_row(ui, Word::plain("Search mode"), |ui, _| {
            for (mode, label) in [
                (assetcraft::SearchMode::Hybrid, "Hybrid (Keyword + AI)"),
                (assetcraft::SearchMode::Keyword, "Keyword only"),
                (assetcraft::SearchMode::Semantic, "Semantic AI only"),
            ] {
                if MenuItem::new(Word::plain(label))
                    .check(*search_mode == mode)
                    .show(ui)
                    .ran
                {
                    *search_mode = mode;
                }
            }
        });
        if MenuItem::new(Word::plain("Search by image…"))
            .icon(IconSpec::svg(IconId::new("search")))
            .show(ui)
            .ran
        {
            *search_by_image = true;
        }
    }
    if *filters != Filters::default() || can_save_smart_folder {
        Divider::horizontal().show(ui);
        if can_save_smart_folder
            && MenuItem::new(Word::plain("Save as Smart Folder…"))
                .icon(IconSpec::svg(IconId::new("search")))
                .show(ui)
                .ran
        {
            *save_smart_folder = true;
        }
        if *filters != Filters::default()
            && MenuItem::new(Word::plain("Clear filters")).show(ui).ran
        {
            *filters = Filters::default();
        }
    }
}

fn order_menu(ui: &mut Ui, order: &mut AssetOrder, reshuffle: &mut bool) {
    for (value, name) in [
        (AssetOrder::ViewDefault, "Default order"),
        (AssetOrder::Name, "Name A–Z"),
        (AssetOrder::NameDescending, "Name Z–A"),
        (AssetOrder::Newest, "Newest added"),
        (AssetOrder::Oldest, "Oldest added"),
        (AssetOrder::Random, "Random / Shuffle"),
    ] {
        if MenuItem::new(Word::plain(name))
            .check(*order == value)
            .show(ui)
            .ran
        {
            if value == AssetOrder::Random {
                *reshuffle = true;
            }
            *order = value;
        }
    }
    if *order == AssetOrder::Random {
        Divider::horizontal().show(ui);
        if MenuItem::new(Word::plain("Reshuffle"))
            .icon(IconSpec::svg(IconId::new("refresh")))
            .show(ui)
            .ran
        {
            *reshuffle = true;
        }
    }
}

#[derive(Clone)]
struct Status {
    tone: Tone,
    summary: String,
    details: Vec<String>,
}

struct Alert {
    title: &'static str,
    message: String,
}

struct PendingNote {
    text: String,
    due: Instant,
    retries: u8,
}

const MAX_NOTE_RETRIES: u8 = 3;

struct AddTagsDraft {
    assets: Vec<Uuid>,
    available: Vec<String>,
    selected: BTreeSet<String>,
    input: String,
    focus_input: bool,
}

#[derive(Default)]
struct TagDraft {
    editing: Option<String>,
    name: String,
    color: Option<String>,
    parent: Option<String>,
    aliases: Vec<String>,
    alias_input: String,
}

impl TagDraft {
    fn from_tag(tag: &str, tag_infos: &BTreeMap<String, assetcraft::TagInfo>) -> Self {
        let info = tag_infos.get(tag);
        Self {
            editing: Some(tag.to_owned()),
            name: tag.to_owned(),
            color: info.and_then(|i| i.color.clone()),
            parent: info.and_then(|i| i.parent.clone()),
            aliases: info.map(|i| i.aliases.clone()).unwrap_or_default(),
            alias_input: String::new(),
        }
    }
}

struct DuplicatesState {
    catalog: PathBuf,
    library_name: String,
    kind: assetcraft::DuplicateKind,
    groups: Vec<assetcraft::DuplicateGroup>,
    kept: HashMap<usize, Uuid>,
    loading: bool,
}

impl DuplicatesState {
    fn new(catalog: PathBuf, library_name: String, kind: assetcraft::DuplicateKind) -> Self {
        Self {
            catalog,
            library_name,
            kind,
            groups: Vec::new(),
            kept: HashMap::new(),
            loading: true,
        }
    }
}

struct SmartFolderDraft {
    editing: Option<Uuid>,
    base_rules: Option<assetcraft::SmartFolderRules>,
    initial_color: Option<[u8; 3]>,
    initial_has_alpha: bool,
    initial_is_animated: bool,
    initial_is_hdr: bool,
    initial_has_text: bool,
    initial_has_c2pa: bool,
    initial_is_ai_generated: bool,
    availability_note: Option<String>,
    name: String,
    appearance: Appearance,
    query: String,
    include_tags: BTreeSet<String>,
    exclude_tags: BTreeSet<String>,
    formats: BTreeSet<String>,
    color: Option<[u8; 3]>,
    color_picker_open: bool,
    color_picked: PickedColor,
    min_rating: Option<u8>,
    orientation: Option<assetcraft::OrientationFilter>,
    favorite_only: bool,
    untagged_only: bool,
    has_alpha: bool,
    is_animated: bool,
    is_hdr: bool,
    has_text: bool,
    has_c2pa: bool,
    is_ai_generated: bool,
    license: String,
    source_url_contains: String,
}

impl SmartFolderDraft {
    fn new_blank() -> Self {
        Self {
            editing: None,
            base_rules: None,
            initial_color: None,
            initial_has_alpha: false,
            initial_is_animated: false,
            initial_is_hdr: false,
            initial_has_text: false,
            initial_has_c2pa: false,
            initial_is_ai_generated: false,
            availability_note: None,
            name: String::new(),
            appearance: Appearance {
                icon: "search".to_owned(),
                color: None,
            },
            query: String::new(),
            include_tags: BTreeSet::new(),
            exclude_tags: BTreeSet::new(),
            formats: BTreeSet::new(),
            color: None,
            color_picker_open: false,
            color_picked: PickedColor::rgb(craft::theme::Srgba::rgb(0.2, 0.5, 0.9)),
            min_rating: None,
            orientation: None,
            favorite_only: false,
            untagged_only: false,
            has_alpha: false,
            is_animated: false,
            is_hdr: false,
            has_text: false,
            has_c2pa: false,
            is_ai_generated: false,
            license: String::new(),
            source_url_contains: String::new(),
        }
    }

    fn from_folder(folder: &assetcraft::SmartFolder) -> Self {
        let color = folder
            .rules
            .colors
            .first()
            .and_then(|c| assetcraft::palette::parse_hex_color(&c.hex));
        let color_picked = color.map_or_else(
            || PickedColor::rgb(craft::theme::Srgba::rgb(0.2, 0.5, 0.9)),
            |[r, g, b]| {
                PickedColor::rgb(craft::theme::Srgba::rgb(
                    f32::from(r) / 255.0,
                    f32::from(g) / 255.0,
                    f32::from(b) / 255.0,
                ))
            },
        );
        let has_alpha = folder.rules.has_alpha == Some(true);
        let is_animated = folder.rules.is_animated == Some(true);
        let is_hdr = folder.rules.is_hdr == Some(true);
        let has_text = folder.rules.has_text == Some(true);
        let has_c2pa = folder.rules.has_c2pa == Some(true);
        let is_ai_generated = folder.rules.is_ai_generated == Some(true);
        Self {
            editing: Some(folder.id),
            base_rules: Some(folder.rules.clone()),
            initial_color: color,
            initial_has_alpha: has_alpha,
            initial_is_animated: is_animated,
            initial_is_hdr: is_hdr,
            initial_has_text: has_text,
            initial_has_c2pa: has_c2pa,
            initial_is_ai_generated: is_ai_generated,
            availability_note: None,
            name: folder.name.clone(),
            appearance: folder.appearance.clone(),
            query: folder.rules.query.clone(),
            include_tags: folder.rules.include_tags.iter().cloned().collect(),
            exclude_tags: folder.rules.exclude_tags.iter().cloned().collect(),
            formats: folder.rules.formats.iter().cloned().collect(),
            color,
            color_picker_open: false,
            color_picked,
            min_rating: folder.rules.min_rating,
            orientation: folder.rules.orientation,
            favorite_only: folder.rules.favorite_only,
            untagged_only: folder.rules.untagged_only,
            has_alpha,
            is_animated,
            is_hdr,
            has_text,
            has_c2pa,
            is_ai_generated,
            license: folder.rules.license.clone(),
            source_url_contains: folder.rules.source_url_contains.clone(),
        }
    }

    fn from_browse(browse: &Browse) -> Self {
        let mut draft = Self::new_blank();
        draft.query = browse.query.clone();
        if let Some(tag) = &browse.filters.tag {
            draft.include_tags.insert(tag.clone());
        }
        if let Some(filter) = browse.filters.format {
            draft.formats.extend(filter.expand_formats());
        }
        if let Some(avail) = browse.filters.available {
            draft.availability_note = Some(if avail {
                "Note: the live \"Available only\" filter is not stored in Smart Folder rules."
                    .to_owned()
            } else {
                "Note: the live \"Missing only\" filter is not stored in Smart Folder rules."
                    .to_owned()
            });
        }
        draft.color = browse.filters.color;
        if let Some([r, g, b]) = draft.color {
            draft.color_picked = PickedColor::rgb(craft::theme::Srgba::rgb(
                f32::from(r) / 255.0,
                f32::from(g) / 255.0,
                f32::from(b) / 255.0,
            ));
        }
        draft.min_rating = browse.filters.min_rating;
        draft.orientation = browse.filters.orientation;
        draft.favorite_only = browse.view == AssetView::Favorites;
        draft.untagged_only = browse.view == AssetView::Untagged;
        draft.has_alpha = browse.filters.has_alpha;
        draft.is_animated = browse.filters.is_animated;
        draft.is_hdr = browse.filters.is_hdr;
        draft.has_text = browse.filters.has_text;
        draft.has_c2pa = browse.filters.has_c2pa;
        draft.is_ai_generated = browse.filters.is_ai_generated;
        draft.license = browse.filters.license.clone().unwrap_or_default();
        draft
    }

    fn to_rules(&self) -> assetcraft::SmartFolderRules {
        let mut rules = self.base_rules.clone().unwrap_or_default();
        rules.query = self.query.trim().to_owned();
        rules.include_tags = self.include_tags.iter().cloned().collect();
        rules.exclude_tags = self.exclude_tags.iter().cloned().collect();
        rules.formats = self.formats.iter().cloned().collect();
        if self.base_rules.is_none() || self.color != self.initial_color {
            match self.color {
                Some([r, g, b]) => {
                    if let Some(cf) = assetcraft::ColorFilter::from_hex(
                        &format!("#{r:02x}{g:02x}{b:02x}"),
                        assetcraft::search::DEFAULT_COLOR_TOLERANCE,
                    ) {
                        if rules.colors.is_empty() {
                            rules.colors.push(cf);
                        } else {
                            rules.colors[0] = cf;
                        }
                    }
                }
                None => {
                    rules.colors.clear();
                }
            }
        }
        rules.min_rating = self.min_rating;
        rules.favorite_only = self.favorite_only;
        rules.untagged_only = self.untagged_only;
        if self.base_rules.is_none() || self.has_alpha != self.initial_has_alpha {
            rules.has_alpha = self.has_alpha.then_some(true);
        }
        if self.base_rules.is_none() || self.is_animated != self.initial_is_animated {
            rules.is_animated = self.is_animated.then_some(true);
        }
        if self.base_rules.is_none() || self.is_hdr != self.initial_is_hdr {
            rules.is_hdr = self.is_hdr.then_some(true);
        }
        if self.base_rules.is_none() || self.has_text != self.initial_has_text {
            rules.has_text = self.has_text.then_some(true);
        }
        if self.base_rules.is_none() || self.has_c2pa != self.initial_has_c2pa {
            rules.has_c2pa = self.has_c2pa.then_some(true);
        }
        if self.base_rules.is_none() || self.is_ai_generated != self.initial_is_ai_generated {
            rules.is_ai_generated = self.is_ai_generated.then_some(true);
        }
        rules.license = self.license.trim().to_owned();
        rules.orientation = self.orientation;
        rules.source_url_contains = self.source_url_contains.trim().to_owned();
        rules
    }
}

const NOTE_DELAY: Duration = Duration::from_millis(400);
const RECONCILE_INTERVAL: Duration = Duration::from_secs(300);

#[derive(Clone, Default, PartialEq, Eq)]
struct LicenseDraft {
    preset: String,
    custom_license: String,
    author_credit: String,
    license_url: String,
    commercial_use: Option<bool>,
    rights_notes: String,
}

impl LicenseDraft {
    fn from_license(lic: &assetcraft::AssetLicense) -> Self {
        let id = lic.license_id.trim();
        let (preset, custom_license) = if id.is_empty() {
            ("Unspecified".to_owned(), String::new())
        } else if assetcraft::LICENSE_PRESETS
            .iter()
            .any(|&p| p != "Unspecified" && p != "Custom" && p.eq_ignore_ascii_case(id))
        {
            let matched = assetcraft::LICENSE_PRESETS
                .iter()
                .find(|&&p| p.eq_ignore_ascii_case(id))
                .copied()
                .unwrap_or(id);
            (matched.to_owned(), String::new())
        } else {
            ("Custom".to_owned(), id.to_owned())
        };
        Self {
            preset,
            custom_license,
            author_credit: lic.author_credit.clone(),
            license_url: lic.license_url.clone(),
            commercial_use: lic.commercial_use,
            rights_notes: lic.rights_notes.clone(),
        }
    }

    fn effective_license_id(&self) -> String {
        if self.preset == "Unspecified" {
            String::new()
        } else if self.preset == "Custom" {
            self.custom_license.trim().to_owned()
        } else {
            self.preset.clone()
        }
    }

    fn is_dirty(&self, stored: &assetcraft::AssetLicense) -> bool {
        self.effective_license_id() != stored.license_id.trim()
            || self.author_credit.trim() != stored.author_credit.trim()
            || self.license_url.trim() != stored.license_url.trim()
            || self.commercial_use != stored.commercial_use
            || self.rights_notes.trim() != stored.rights_notes.trim()
    }
}

struct Desktop {
    app_icon: Option<craft::egui::TextureHandle>,
    host: Arc<Host>,
    suite_theme: SuiteThemeState,
    environment: RootEnv,
    startup_behavior: StartupBehavior,
    startup_auto_open_pending: Option<PathBuf>,
    preferences_dialog: Option<PreferencesDialog>,
    onboarding_dialog: Option<OnboardingDialog>,
    panels: FilePanels,
    dialogs: DialogHost,
    queue: JobQueue<Option<&'static str>, Result<Update, Error>>,
    catalog_queue: JobQueue<(), Result<Update, Error>>,
    startup_recents_check: JobQueue<(), Vec<PathBuf>>,
    missing_recent_catalogs: Vec<PathBuf>,
    catalog_job: Option<CatalogJob>,
    queued_catalog_jobs: VecDeque<(CatalogJob, Operation)>,
    background_jobs: BackgroundJobManager,
    ipc: Option<assetcraft::AssetCraftIpcServer>,
    auto_ocr: bool,
    hover_preview: bool,
    disable_all_ai: bool,
    subtitles: desktop_subtitles::SubtitlePreferences,
    ocr_download_dialog: Option<OcrModelDownloadDialog>,
    on_demand_ocr: Option<OnDemandOcrJob>,
    asset_text_cache: Option<(PathBuf, Uuid, assetcraft::AssetText)>,
    asset_text_job: Option<AssetTextLoadJob>,
    semantic_profile: assetcraft::SemanticModelProfile,
    semantic_perf: SemanticPerfProfile,
    semantic_compute: assetcraft::ComputeDevicePreference,
    semantic_search_mode: assetcraft::SearchMode,
    displayed_search_mode: assetcraft::SearchMode,
    shortcuts: ShortcutMap,
    quick_preview_mode: QuickPreviewMode,
    focus_library_search: bool,
    semantic_download_dialog: Option<SemanticModelDialog>,
    similar_label: Option<String>,
    similar_scores: HashMap<Uuid, f32>,
    similar_thumb_raw: Option<(Vec<u8>, u32, u32)>,
    similar_thumb: Option<craft::egui::TextureHandle>,
    tag_suggest_job: Option<OnDemandTagSuggestJob>,
    suggested_tags: Option<(Vec<Uuid>, Vec<assetcraft::TagSuggestion>)>,
    last_reconcile_at: Instant,
    pending_background_refresh: bool,
    job_reports: Vec<(String, Status)>,
    job_history_open: bool,
    managed_resources: Option<ManagedResources>,
    pending_pick: Option<(PickId, Pick)>,
    relink_original: Option<PathBuf>,
    relink_review: Option<RelinkReview>,
    work: Option<Word>,
    record_file_job: bool,
    file_transfer: Option<Arc<FileTransfer>>,
    directory_watch: desktop_directory_watch::DirectoryWatch,
    watch_runtime: desktop_watch_folders::LibraryWatchRuntime,
    watch_folders_dialog: Option<desktop_watch_folders::WatchFoldersDialogState>,
    extensions_registry: assetcraft::ExtensionRegistry,
    extensions_dialog: Option<desktop_extensions::ExtensionsManagerDialog>,
    extension_action_dialog: Option<desktop_extensions::ExtensionActionDialog>,
    extension_sources_dialog: Option<desktop_extensions::ExtensionSourcesDialog>,
    drag_out_staging: desktop_drag_out::OutboundDragStaging,
    outbound_drag_triggered: bool,
    pending_toasts: Vec<Status>,
    refreshing_directory: bool,
    library_lifecycle: Option<PathBuf>,
    library: Option<OpenLibrary>,
    library_needs_reload: bool,
    library_draft: Option<LibraryDraft>,
    import_draft: Option<ImportDraft>,
    trash_import_originals: bool,
    library_list_open: bool,
    recents: Vec<RecentLibrary>,
    browsing_files: bool,
    files: FileBrowser,
    query: String,
    browse: Browse,
    color_filter_open: bool,
    custom_color_draft: PickedColor,
    categories: Vec<Category>,
    organization: Organization,
    notes_draft: Option<(Uuid, String)>,
    source_url_draft: Option<(Uuid, String)>,
    license_draft: Option<(Uuid, LicenseDraft)>,
    pending_notes: HashMap<(PathBuf, Uuid), PendingNote>,
    closing: bool,
    close_note_dialog: bool,
    tag_editor_draft: Option<TagDraft>,
    add_tags_draft: Option<AddTagsDraft>,
    delete_category: Option<Uuid>,
    smart_folder_draft: Option<SmartFolderDraft>,
    smart_folder_menu_target: Option<Uuid>,
    delete_smart_folder: Option<Uuid>,
    duplicates: Option<DuplicatesState>,
    delete_library: Option<PathBuf>,
    convert_library: Option<PathBuf>,
    conversion_location: Option<PathBuf>,
    trash_conversion_originals: bool,
    empty_trash_open: bool,
    open_categories: OpenSet<Uuid>,
    collapsed_sections: HashSet<Uuid>,
    category_draft: Option<CategoryDraft>,
    rows: Vec<Row>,
    positions: HashMap<Uuid, usize>,
    asset_grid: AssetGrid,
    asset_menu_target: Option<Uuid>,
    library_menu_target: Option<PathBuf>,
    status: Option<Status>,
    alert: Option<Alert>,
    upgrade: Option<PathBuf>,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    recovery_notice: Option<desktop_move_recovery::RecoveryNotice>,
    announcement: Option<String>,
    previews: Previews,
    viewer: Viewer,
    revealed_bundle: Option<tempfile::TempDir>,
    opened_bundles: Vec<tempfile::TempDir>,
    restore_grid_focus: bool,
    pending_quick_preview_close: bool,
    quick_preview_hold_started: Option<std::time::Instant>,
    library_view_revision: u64,
    selection: Selection<GridEntry>,
    display: DisplayMode,
    zoom: f64,
    zoom_limit: f64,
    show_details: bool,
    navigation_hidden: bool,
    inspector_hidden: bool,
    sidebar_focus: Option<Sidebar>,
    sidebar_selection: SidebarSelection,
    clipboard: desktop_clipboard::DesktopClipboard,
    library_undo: desktop_undo::LibraryUndoStack,
    file_undo: desktop_undo::FileUndoStack,
}

impl Desktop {
    fn new(ctx: &Context) -> Self {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let (recovery_notice, startup_error) = {
            use desktop_move_recovery as recovery;
            match recovery::registry().and_then(|dir| recovery::read(&dir)) {
                Ok(notice) => (notice, None),
                Err(error) => (
                    None,
                    Some(Alert {
                        title: "Could not read move recovery records",
                        message: error.to_string(),
                    }),
                ),
            }
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        let startup_error = None;
        let app_icon = craft::image_codecs::decode(APP_ICON_PNG).ok().map(|image| {
            let (width, height) = image.dimensions();
            let rgba = image.to_rgba8();
            let texture = ctx.load_texture(
                "AssetCraft icon",
                craft::egui::ColorImage::from_rgba_unmultiplied(
                    [width as usize, height as usize],
                    &rgba,
                ),
                craft::egui::TextureOptions::LINEAR,
            );
            ctx.send_viewport_cmd(ViewportCommand::Icon(Some(Arc::new(
                craft::egui::IconData {
                    rgba,
                    width,
                    height,
                },
            ))));
            texture
        });
        let hover_preview = desktop_recents::hover_preview_enabled();
        let ctx_clone = ctx.clone();
        let wake = Wake::new(move || ctx_clone.request_repaint());
        let (files, panels) = FileService::new(wake.clone());
        let host = Arc::new(
            Host::builder(AppInfo {
                id: APP_ID,
                name: "AssetCraft",
                version: env!("CARGO_PKG_VERSION"),
            })
            .files(Arc::new(files))
            .build(),
        );
        let previews = Previews::new(ctx, &host, wake.clone(), hover_preview);
        let options = QueueOptions {
            lanes: 1,
            ..QueueOptions::default()
        };
        let queue = JobQueue::new(host.jobs_shared().clone(), wake.clone(), options.clone());
        let startup_recents_check =
            JobQueue::new(host.jobs_shared().clone(), wake.clone(), options.clone());
        let catalog_queue = JobQueue::new(host.jobs_shared().clone(), wake.clone(), options);
        let mut viewer = Viewer::new(&host, wake);
        let recents = desktop_recents::load();
        if !recents.is_empty() {
            let paths: Vec<_> = recents
                .iter()
                .map(|entry| entry.path().to_path_buf())
                .collect();
            startup_recents_check.submit((), Priority::VISIBLE, move |_| {
                desktop_recents::missing_catalogs(&paths)
            });
        }
        let semantic_profile = desktop_recents::semantic_profile();
        let semantic_perf = desktop_recents::semantic_perf();
        let semantic_compute = desktop_recents::semantic_compute();
        let semantic_search_mode = desktop_recents::semantic_search_mode();
        let auto_ocr = desktop_recents::auto_ocr_enabled();
        let disable_all_ai = desktop_recents::disable_all_ai();
        let subtitles = desktop_recents::subtitle_preferences();
        viewer.set_subtitle_preferences(subtitles);
        let startup_behavior = desktop_recents::startup_behavior();
        let startup_auto_open_pending = (startup_behavior == StartupBehavior::LastLibrary)
            .then(desktop_recents::last_opened_library)
            .flatten();
        let theme_wake = ctx.clone();
        let mut suite_theme = SuiteThemeState::new(move || theme_wake.request_repaint());
        let mut environment = RootEnv::default()
            .mode(ModeChoice::System)
            .theme(ThemeId::parse("craft.graphite").unwrap_or_else(|_| ThemeId::suite_default()));
        suite_theme.sync_into_env(ctx, &mut environment);
        let mut background_jobs = BackgroundJobManager::default();
        background_jobs.set_semantic_config(semantic_profile, semantic_perf, semantic_compute);
        background_jobs.set_ai_disabled(disable_all_ai);
        let onboarding_dialog = (!desktop_recents::onboarding_seen()).then(|| {
            OnboardingDialog::new(
                disable_all_ai,
                auto_ocr,
                semantic_profile,
                semantic_perf,
                semantic_compute,
            )
        });
        Self {
            app_icon,
            host,
            suite_theme,
            environment,
            startup_behavior,
            startup_auto_open_pending,
            preferences_dialog: None,
            onboarding_dialog,
            panels,
            dialogs: DialogHost::new(),
            queue,
            catalog_queue,
            startup_recents_check,
            missing_recent_catalogs: Vec::new(),
            catalog_job: None,
            queued_catalog_jobs: VecDeque::new(),
            background_jobs,
            #[cfg(not(test))]
            ipc: assetcraft::AssetCraftIpcServer::start(None).ok(),
            #[cfg(test)]
            ipc: None,
            auto_ocr,
            hover_preview,
            disable_all_ai,
            subtitles,
            ocr_download_dialog: None,
            on_demand_ocr: None,
            asset_text_cache: None,
            asset_text_job: None,
            semantic_profile,
            semantic_perf,
            semantic_compute,
            semantic_search_mode,
            displayed_search_mode: if disable_all_ai {
                assetcraft::SearchMode::Keyword
            } else {
                semantic_search_mode
            },
            shortcuts: desktop_recents::shortcuts(),
            quick_preview_mode: desktop_recents::quick_preview_mode(),
            focus_library_search: false,
            semantic_download_dialog: None,
            similar_label: None,
            similar_scores: HashMap::new(),
            similar_thumb_raw: None,
            similar_thumb: None,
            tag_suggest_job: None,
            suggested_tags: None,
            last_reconcile_at: Instant::now(),
            pending_background_refresh: false,
            job_reports: Vec::new(),
            job_history_open: false,
            managed_resources: None,
            pending_pick: None,
            relink_original: None,
            relink_review: None,
            work: None,
            record_file_job: false,
            file_transfer: None,
            directory_watch: desktop_directory_watch::DirectoryWatch::default(),
            watch_runtime: desktop_watch_folders::LibraryWatchRuntime::default(),
            watch_folders_dialog: None,
            extensions_registry: assetcraft::discover_extensions(
                &assetcraft::default_extensions_dir()
                    .unwrap_or_else(|| PathBuf::from("extensions")),
            ),
            extensions_dialog: None,
            extension_action_dialog: None,
            extension_sources_dialog: None,
            drag_out_staging: desktop_drag_out::OutboundDragStaging::default(),
            outbound_drag_triggered: false,
            pending_toasts: Vec::new(),
            refreshing_directory: false,
            library_lifecycle: None,
            library: None,
            library_needs_reload: false,
            library_draft: None,
            import_draft: None,
            trash_import_originals: false,
            library_list_open: true,
            recents,
            browsing_files: true,
            files: FileBrowser::new(),
            query: String::new(),
            browse: Browse::default(),
            color_filter_open: false,
            custom_color_draft: PickedColor::rgb(craft::theme::Srgba::rgb(
                30.0 / 255.0,
                136.0 / 255.0,
                229.0 / 255.0,
            )),
            categories: Vec::new(),
            organization: Organization::default(),
            notes_draft: None,
            source_url_draft: None,
            license_draft: None,
            pending_notes: HashMap::new(),
            closing: false,
            close_note_dialog: false,
            tag_editor_draft: None,
            add_tags_draft: None,
            delete_category: None,
            smart_folder_draft: None,
            smart_folder_menu_target: None,
            delete_smart_folder: None,
            duplicates: None,
            delete_library: None,
            convert_library: None,
            conversion_location: None,
            trash_conversion_originals: false,
            empty_trash_open: false,
            open_categories: OpenSet::new(),
            collapsed_sections: HashSet::new(),
            category_draft: None,
            rows: Vec::new(),
            positions: HashMap::new(),
            asset_grid: AssetGrid::default(),
            asset_menu_target: None,
            library_menu_target: None,
            status: None,
            alert: startup_error,
            upgrade: None,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            recovery_notice,
            announcement: None,
            previews,
            viewer,
            revealed_bundle: None,
            opened_bundles: Vec::new(),
            restore_grid_focus: false,
            pending_quick_preview_close: false,
            quick_preview_hold_started: None,
            library_view_revision: 0,
            selection: Selection::default(),
            display: DisplayMode::default(),
            zoom: TileZoom::Ladder.default_value(),
            zoom_limit: 5.0,
            show_details: false,
            navigation_hidden: false,
            inspector_hidden: false,
            sidebar_focus: None,
            sidebar_selection: SidebarSelection::default(),
            clipboard: desktop_clipboard::DesktopClipboard::new(),
            library_undo: desktop_undo::LibraryUndoStack::default(),
            file_undo: desktop_undo::FileUndoStack::default(),
        }
    }

    fn poll_background_jobs(&mut self, ctx: &Context) {
        if let Some(dialog) = self.ocr_download_dialog.as_ref()
            && let Some(outcome) = dialog.poll(ctx)
        {
            let pending = self
                .ocr_download_dialog
                .take()
                .and_then(|d| d.pending_action);
            match outcome {
                Ok(()) => {
                    self.background_jobs.shared_ocr_engine().clear();
                    self.set_status(
                        Tone::Good,
                        "Local OCR models installed".to_owned(),
                        Vec::new(),
                    );
                    if let Some(action) = pending {
                        match action {
                            PendingOcrAction::RunLibrary {
                                path,
                                library_name,
                                force_reset,
                            } => {
                                self.background_jobs.enqueue(
                                    path,
                                    library_name,
                                    IncrementalTask::Ocr,
                                    force_reset,
                                );
                            }
                            PendingOcrAction::RunAsset {
                                path,
                                asset_id,
                                force_pdf,
                            } => {
                                self.on_demand_ocr = Some(OnDemandOcrJob::start(
                                    path,
                                    asset_id,
                                    force_pdf,
                                    self.background_jobs.shared_ocr_engine(),
                                ));
                            }
                        }
                    } else if self.auto_ocr
                        && let Some(library) = &self.library
                    {
                        self.background_jobs.enqueue(
                            library.path.clone(),
                            library.library.name.clone(),
                            IncrementalTask::Ocr,
                            false,
                        );
                    }
                }
                Err(err) => {
                    self.set_status(
                        Tone::Warn,
                        "OCR model download did not complete".to_owned(),
                        vec![err],
                    );
                }
            }
        }

        if let Some(job) = self.on_demand_ocr.as_ref()
            && let Some(done) = job.poll(ctx)
        {
            let title = job.title();
            self.on_demand_ocr = None;
            let matches_open = self
                .library
                .as_ref()
                .is_some_and(|open| open.path == done.catalog_path);
            if done.cancelled {
                self.record_job(
                    title,
                    Status {
                        tone: Tone::Warn,
                        summary: "Cancelled".to_owned(),
                        details: Vec::new(),
                    },
                );
                if matches_open {
                    self.set_status(Tone::Warn, "OCR cancelled".to_owned(), Vec::new());
                }
            } else {
                match done.text {
                    Ok(text) => {
                        let summary = if text.is_empty() {
                            "OCR complete (no text detected)".to_owned()
                        } else {
                            "OCR text extracted".to_owned()
                        };
                        self.record_job(
                            title,
                            Status {
                                tone: Tone::Good,
                                summary: summary.clone(),
                                details: Vec::new(),
                            },
                        );
                        if matches_open {
                            if let Some((path, id, cached)) = self.asset_text_cache.as_mut()
                                && *path == done.catalog_path
                                && *id == done.asset_id
                            {
                                cached.ocr_text = text;
                            } else {
                                self.asset_text_cache = None;
                            }
                            notify_model_result(ctx, Tone::Good, summary, Vec::new());
                        }
                    }
                    Err(err) => {
                        self.record_job(
                            title,
                            Status {
                                tone: Tone::Bad,
                                summary: "OCR failed".to_owned(),
                                details: vec![err.clone()],
                            },
                        );
                        if matches_open {
                            notify_model_result(ctx, Tone::Bad, "OCR failed", vec![err]);
                        }
                    }
                }
            }
        }

        if let Some(job) = self.asset_text_job.as_ref()
            && let Some(done) = job.poll(ctx)
        {
            self.asset_text_job = None;
            if self
                .library
                .as_ref()
                .is_some_and(|open| open.path == done.catalog_path)
                && let Ok(text) = done.text
            {
                self.asset_text_cache = Some((done.catalog_path, done.asset_id, text));
            }
        }

        if let Some(dialog) = self.semantic_download_dialog.as_ref()
            && let Some(outcome) = dialog.poll(ctx)
        {
            if dialog.is_audio_addon_download() {
                match outcome {
                    Ok(()) => {
                        self.background_jobs.shared_semantic_engine().unload();
                        if let Some(d) = self.semantic_download_dialog.as_mut() {
                            d.finish_audio_addon_download();
                        }
                        notify_model_result(
                            ctx,
                            Tone::Good,
                            "EmbeddingGemma 2 audio encoder add-on installed".to_owned(),
                            Vec::new(),
                        );
                        if self.semantic_profile
                            == assetcraft::SemanticModelProfile::MaxEmbeddingGemma2
                            && self.semantic_perf != SemanticPerfProfile::Off
                            && let Some(library) = self.library.as_ref()
                        {
                            self.background_jobs.enqueue(
                                library.path.clone(),
                                library.library.name.clone(),
                                IncrementalTask::SemanticEmbeddings,
                                false,
                            );
                        }
                    }
                    Err(err) => {
                        if let Some(d) = self.semantic_download_dialog.as_mut() {
                            d.finish_audio_addon_download();
                        }
                        notify_model_result(
                            ctx,
                            Tone::Warn,
                            "Audio encoder add-on download did not complete".to_owned(),
                            vec![err],
                        );
                    }
                }
            } else if dialog.is_offline_import() {
                let imported_profile = dialog.active_profile();
                match outcome {
                    Ok(()) => {
                        self.background_jobs.shared_semantic_engine().unload();
                        self.set_semantic_profile(imported_profile);
                        let note = self.semantic_download_dialog.as_mut().and_then(|d| {
                            let note = d.finish_offline_import();
                            d.refresh_library_stats();
                            note
                        });
                        notify_model_result(
                            ctx,
                            Tone::Good,
                            note.unwrap_or_else(|| {
                                "Semantic models imported from offline folder".to_owned()
                            }),
                            Vec::new(),
                        );
                    }
                    Err(err) => {
                        if let Some(d) = self.semantic_download_dialog.as_mut() {
                            let _ = d.finish_offline_import();
                        }
                        notify_model_result(
                            ctx,
                            Tone::Bad,
                            "Could not import offline models",
                            vec![err],
                        );
                    }
                }
            } else {
                let downloaded_profile = dialog.active_profile();
                let pending = self
                    .semantic_download_dialog
                    .take()
                    .and_then(|d| d.pending_action);
                match outcome {
                    Ok(()) => {
                        self.background_jobs.shared_semantic_engine().unload();
                        self.set_semantic_profile(downloaded_profile);
                        notify_model_result(
                            ctx,
                            Tone::Good,
                            format!(
                                "{} semantic models installed",
                                self.semantic_profile.display_name()
                            ),
                            Vec::new(),
                        );
                        self.run_pending_semantic_action(pending);
                    }
                    Err(err) => {
                        notify_model_result(
                            ctx,
                            Tone::Warn,
                            "Semantic model download did not complete".to_owned(),
                            vec![err],
                        );
                    }
                }
            }
        }

        if let Some(job) = self.tag_suggest_job.as_ref()
            && let Some(done) = job.poll(ctx)
        {
            let title = job.title();
            self.tag_suggest_job = None;
            let matches_open = self
                .library
                .as_ref()
                .is_some_and(|open| open.path == done.catalog_path);
            if done.cancelled {
                self.record_job(
                    title,
                    Status {
                        tone: Tone::Warn,
                        summary: "Cancelled".to_owned(),
                        details: Vec::new(),
                    },
                );
                if matches_open {
                    self.set_status(
                        Tone::Warn,
                        "Tag suggestion cancelled".to_owned(),
                        Vec::new(),
                    );
                }
            } else {
                match done.suggestions {
                    Ok(tags) => {
                        let count = tags.len();
                        let (tone, summary) = if count == 0 {
                            (Tone::Warn, "No matching tag suggestions found".to_owned())
                        } else if count == 1 {
                            (Tone::Good, "Found 1 tag suggestion".to_owned())
                        } else {
                            (Tone::Good, format!("Found {count} tag suggestions"))
                        };
                        self.record_job(
                            title,
                            Status {
                                tone,
                                summary: summary.clone(),
                                details: Vec::new(),
                            },
                        );
                        if matches_open {
                            if count == 0 {
                                self.set_status(tone, summary, Vec::new());
                            }
                            self.suggested_tags = Some((done.asset_ids, tags));
                        }
                    }
                    Err(err) => {
                        self.record_job(
                            title,
                            Status {
                                tone: Tone::Bad,
                                summary: "Tag suggestion failed".to_owned(),
                                details: vec![err.clone()],
                            },
                        );
                        if matches_open {
                            self.set_status(
                                Tone::Bad,
                                "Tag suggestion failed".to_owned(),
                                vec![err],
                            );
                        }
                    }
                }
            }
        }

        // Periodic lightweight stat()-only reconcile every 5 minutes when idle.
        if self.idle()
            && self.last_reconcile_at.elapsed() >= RECONCILE_INTERVAL
            && let Some(library) = &self.library
        {
            self.last_reconcile_at = Instant::now();
            self.background_jobs.enqueue(
                library.path.clone(),
                library.library.name.clone(),
                IncrementalTask::Reconcile,
                false,
            );
        }

        let busy_catalog = self.catalog_job.as_ref().map(|job| job.catalog.as_path());
        for done in self.background_jobs.poll(ctx, busy_catalog, self.auto_ocr) {
            if matches!(done.tone, Tone::Good) {
                self.pending_background_refresh = true;
                self.asset_text_cache = None;
            }
            self.record_job(
                done.title,
                Status {
                    tone: done.tone,
                    summary: done.summary,
                    details: done.details,
                },
            );
        }
        if self.pending_background_refresh
            && self.idle()
            && !self.browsing_files
            && self.similar_label.is_none()
            && let Some(library) = &self.library
        {
            self.pending_background_refresh = false;
            let ctx = self.semantic_search_ctx();
            self.submit(
                Operation::Find(library.path.clone(), self.browse.clone(), ctx, true),
                Word::plain("Refreshing library…"),
            );
        }
    }

    fn semantic_search_ctx(&self) -> Option<SemanticSearchCtx> {
        if self.disable_all_ai || self.semantic_perf == SemanticPerfProfile::Off {
            return None;
        }
        Some(SemanticSearchCtx {
            engine: self.background_jobs.shared_semantic_engine(),
            profile: self.semantic_profile,
            eg2_soft_tokens: self.semantic_perf.eg2_soft_tokens(),
            compute: self.semantic_compute,
            mode: self.semantic_search_mode,
        })
    }

    fn set_semantic_profile(&mut self, profile: assetcraft::SemanticModelProfile) {
        self.semantic_profile = profile;
        desktop_recents::set_semantic_profile(profile);
        self.background_jobs.set_semantic_config(
            self.semantic_profile,
            self.semantic_perf,
            self.semantic_compute,
        );
        self.suggested_tags = None;
    }

    fn set_semantic_perf(&mut self, perf: SemanticPerfProfile) {
        self.semantic_perf = perf;
        desktop_recents::set_semantic_perf(perf);
        self.background_jobs.set_semantic_config(
            self.semantic_profile,
            self.semantic_perf,
            self.semantic_compute,
        );
        if perf != SemanticPerfProfile::Off
            && assetcraft::semantic_model_status(self.semantic_profile).installed
            && let Some(library) = &self.library
        {
            self.background_jobs.enqueue(
                library.path.clone(),
                library.library.name.clone(),
                IncrementalTask::SemanticEmbeddings,
                false,
            );
        }
    }

    fn set_semantic_compute(&mut self, compute: assetcraft::ComputeDevicePreference) {
        self.semantic_compute = compute;
        desktop_recents::set_semantic_compute(compute);
        self.background_jobs.set_semantic_config(
            self.semantic_profile,
            self.semantic_perf,
            self.semantic_compute,
        );
    }

    fn current_global_preferences(&self) -> GlobalPreferences {
        GlobalPreferences {
            startup_behavior: self.startup_behavior,
            hover_preview: self.hover_preview,
            disable_all_ai: self.disable_all_ai,
            auto_ocr: self.auto_ocr,
            semantic_profile: self.semantic_profile,
            semantic_perf: self.semantic_perf,
            semantic_compute: self.semantic_compute,
            semantic_search_mode: self.semantic_search_mode,
            shortcuts: self.shortcuts.clone(),
            quick_preview_mode: self.quick_preview_mode,
            subtitles: self.subtitles,
        }
    }

    fn open_preferences(&mut self, initial_page: Option<&str>) {
        if self.preferences_dialog.is_none() {
            let saved = self.current_global_preferences();
            self.preferences_dialog = Some(PreferencesDialog::open(saved, initial_page));
        }
    }

    fn apply_global_preferences(
        &mut self,
        baseline: Option<&GlobalPreferences>,
        prefs: GlobalPreferences,
    ) {
        if baseline.is_none_or(|b| prefs.startup_behavior != b.startup_behavior)
            && prefs.startup_behavior != self.startup_behavior
        {
            self.startup_behavior = prefs.startup_behavior;
            desktop_recents::set_startup_behavior(prefs.startup_behavior);
        }
        if baseline.is_none_or(|b| prefs.hover_preview != b.hover_preview)
            && prefs.hover_preview != self.hover_preview
        {
            self.hover_preview = prefs.hover_preview;
            desktop_recents::set_hover_preview_enabled(prefs.hover_preview);
            self.previews.set_hover_preview_enabled(prefs.hover_preview);
        }
        if baseline.is_none_or(|b| prefs.subtitles != b.subtitles)
            && prefs.subtitles != self.subtitles
        {
            self.subtitles = prefs.subtitles;
            desktop_recents::set_subtitle_preferences(prefs.subtitles);
            self.viewer.set_subtitle_preferences(prefs.subtitles);
        }
        if baseline.is_none_or(|b| prefs.disable_all_ai != b.disable_all_ai)
            && prefs.disable_all_ai != self.disable_all_ai
        {
            self.disable_all_ai = prefs.disable_all_ai;
            desktop_recents::set_disable_all_ai(prefs.disable_all_ai);
            self.background_jobs.set_ai_disabled(prefs.disable_all_ai);
            if prefs.disable_all_ai {
                if let Some(dialog) = self.ocr_download_dialog.take() {
                    dialog.cancel();
                }
                if let Some(dialog) = self.semantic_download_dialog.take() {
                    dialog.cancel();
                }
                if let Some(job) = self.on_demand_ocr.take() {
                    job.cancel();
                }
                if let Some(job) = self.tag_suggest_job.take() {
                    job.cancel();
                }
                self.suggested_tags = None;
                self.displayed_search_mode = assetcraft::SearchMode::Keyword;
                let cleared_similar = self.similar_label.take().is_some();
                self.similar_scores.clear();
                self.similar_thumb_raw = None;
                self.similar_thumb = None;
                if (cleared_similar || !self.browse.query.trim().is_empty())
                    && self.idle()
                    && let Some(library) = &self.library
                {
                    self.submit(
                        Operation::Find(library.path.clone(), self.browse.clone(), None, false),
                        Word::plain("Refreshing library…"),
                    );
                }
            } else {
                self.displayed_search_mode = self.semantic_search_mode;
                if let Some(library) = &self.library {
                    if self.auto_ocr && assetcraft::ocrs_model_status().installed {
                        self.background_jobs.enqueue(
                            library.path.clone(),
                            library.library.name.clone(),
                            IncrementalTask::Ocr,
                            false,
                        );
                    }
                    if self.semantic_perf != SemanticPerfProfile::Off
                        && assetcraft::semantic_model_status(self.semantic_profile).installed
                    {
                        self.background_jobs.enqueue(
                            library.path.clone(),
                            library.library.name.clone(),
                            IncrementalTask::SemanticEmbeddings,
                            false,
                        );
                    }
                    if !self.browse.query.trim().is_empty() && self.idle() {
                        let ctx = self.semantic_search_ctx();
                        self.submit(
                            Operation::Find(library.path.clone(), self.browse.clone(), ctx, false),
                            Word::plain("Searching…"),
                        );
                    }
                }
            }
        }
        if baseline.is_none_or(|b| prefs.auto_ocr != b.auto_ocr) && prefs.auto_ocr != self.auto_ocr
        {
            self.auto_ocr = prefs.auto_ocr;
            desktop_recents::set_auto_ocr_enabled(prefs.auto_ocr);
            if !self.disable_all_ai
                && self.auto_ocr
                && assetcraft::ocrs_model_status().installed
                && let Some(library) = &self.library
            {
                self.background_jobs.enqueue(
                    library.path.clone(),
                    library.library.name.clone(),
                    IncrementalTask::Ocr,
                    false,
                );
            }
        }
        let mut profile_changed = false;
        if baseline.is_none_or(|b| prefs.semantic_profile != b.semantic_profile)
            && prefs.semantic_profile != self.semantic_profile
        {
            self.set_semantic_profile(prefs.semantic_profile);
            profile_changed = true;
        }
        if baseline.is_none_or(|b| prefs.semantic_perf != b.semantic_perf)
            && prefs.semantic_perf != self.semantic_perf
        {
            self.set_semantic_perf(prefs.semantic_perf);
        }
        if baseline.is_none_or(|b| prefs.semantic_compute != b.semantic_compute)
            && prefs.semantic_compute != self.semantic_compute
        {
            self.set_semantic_compute(prefs.semantic_compute);
        }
        if baseline.is_none_or(|b| prefs.semantic_search_mode != b.semantic_search_mode)
            && prefs.semantic_search_mode != self.semantic_search_mode
        {
            self.semantic_search_mode = prefs.semantic_search_mode;
            if !self.disable_all_ai {
                self.displayed_search_mode = prefs.semantic_search_mode;
            }
            desktop_recents::set_semantic_search_mode(prefs.semantic_search_mode);
        }
        if baseline.is_none_or(|b| prefs.shortcuts != b.shortcuts)
            && prefs.shortcuts != self.shortcuts
        {
            self.shortcuts = prefs.shortcuts;
            desktop_recents::set_shortcuts(&self.shortcuts);
        }
        if baseline.is_none_or(|b| prefs.quick_preview_mode != b.quick_preview_mode)
            && prefs.quick_preview_mode != self.quick_preview_mode
        {
            self.quick_preview_mode = prefs.quick_preview_mode;
            desktop_recents::set_quick_preview_mode(prefs.quick_preview_mode);
        }
        if !self.disable_all_ai
            && profile_changed
            && assetcraft::semantic_model_status(self.semantic_profile).installed
            && self
                .semantic_download_dialog
                .as_ref()
                .is_some_and(|worker| !worker.is_downloading() && worker.pending_action.is_some())
        {
            let pending = self
                .semantic_download_dialog
                .take()
                .and_then(|worker| worker.pending_action);
            self.run_pending_semantic_action(pending);
        }
    }

    fn semantic_worker_busy(&self) -> bool {
        self.semantic_download_dialog
            .as_ref()
            .is_some_and(SemanticModelDialog::is_downloading)
    }

    fn queue_semantic_setup(
        &mut self,
        pending: Option<PendingSemanticAction>,
        lib_info: Option<(PathBuf, String)>,
    ) {
        if self.disable_all_ai {
            return;
        }
        if let Some(worker) = self.semantic_download_dialog.as_mut()
            && worker.is_downloading()
        {
            if pending.is_some() {
                worker.pending_action = pending;
            }
        } else {
            self.semantic_download_dialog = Some(SemanticModelDialog::new(
                self.semantic_profile,
                pending,
                lib_info,
            ));
        }
        self.open_preferences(Some("semantic"));
    }

    fn preferences_dialog(&mut self, ui: &mut Ui) {
        let Some(mut dialog) = self.preferences_dialog.take() else {
            return;
        };
        dialog.sync_live_globals(&self.current_global_preferences());
        let system_dark = self.environment.resolved(ui.ctx()).mode == craft::theme::Mode::Dark;
        let memory_state = self.background_jobs.shared_semantic_engine().memory_state();
        let semantic_loaded = memory_state == Some(true);
        let semantic_memory_label = match memory_state {
            Some(true) => "Loaded in RAM".to_owned(),
            Some(false) => "Unloaded (lazy)".to_owned(),
            None => "Active".to_owned(),
        };
        let semantic_compute_label = self
            .background_jobs
            .shared_semantic_engine()
            .active_device_info(self.semantic_compute)
            .label;
        let shared_model_folders_count = assetcraft::discover_shared_model_folders().len();
        let (
            semantic_downloading,
            semantic_offline_importing,
            semantic_download_file,
            semantic_download_bytes,
            semantic_download_total,
        ) = if let Some(worker) = self.semantic_download_dialog.as_ref()
            && worker.is_downloading()
        {
            let snap = worker.snapshot();
            (
                true,
                worker.is_offline_import(),
                snap.file_name,
                snap.downloaded_bytes,
                snap.total_bytes,
            )
        } else {
            (false, false, String::new(), 0, 0)
        };
        let info = PreferencesContextInfo {
            system_dark,
            semantic_loaded,
            semantic_memory_label,
            semantic_compute_label,
            shared_model_folders_count,
            semantic_downloading,
            semantic_offline_importing,
            semantic_download_file,
            semantic_download_bytes,
            semantic_download_total,
        };
        let outcome = dialog.show(ui, &mut self.suite_theme, &info);
        if let Some((baseline, globals)) = outcome.applied_globals {
            self.apply_global_preferences(Some(&baseline), globals);
        }
        let mut keep_open = outcome.closed.is_none();
        for action in outcome.actions {
            match action {
                PreferencesAction::OpenOnboarding => {
                    if self.semantic_worker_busy() {
                        notify_model_result(
                            ui.ctx(),
                            Tone::Warn,
                            "A semantic model installation is already in progress",
                            Vec::new(),
                        );
                        continue;
                    }
                    keep_open = false;
                    self.onboarding_dialog = Some(OnboardingDialog::new(
                        self.disable_all_ai,
                        self.auto_ocr,
                        self.semantic_profile,
                        self.semantic_perf,
                        self.semantic_compute,
                    ));
                }
                PreferencesAction::OpenOcrModels => {
                    keep_open = false;
                    self.ocr_download_dialog = Some(OcrModelDownloadDialog::new(None));
                }
                PreferencesAction::DownloadSemanticModel(profile) => {
                    if self.semantic_worker_busy() {
                        notify_model_result(
                            ui.ctx(),
                            Tone::Warn,
                            "A semantic model installation is already in progress",
                            Vec::new(),
                        );
                        continue;
                    }
                    let pending = self
                        .semantic_download_dialog
                        .take()
                        .and_then(|d| d.pending_action);
                    let mut worker =
                        SemanticModelDialog::new(profile, pending, self.open_library_info());
                    worker.start_download();
                    self.semantic_download_dialog = Some(worker);
                }
                PreferencesAction::CancelSemanticDownload => {
                    if let Some(worker) = self.semantic_download_dialog.as_ref() {
                        worker.cancel();
                    }
                }
                PreferencesAction::ImportSemanticModels(profile) => {
                    if self.semantic_worker_busy() {
                        notify_model_result(
                            ui.ctx(),
                            Tone::Warn,
                            "A semantic model installation is already in progress",
                            Vec::new(),
                        );
                        continue;
                    }
                    let pending = self
                        .semantic_download_dialog
                        .take()
                        .and_then(|d| d.pending_action);
                    self.semantic_download_dialog = Some(SemanticModelDialog::new(
                        profile,
                        pending,
                        self.open_library_info(),
                    ));
                    self.pick(
                        Pick::ImportSemanticModels,
                        PickRequest::folder("import-semantic-models")
                            .title("Select folder containing local semantic model files"),
                    );
                }
                PreferencesAction::DeleteSemanticModel(profile) => {
                    self.background_jobs.shared_semantic_engine().unload();
                    match assetcraft::delete_semantic_models(profile) {
                        Ok(()) => notify_model_result(
                            ui.ctx(),
                            Tone::Good,
                            format!("Removed cached {} models", profile.display_name()),
                            Vec::new(),
                        ),
                        Err(err) => notify_model_result(
                            ui.ctx(),
                            Tone::Bad,
                            "Could not remove cached semantic models",
                            vec![err.to_string()],
                        ),
                    }
                }
                PreferencesAction::DownloadSemanticAudioAddon => {
                    if self.semantic_worker_busy() {
                        notify_model_result(
                            ui.ctx(),
                            Tone::Warn,
                            "A semantic model installation is already in progress",
                            Vec::new(),
                        );
                        continue;
                    }
                    let mut worker = SemanticModelDialog::new(
                        assetcraft::SemanticModelProfile::MaxEmbeddingGemma2,
                        None,
                        self.open_library_info(),
                    );
                    worker.start_audio_addon_download();
                    self.semantic_download_dialog = Some(worker);
                }
                PreferencesAction::DeleteSemanticAudioAddon => {
                    let shared = self.background_jobs.shared_semantic_engine();
                    let mut worker = SemanticModelDialog::new(
                        assetcraft::SemanticModelProfile::MaxEmbeddingGemma2,
                        None,
                        self.open_library_info(),
                    );
                    match worker.delete_audio_addon(&shared) {
                        Ok(()) => notify_model_result(
                            ui.ctx(),
                            Tone::Good,
                            "Removed EmbeddingGemma 2 audio encoder add-on",
                            Vec::new(),
                        ),
                        Err(err) => notify_model_result(
                            ui.ctx(),
                            Tone::Bad,
                            "Could not remove audio encoder add-on",
                            vec![err],
                        ),
                    }
                }
                PreferencesAction::UnloadSemanticModels => {
                    self.background_jobs.shared_semantic_engine().unload();
                    notify_model_result(
                        ui.ctx(),
                        Tone::Good,
                        "Semantic AI models unloaded from RAM",
                        Vec::new(),
                    );
                }
            }
        }
        if keep_open {
            self.preferences_dialog = Some(dialog);
        }
    }

    fn onboarding_dialog(&mut self, ui: &mut Ui) {
        let Some(mut dialog) = self.onboarding_dialog.take() else {
            return;
        };
        let system_dark = self.environment.resolved(ui.ctx()).mode == craft::theme::Mode::Dark;
        let outcome = dialog.show(ui, &mut self.suite_theme, system_dark);
        if let Some((tone, message)) = outcome.toast {
            notify_model_result(ui.ctx(), tone, message, Vec::new());
        }
        if let Some(ai) = outcome.apply_ai_prefs {
            let mut prefs = self.current_global_preferences();
            prefs.auto_ocr = ai.auto_ocr;
            prefs.semantic_profile = ai.semantic_profile;
            prefs.semantic_perf = ai.semantic_perf;
            prefs.semantic_compute = ai.semantic_compute;
            self.apply_global_preferences(None, prefs);
        }
        if outcome.close {
            desktop_recents::mark_onboarding_seen();
            match outcome.finish_action {
                Some(OnboardingFinishAction::CreateLibrary) => {
                    self.open_create_library(ui.ctx());
                }
                Some(OnboardingFinishAction::OpenLibrary) => {
                    self.open_picker();
                }
                Some(OnboardingFinishAction::StartBrowsing) | None => {}
            }
        } else {
            self.onboarding_dialog = Some(dialog);
        }
    }

    fn run_pending_semantic_action(&mut self, action: Option<PendingSemanticAction>) {
        if self.disable_all_ai {
            return;
        }
        if let Some(action) = action {
            match action {
                PendingSemanticAction::RunLibrary {
                    path,
                    library_name,
                    force_reset,
                } => {
                    if self.semantic_perf == SemanticPerfProfile::Off {
                        self.set_semantic_perf(SemanticPerfProfile::Balanced);
                    }
                    self.background_jobs.enqueue(
                        path,
                        library_name,
                        IncrementalTask::SemanticEmbeddings,
                        force_reset,
                    );
                }
                PendingSemanticAction::FindSimilarAsset {
                    path,
                    asset_id,
                    label,
                } => {
                    let ctx = SemanticSearchCtx {
                        engine: self.background_jobs.shared_semantic_engine(),
                        profile: self.semantic_profile,
                        eg2_soft_tokens: self.semantic_perf.eg2_soft_tokens(),
                        compute: self.semantic_compute,
                        mode: self.semantic_search_mode,
                    };
                    self.submit(
                        Operation::FindSimilarAsset(
                            path,
                            asset_id,
                            label,
                            ctx,
                            self.browse.clone(),
                        ),
                        Word::plain("Finding visually similar assets…"),
                    );
                }
                PendingSemanticAction::SearchByImage { path, image_path } => {
                    let ctx = SemanticSearchCtx {
                        engine: self.background_jobs.shared_semantic_engine(),
                        profile: self.semantic_profile,
                        eg2_soft_tokens: self.semantic_perf.eg2_soft_tokens(),
                        compute: self.semantic_compute,
                        mode: self.semantic_search_mode,
                    };
                    self.submit(
                        Operation::FindSimilarImage(path, image_path, ctx, self.browse.clone()),
                        Word::plain("Searching by image…"),
                    );
                }
                PendingSemanticAction::SuggestTags { path, asset_ids } => {
                    self.tag_suggest_job = Some(OnDemandTagSuggestJob::start(
                        path,
                        asset_ids,
                        self.semantic_profile,
                        self.semantic_perf.eg2_soft_tokens(),
                        self.semantic_compute,
                        self.background_jobs.shared_semantic_engine(),
                    ));
                }
            }
        } else if self.semantic_perf != SemanticPerfProfile::Off
            && assetcraft::semantic_model_status(self.semantic_profile).installed
            && let Some(library) = &self.library
        {
            self.background_jobs.enqueue(
                library.path.clone(),
                library.library.name.clone(),
                IncrementalTask::SemanticEmbeddings,
                false,
            );
        }
    }

    fn open_library_info(&self) -> Option<(PathBuf, String)> {
        self.library
            .as_ref()
            .map(|l| (l.path.clone(), l.library.name.clone()))
    }

    fn request_library_semantic(&mut self, path: PathBuf, library_name: String, force_reset: bool) {
        if self.disable_all_ai {
            return;
        }
        if assetcraft::semantic_model_status(self.semantic_profile).installed {
            if self.semantic_perf == SemanticPerfProfile::Off {
                self.set_semantic_perf(SemanticPerfProfile::Balanced);
            }
            self.background_jobs.enqueue(
                path,
                library_name,
                IncrementalTask::SemanticEmbeddings,
                force_reset,
            );
        } else {
            self.queue_semantic_setup(
                Some(PendingSemanticAction::RunLibrary {
                    path: path.clone(),
                    library_name: library_name.clone(),
                    force_reset,
                }),
                Some((path, library_name)),
            );
        }
    }

    fn request_find_similar_asset(&mut self, asset_id: Uuid, label: String) {
        if self.disable_all_ai {
            return;
        }
        let Some(library) = &self.library else {
            return;
        };
        let path = library.path.clone();
        let lib_info = self.open_library_info();
        if assetcraft::semantic_model_status(self.semantic_profile).installed {
            self.run_pending_semantic_action(Some(PendingSemanticAction::FindSimilarAsset {
                path,
                asset_id,
                label,
            }));
        } else {
            self.queue_semantic_setup(
                Some(PendingSemanticAction::FindSimilarAsset {
                    path,
                    asset_id,
                    label,
                }),
                lib_info,
            );
        }
    }

    fn request_search_by_image(&mut self, image_path: PathBuf) {
        if self.disable_all_ai {
            return;
        }
        let Some(library) = &self.library else {
            return;
        };
        let path = library.path.clone();
        let lib_info = self.open_library_info();
        if assetcraft::semantic_model_status(self.semantic_profile).installed {
            self.run_pending_semantic_action(Some(PendingSemanticAction::SearchByImage {
                path,
                image_path,
            }));
        } else {
            self.queue_semantic_setup(
                Some(PendingSemanticAction::SearchByImage { path, image_path }),
                lib_info,
            );
        }
    }

    fn request_suggest_tags(&mut self, asset_ids: Vec<Uuid>) {
        if self.disable_all_ai || asset_ids.is_empty() {
            return;
        }
        let Some(library) = &self.library else {
            return;
        };
        let path = library.path.clone();
        let lib_info = self.open_library_info();
        if assetcraft::semantic_model_status(self.semantic_profile).installed {
            self.run_pending_semantic_action(Some(PendingSemanticAction::SuggestTags {
                path,
                asset_ids,
            }));
        } else {
            self.queue_semantic_setup(
                Some(PendingSemanticAction::SuggestTags { path, asset_ids }),
                lib_info,
            );
        }
    }

    fn request_library_ocr(&mut self, path: PathBuf, library_name: String, force_reset: bool) {
        if self.disable_all_ai {
            return;
        }
        if assetcraft::ocrs_model_status().installed {
            self.background_jobs
                .enqueue(path, library_name, IncrementalTask::Ocr, force_reset);
        } else {
            self.ocr_download_dialog = Some(OcrModelDownloadDialog::new(Some(
                PendingOcrAction::RunLibrary {
                    path,
                    library_name,
                    force_reset,
                },
            )));
        }
    }

    fn request_asset_ocr(&mut self, asset_id: Uuid, force_pdf: bool) {
        if self.disable_all_ai {
            return;
        }
        let Some(library) = &self.library else {
            return;
        };
        let path = library.path.clone();
        if assetcraft::ocrs_model_status().installed {
            self.on_demand_ocr = Some(OnDemandOcrJob::start(
                path,
                asset_id,
                force_pdf,
                self.background_jobs.shared_ocr_engine(),
            ));
        } else {
            self.ocr_download_dialog = Some(OcrModelDownloadDialog::new(Some(
                PendingOcrAction::RunAsset {
                    path,
                    asset_id,
                    force_pdf,
                },
            )));
        }
    }

    fn reset_library_state(&mut self) {
        self.background_jobs.stop_all();
        self.watch_runtime.clear();
        self.watch_folders_dialog = None;
        self.extension_action_dialog = None;
        self.extension_sources_dialog = None;
        self.drag_out_staging.clear();
        self.library_needs_reload = false;
        self.selection = Selection::default();
        self.library_draft = None;
        self.import_draft = None;
        self.query.clear();
        self.browse = Browse::default();
        self.color_filter_open = false;
        self.notes_draft = None;
        self.source_url_draft = None;
        self.license_draft = None;
        self.tag_editor_draft = None;
        self.add_tags_draft = None;
        self.delete_category = None;
        self.smart_folder_draft = None;
        self.smart_folder_menu_target = None;
        self.delete_smart_folder = None;
        self.duplicates = None;
        self.empty_trash_open = false;
        self.relink_original = None;
        self.relink_review = None;
        self.managed_resources = None;
        self.asset_menu_target = None;
        self.open_categories = OpenSet::new();
        self.collapsed_sections.clear();
        self.category_draft = None;
        self.similar_label = None;
        self.similar_scores.clear();
        self.similar_thumb_raw = None;
        self.similar_thumb = None;
        if let Some(job) = self.on_demand_ocr.take() {
            job.cancel();
        }
        self.asset_text_cache = None;
        self.asset_text_job = None;
        if let Some(job) = self.tag_suggest_job.take() {
            job.cancel();
        }
        self.suggested_tags = None;
        self.pending_background_refresh = false;
        self.displayed_search_mode = if self.disable_all_ai {
            assetcraft::SearchMode::Keyword
        } else {
            self.semantic_search_mode
        };
        self.library_undo.clear();
    }

    fn workspace_shortcuts_enabled(&self, ctx: &Context) -> bool {
        if self.any_modal_open() {
            return false;
        }
        if craft::ui::runtime::overlay::any_open(ctx, craft::ui::runtime::overlay::OpenFilter::Keys)
        {
            return false;
        }
        if craft::ui::runtime::focus::focused_rec(ctx).is_some_and(|focused| focused.stop.text) {
            return false;
        }
        let focused = ctx.memory(|memory| memory.focused());
        let raw_text_focused =
            focused.is_some_and(|id| craft::egui::TextEdit::load_state(ctx, id).is_some());
        !raw_text_focused
    }

    fn any_modal_open(&self) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if self.recovery_notice.is_some() {
            return true;
        }
        self.files.modal_open()
            || !self.missing_recent_catalogs.is_empty()
            || self.library_draft.is_some()
            || self.upgrade.is_some()
            || self.alert.is_some()
            || self.delete_category.is_some()
            || self.smart_folder_draft.is_some()
            || self.delete_smart_folder.is_some()
            || self.duplicates.is_some()
            || self.watch_folders_dialog.is_some()
            || self.extensions_dialog.is_some()
            || self.extension_action_dialog.is_some()
            || self.extension_sources_dialog.is_some()
            || self.ocr_download_dialog.is_some()
            || self.preferences_dialog.is_some()
            || self.onboarding_dialog.is_some()
            || self.delete_library.is_some()
            || self.convert_library.is_some()
            || self.job_history_open
            || self.managed_resources.is_some()
            || self.import_draft.is_some()
            || self.empty_trash_open
            || self.relink_original.is_some()
            || self.relink_review.is_some()
            || self.tag_editor_draft.is_some()
            || self.add_tags_draft.is_some()
            || self.close_note_dialog
    }

    fn idle(&self) -> bool {
        self.file_manager_idle() && (self.browsing_files || self.catalog_job.is_none())
    }

    fn file_manager_idle(&self) -> bool {
        self.pending_pick.is_none() && self.work.is_none() && self.import_draft.is_none()
    }

    fn catalog_idle(&self) -> bool {
        self.file_manager_idle() && self.catalog_job.is_none()
    }

    fn pick(&mut self, kind: Pick, request: PickRequest) {
        if self.idle()
            || (matches!(kind, Pick::ConversionLocation | Pick::SubtitleFile)
                && self.file_manager_idle())
        {
            self.pending_pick = Some((self.host.files().pick(request), kind));
        }
    }

    fn cancel_pending_pick(&mut self) {
        if let Some((id, _)) = self.pending_pick.take() {
            self.host.files().forget(id);
        }
    }

    fn open_subtitle_picker(&mut self) {
        let mut request = PickRequest::open("load-subtitle")
            .title("Choose a subtitle file")
            .filter("Subtitles", &["srt", "vtt"]);
        if let Some(dir) = self.viewer.path().and_then(|path| path.parent()) {
            request.directory = Some(dir.to_path_buf());
        }
        self.pick(Pick::SubtitleFile, request);
    }

    fn submit(&mut self, operation: Operation, text: Word) {
        if let Some(catalog) = operation.background_catalog() {
            if !self.has_catalog_job(catalog) {
                let library_name = self
                    .recents
                    .iter()
                    .find(|entry| entry.path() == catalog)
                    .map(|entry| entry.name.clone())
                    .unwrap_or_else(|| catalog.display().to_string());
                let job = CatalogJob {
                    title: text,
                    catalog: catalog.clone(),
                    library_name,
                    protected_paths: operation.protected_paths(),
                };
                self.queued_catalog_jobs.push_back((job, operation));
                self.start_next_catalog_job();
            }
            return;
        }
        if self.work.is_some()
            || (self.catalog_job.is_some() && !operation.file_manager_operation())
        {
            return;
        }
        if let Some(reason) = self.file_mutation_conflict(&operation) {
            self.set_status(
                Tone::Bad,
                "Action blocked to protect library data".to_owned(),
                vec![reason],
            );
            return;
        }
        self.status = None;
        self.announcement = Some(text.english.to_owned());
        self.record_file_job = operation.record_file_job();
        self.work = Some(text);
        self.library_lifecycle = match &operation {
            Operation::DeleteLibrary(path) => Some(path.clone()),
            _ => None,
        };
        let alert = operation.error_alert();
        let transfer = match &operation {
            Operation::MoveInto(paths, ..) => {
                self.transfer_preview(paths.iter().map(PathBuf::as_path))
            }
            Operation::EditDisk(_, edit) => {
                self.transfer_preview(edit.transfer_source().into_iter())
            }
            Operation::BatchDiskEdit(_, _, edits, _) => {
                self.transfer_preview(edits.iter().filter_map(FileEdit::transfer_source))
            }
            _ => None,
        };
        self.file_transfer = transfer.clone();
        self.queue.submit(alert, Priority::VISIBLE, move |_| {
            block_on(operation.run(transfer.as_deref()))
        });
    }

    fn transfer_preview<'a>(
        &self,
        sources: impl Iterator<Item = &'a std::path::Path>,
    ) -> Option<Arc<FileTransfer>> {
        let mut transfer = FileTransfer::default();
        for path in sources {
            if transfer.preview.len() < 3 {
                let folder = self
                    .files
                    .directory
                    .as_ref()
                    .and_then(|dir| dir.entries.iter().find(|e| e.path == path))
                    .is_some_and(|entry| entry.directory);
                transfer.preview.push((path.to_owned(), folder));
            }
            transfer.count += 1;
        }
        (transfer.count > 0).then(|| Arc::new(transfer))
    }

    fn has_catalog_job(&self, path: &std::path::Path) -> bool {
        self.catalog_job
            .as_ref()
            .is_some_and(|job| job.catalog == path)
            || self
                .queued_catalog_jobs
                .iter()
                .any(|(job, _)| job.catalog == path)
    }

    fn file_mutation_conflict(&self, operation: &Operation) -> Option<String> {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        if matches!(operation, Operation::EmptySystemTrash)
            && (self.catalog_job.is_some() || !self.queued_catalog_jobs.is_empty())
        {
            return Some(
                "Wait for active library jobs to finish before emptying the system Trash."
                    .to_owned(),
            );
        }
        let mutated = operation.mutated_paths();
        if mutated.is_empty() {
            return None;
        }
        for job in self
            .catalog_job
            .iter()
            .chain(self.queued_catalog_jobs.iter().map(|(job, _)| job))
        {
            for protected in &job.protected_paths {
                for path in &mutated {
                    if paths_overlap(path, protected) {
                        return Some(format!(
                            "Wait for {} to finish before modifying {}.",
                            job.label(),
                            path.display()
                        ));
                    }
                }
            }
        }
        if let Some(open_library) = &self.library {
            let open_root = catalog_protected_root(&open_library.path);
            for path in &mutated {
                if paths_overlap(path, &open_root) {
                    return Some(format!(
                        "Close the active library before modifying {} in the File Manager.",
                        path.display()
                    ));
                }
            }
        }
        None
    }

    fn start_next_catalog_job(&mut self) {
        if self.catalog_job.is_none()
            && let Some((job, operation)) = self.queued_catalog_jobs.pop_front()
        {
            self.announcement = Some(job.label());
            self.catalog_job = Some(job);
            self.catalog_queue.submit((), Priority::VISIBLE, move |_| {
                block_on(operation.run(None))
            });
        }
    }

    fn can_schedule_conversion(&self, path: &std::path::Path) -> bool {
        self.file_manager_idle()
            && !self.closing
            && !self.has_catalog_job(path)
            && !self
                .pending_notes
                .keys()
                .any(|(catalog, _)| catalog == path)
    }

    fn receive_pick(&mut self, ctx: &Context) {
        let Some((id, _)) = &self.pending_pick else {
            return;
        };
        let Some(result) = self.host.files().take_answer(*id) else {
            return;
        };
        let Some((_, pick)) = self.pending_pick.take() else {
            return;
        };
        ctx.request_repaint();
        match result {
            Picked::Cancelled => {}
            Picked::Unavailable(message) | Picked::Failed(message) => self.failure(message),
            picked => match pick {
                Pick::Open => {
                    if let Some(path) = picked.first_path() {
                        self.submit(Operation::Open(path), Word::plain("Importing library…"));
                    }
                }
                Pick::OpenLibraryFolder => {
                    if let Some(folder) = picked.first_path() {
                        self.submit(
                            Operation::Open(folder.join(LIBRARY_CATALOG)),
                            Word::plain("Opening library…"),
                        );
                    }
                }
                Pick::CreateLocation => {
                    if let (Some(path), Some(draft)) =
                        (picked.first_path(), &mut self.library_draft)
                    {
                        draft.location = Some(path);
                        self.status = None;
                    }
                }
                Pick::ConversionLocation => {
                    if self.convert_library.is_some()
                        && let Some(path) = picked.first_path()
                    {
                        self.conversion_location = Some(path);
                    }
                }
                Pick::Add => self.import_files(picked.paths()),
                Pick::ImportEagleLibrary => {
                    if let (Some(source), Some(library)) = (picked.first_path(), &self.library) {
                        let catalog_path = library.path.clone();
                        let browse = self.browse.clone();
                        self.submit(
                            Operation::ImportEagle(
                                catalog_path,
                                source,
                                assetcraft::EagleImportOptions::default(),
                                browse,
                            ),
                            Word::plain("Importing from Eagle…"),
                        );
                    }
                }
                Pick::ImportEaglePack => {
                    if let (Some(pack_path), Some(library)) = (picked.first_path(), &self.library) {
                        if library.library.kind == LibraryKind::Linked {
                            self.pick(
                                Pick::ImportEaglePackExtractDir(pack_path),
                                PickRequest::folder("import-eagle-extract")
                                    .title("Choose folder to extract .eaglepack originals"),
                            );
                        } else {
                            let catalog_path = library.path.clone();
                            let browse = self.browse.clone();
                            self.submit(
                                Operation::ImportEagle(
                                    catalog_path,
                                    pack_path,
                                    assetcraft::EagleImportOptions::default(),
                                    browse,
                                ),
                                Word::plain("Importing from Eagle…"),
                            );
                        }
                    }
                }
                Pick::ImportEaglePackExtractDir(pack_path) => {
                    if let (Some(extract_dir), Some(library)) = (picked.first_path(), &self.library)
                    {
                        let catalog_path = library.path.clone();
                        let browse = self.browse.clone();
                        let options = assetcraft::EagleImportOptions {
                            extract_dir: Some(extract_dir),
                            ..assetcraft::EagleImportOptions::default()
                        };
                        self.submit(
                            Operation::ImportEagle(catalog_path, pack_path, options, browse),
                            Word::plain("Importing from Eagle…"),
                        );
                    }
                }
                Pick::RelinkFolder(source) => {
                    if let (Some(destination), Some(library)) = (picked.first_path(), &self.library)
                    {
                        self.submit(
                            Operation::CheckRelink(library.path.clone(), source, destination),
                            Word::plain("Verifying originals…"),
                        );
                    }
                }
                Pick::SearchByImage => {
                    if let Some(image_path) = picked.first_path() {
                        self.request_search_by_image(image_path);
                    }
                }
                Pick::ExportPalette {
                    content,
                    format_label,
                } => {
                    if let Some(path) = picked.first_path() {
                        match craft::atomic::atomic_write(&path, content.as_bytes()) {
                            Ok(()) => self.set_status(
                                Tone::Good,
                                format!("Exported {format_label} to {}", path.display()),
                                Vec::new(),
                            ),
                            Err(error) => {
                                self.failure(format!("Could not export palette: {error}"));
                            }
                        }
                    }
                }
                Pick::ImportSemanticModels => {
                    if let Some(dir) = picked.first_path()
                        && let Some(dialog) = self.semantic_download_dialog.as_mut()
                    {
                        dialog.start_offline_import(dir);
                    }
                }
                Pick::WatchFolder => {
                    if let Some(dir) = picked.first_path()
                        && let Some(dialog) = self.watch_folders_dialog.as_mut()
                    {
                        dialog.draft_folder = Some(dir);
                    }
                }
                Pick::ExtensionSourceDest => {
                    if let Some(dir) = picked.first_path()
                        && let Some(dialog) = self.extension_sources_dialog.as_mut()
                    {
                        dialog.linked_dest_dir = Some(dir);
                    }
                }
                Pick::SubtitleFile => {
                    if let Some(path) = picked.first_path() {
                        match self.viewer.load_subtitle(path) {
                            Ok(label) => {
                                self.announcement = Some(format!("Loaded subtitles: {label}"));
                            }
                            Err(error) => {
                                self.failure(format!("Could not load subtitles: {error}"));
                            }
                        }
                    }
                }
            },
        }
    }

    fn receive_work(&mut self) {
        while let Some(finished) = self.queue.try_recv() {
            self.receive_single_work(finished);
        }
    }

    fn receive_single_work(
        &mut self,
        finished: craft::host::queue::Finished<Option<&'static str>, Result<Update, Error>>,
    ) {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let transfer_completed = !matches!(&finished.result, Ok(Update::DirectoryRefreshed(_)));
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let transfer_had_failure = transfer_completed
            && self.file_transfer.is_some()
            && match &finished.result {
                Err(_) => true,
                Ok(Update::FilesMoved(_, _, failures, _)) => !failures.is_empty(),
                Ok(Update::DiskBatchEdited { failures, .. }) => !failures.is_empty(),
                _ => false,
            };
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let move_records = if transfer_completed {
            self.file_transfer
                .as_ref()
                .map(|transfer| {
                    std::mem::take(
                        &mut *transfer.recovery.lock().unwrap_or_else(|e| e.into_inner()),
                    )
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut job_title = None;
        if !matches!(&finished.result, Ok(Update::DirectoryRefreshed(_))) {
            if std::mem::take(&mut self.record_file_job) {
                job_title = self.work;
            }
            self.work = None;
            self.file_transfer = None;
            self.library_lifecycle = None;
        }
        let failed = finished.result.as_ref().err().map(ToString::to_string);
        self.apply_work(finished.result, finished.key, None);
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if !move_records.is_empty() || transfer_had_failure {
            // Release the worker locks. Only the user's acknowledgement retires these records.
            drop(move_records);
            use desktop_move_recovery as recovery;
            match recovery::registry().and_then(|dir| recovery::read(&dir)) {
                Ok(notice) => {
                    if notice.is_some() {
                        self.recovery_notice = notice;
                    }
                }
                Err(error) => {
                    self.alert = Some(Alert {
                        title: "Could not read move recovery records",
                        message: error.to_string(),
                    })
                }
            }
        }
        if let Some(title) = job_title {
            let status = if let Some(error) = failed {
                self.status.take();
                Status {
                    tone: Tone::Bad,
                    summary: "Job failed".to_owned(),
                    details: vec![error],
                }
            } else {
                self.status.take().unwrap_or_else(Self::completed_job)
            };
            self.record_job(title.english.to_owned(), status);
        }
    }

    fn completed_job() -> Status {
        Status {
            tone: Tone::Good,
            summary: "Completed".to_owned(),
            details: Vec::new(),
        }
    }

    fn record_job(&mut self, title: String, status: Status) {
        self.job_reports.insert(0, (title, status));
        self.job_reports.truncate(8);
    }

    fn receive_catalog_work(&mut self) {
        while let Some(finished) = self.catalog_queue.try_recv() {
            let Some(job) = self.catalog_job.take() else {
                return;
            };
            let previous = self.status.take();
            match finished.result {
                Ok(update) => self.apply_work(Ok(update), None, Some(&job.catalog)),
                Err(error) => {
                    self.set_status(Tone::Bad, "Job failed".to_owned(), vec![error.to_string()])
                }
            }
            let status = self.status.take().unwrap_or_else(Self::completed_job);
            self.status = previous;
            self.record_job(job.label(), status);
            self.start_next_catalog_job();
        }
    }

    fn apply_work(
        &mut self,
        result: Result<Update, Error>,
        alert: Option<&'static str>,
        background_catalog: Option<&std::path::Path>,
    ) {
        match result {
            Ok(Update::DirectoryRead(directory, position, reveal)) => {
                if let Some(position) = position {
                    self.files.directory_position = position;
                } else if self
                    .files
                    .directory_history
                    .get(self.files.directory_position)
                    != Some(&directory.path)
                {
                    self.files
                        .directory_history
                        .truncate(self.files.directory_position + 1);
                    self.files.directory_position = self.files.directory_history.len();
                    self.files.directory_history.push(directory.path.clone());
                }
                self.close_file_viewer();
                if self
                    .files
                    .directory
                    .as_ref()
                    .is_none_or(|old| old.path != directory.path)
                {
                    self.files.file_filter.clear();
                }
                self.files.directory_address = directory.path.display().to_string();
                self.files.editing_directory_address = false;
                self.announcement = Some(self.files.directory_address.clone());
                self.sidebar_selection = SidebarSelection::Location(directory.path.clone());
                self.files.replace_directory(directory);
                self.files.select_revealed_file(reveal.as_deref());
            }
            Ok(Update::DirectoryRefreshed(result)) => {
                self.refreshing_directory = false;
                if self.idle()
                    && self.browsing_files
                    && self.sidebar_selection != SidebarSelection::Trash
                {
                    match result {
                        Ok(directory)
                            if self.files.directory.as_ref().is_some_and(|old| {
                                old.path == directory.path && old.entries != directory.entries
                            }) =>
                        {
                            self.files.file_selection = Selection::default();
                            self.files.clear_context_menu();
                            self.files.replace_directory(directory);
                        }
                        Ok(_) => {}
                        Err(error) => {
                            self.files.file_selection = Selection::default();
                            self.files.clear_context_menu();
                            self.set_status(
                                Tone::Bad,
                                "Folder could not be refreshed".to_owned(),
                                vec![error.to_string()],
                            );
                        }
                    }
                } else if !self.idle() {
                    self.directory_watch.mark_changed();
                }
            }
            Ok(Update::UpgradeRequired(path)) => self.upgrade = Some(path),
            Ok(Update::FileOpened) => {}
            Ok(Update::ManagedAssetOpened(folder)) => {
                const MAX_OPENED_BUNDLES: usize = 16;
                if self.opened_bundles.len() >= MAX_OPENED_BUNDLES {
                    self.opened_bundles.remove(0);
                }
                self.opened_bundles.push(folder);
            }
            Ok(Update::ManagedResourcesRead(resources)) => self.managed_resources = Some(resources),
            Ok(Update::TrashRead(result)) => {
                self.announcement = Some(match &result {
                    Ok(listing) if listing.warnings.is_empty() => {
                        format!("Trash items: {}", listing.entries.len())
                    }
                    Ok(_) => "Some Trash folders could not be read".to_owned(),
                    Err(_) => "Could not read the system Trash".to_owned(),
                });
                self.files.replace_trash_listing(result);
            }
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Ok(Update::SystemTrashEmptied(action, listing)) => {
                let mut details: Vec<_> = action
                    .err()
                    .map(|error| error.to_string())
                    .into_iter()
                    .collect();
                match &listing {
                    Ok(listing) if !listing.entries.is_empty() => {
                        details.push(format!(
                            "Items still in the system Trash: {}",
                            listing.entries.len()
                        ));
                    }
                    Err(error) => details.push(format!("Could not refresh system Trash: {error}")),
                    Ok(_) => {}
                }
                if let Ok(listing) = &listing
                    && !listing.warnings.is_empty()
                {
                    details.push("Some Trash folders could not be checked".to_owned());
                }
                self.files.replace_trash_listing(listing);
                if details.is_empty() {
                    self.announcement = Some("System Trash emptied".to_owned());
                } else {
                    self.set_status(
                        Tone::Warn,
                        "Could not verify an empty system Trash".to_owned(),
                        details,
                    );
                }
            }
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Ok(Update::TrashRestored(action, listing)) => {
                self.files.replace_trash_listing(listing);
                match action {
                    Ok(None) => self.announcement = Some("Item restored".to_owned()),
                    Ok(Some(error)) => self.set_status(
                        Tone::Warn,
                        "Item restored, but its Trash metadata could not be removed".to_owned(),
                        vec![error.to_string()],
                    ),
                    Err(error) => self.set_status(
                        Tone::Warn,
                        "Could not restore item".to_owned(),
                        vec![error.to_string()],
                    ),
                }
            }
            Ok(Update::FilesMoved(moved, directory, mut details, undo_entry)) => {
                if let Some(entry) = undo_entry {
                    self.file_undo.push(entry);
                }
                self.files.file_selection = Selection::default();
                match directory {
                    Ok(directory) => self.files.replace_directory(directory),
                    Err(error) => details.push(format!("Could not refresh folder: {error}")),
                }
                let summary = format!("Files moved: {moved}");
                if details.is_empty() {
                    self.announcement = Some(summary);
                } else {
                    self.set_status(Tone::Warn, summary, details);
                }
            }
            Ok(Update::DiskBatchEdited {
                summary,
                succeeded,
                moved,
                directory,
                mut failures,
                undo_entry,
            }) => {
                if moved {
                    self.clipboard.clear_cut_state();
                }
                if let Some(entry) = undo_entry {
                    self.file_undo.push(entry);
                }
                self.files.file_selection = Selection::default();
                match directory {
                    Ok(directory) => {
                        if self
                            .files
                            .directory
                            .as_ref()
                            .is_none_or(|current| current.path == directory.path)
                        {
                            self.files.replace_directory(directory);
                        }
                    }
                    Err(error) => failures.push(format!("Could not refresh folder: {error}")),
                }
                let message = format!("{summary}: {succeeded}");
                if failures.is_empty() {
                    self.announcement = Some(message);
                } else {
                    self.set_status(Tone::Warn, message, failures);
                }
            }
            Ok(Update::DiskEdited(moved, directory, warning, undo_entry)) => {
                if moved {
                    self.clipboard.clear_cut_state();
                }
                if let Some(entry) = undo_entry {
                    self.file_undo.push(entry);
                }
                self.files.file_selection = Selection::default();
                match directory {
                    Ok(directory) => {
                        if self
                            .files
                            .directory
                            .as_ref()
                            .is_none_or(|current| current.path == directory.path)
                        {
                            self.files.replace_directory(directory);
                        } else if moved
                            && let Some(current) =
                                self.files.directory.as_ref().map(|dir| dir.path.clone())
                        {
                            self.read_directory(current, Some(self.files.directory_position));
                        }
                        if let Some(detail) = warning {
                            self.set_status(Tone::Warn, "Folder updated".to_owned(), vec![detail]);
                        } else {
                            self.announcement =
                                Some(Word::plain("Folder updated").english.to_owned());
                        }
                    }
                    Err(error) => self.set_status(
                        Tone::Warn,
                        "Change saved, but the folder could not be refreshed".to_owned(),
                        warning.into_iter().chain(Some(error.to_string())).collect(),
                    ),
                }
            }
            Ok(Update::LibraryAssetsCopiedToClipboard {
                catalog,
                library_kind,
                assets,
                cut_from_category,
                os_paths,
                staged_managed,
            }) => {
                let count = assets.len();
                let verb = if cut_from_category.is_some() {
                    "Cut"
                } else {
                    "Copied"
                };
                self.clipboard.set_library(
                    desktop_clipboard::LibraryClipboardPayload {
                        catalog,
                        library_kind,
                        assets,
                        cut_from_category,
                        os_paths,
                        staged_managed,
                    },
                    &desktop_clipboard::SystemOsClipboard,
                );
                self.announcement = Some(if count == 1 {
                    format!("{verb} 1 asset")
                } else {
                    format!("{verb} {count} assets")
                });
            }
            Ok(Update::LibraryAssetsExportedToFolder {
                copied,
                directory,
                mut failures,
            }) => {
                match directory {
                    Ok(directory) => {
                        if self
                            .files
                            .directory
                            .as_ref()
                            .is_none_or(|current| current.path == directory.path)
                        {
                            self.files.replace_directory(directory);
                        }
                    }
                    Err(error) => failures.push(format!("Could not refresh folder: {error}")),
                }
                let summary = if copied == 1 {
                    "Pasted 1 asset".to_owned()
                } else {
                    format!("Pasted {copied} assets")
                };
                if failures.is_empty() {
                    self.announcement = Some(summary);
                } else {
                    self.set_status(Tone::Warn, summary, failures);
                }
            }
            Ok(Update::ClipboardImageSavedToFolder { path, directory }) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("clipboard.png")
                    .to_owned();
                match directory {
                    Ok(directory) => {
                        if self
                            .files
                            .directory
                            .as_ref()
                            .is_none_or(|current| current.path == directory.path)
                        {
                            self.files.replace_directory(directory);
                        }
                        self.announcement = Some(format!("Saved clipboard image as {name}"));
                    }
                    Err(error) => self.set_status(
                        Tone::Warn,
                        format!("Saved clipboard image as {name}, but folder refresh failed"),
                        vec![error.to_string()],
                    ),
                }
            }
            Ok(Update::LibraryStepsApplied {
                label,
                history_entry,
                is_undo,
                categories,
                result,
            }) => {
                if let Some(entry) = history_entry {
                    match is_undo {
                        Some(true) => self.library_undo.push_redo(entry),
                        Some(false) => self.library_undo.push_undo_without_clearing_redo(entry),
                        None => self.library_undo.push(entry),
                    }
                }
                if let Some(categories) = categories {
                    self.categories = categories;
                }
                match result {
                    Ok((rows, organization, mode)) => {
                        self.organization = organization;
                        self.displayed_search_mode = mode;
                        self.notes_draft = None;
                        self.source_url_draft = None;
                        self.replace_rows(rows);
                        self.announcement = Some(label);
                    }
                    Err(error) => self.set_status(
                        Tone::Warn,
                        format!("{label}, but the library view could not be refreshed"),
                        vec![error.to_string()],
                    ),
                }
            }
            Ok(Update::FileHistoryApplied {
                entry,
                is_undo,
                result,
                directory,
            }) => {
                if let Ok(directory) = directory
                    && self
                        .files
                        .directory
                        .as_ref()
                        .is_none_or(|current| current.path == directory.path)
                {
                    self.files.replace_directory(directory);
                }
                match result {
                    Ok(()) => {
                        let label = entry.label.clone();
                        if is_undo {
                            self.file_undo.push_redo(entry);
                            self.announcement = Some(format!("Undid {label}"));
                        } else {
                            self.file_undo.push_undo_without_clearing_redo(entry);
                            self.announcement = Some(format!("Redid {label}"));
                        }
                    }
                    Err(error) => {
                        let verb = if is_undo { "undo" } else { "redo" };
                        let label = entry.label.clone();
                        // Keep entry on its original stack so the user can retry after resolving conflict.
                        if is_undo {
                            self.file_undo.push_undo_without_clearing_redo(entry);
                        } else {
                            self.file_undo.push_redo(entry);
                        }
                        self.set_status(
                            Tone::Warn,
                            format!("Could not {verb} {label}"),
                            vec![error.to_string()],
                        );
                    }
                }
            }
            Ok(Update::ManagedPreviewReady(id, folder, path, reveal)) => {
                if reveal {
                    self.revealed_bundle = Some(folder);
                    self.reveal_file(path);
                } else if !self.browsing_files
                    && let Some(&at) = self.positions.get(&id)
                {
                    self.show_asset(at, path);
                    self.viewer.retain_working_bundle(folder);
                }
            }
            Ok(Update::FileInspected(path, index, format)) => {
                if let Some(entry) = self
                    .files
                    .directory
                    .as_ref()
                    .and_then(|directory| directory.entries.get(index))
                    .filter(|entry| entry.path == path)
                {
                    self.files.file_selection = Selection::single(index);
                    self.files.open_file = Some(index);
                    self.viewer
                        .open(entry.path.clone(), &entry.name, format, None);
                    self.announcement = Some(entry.name.clone());
                }
            }
            Ok(Update::Opened(
                library,
                rows,
                categories,
                organization,
                mut warnings,
                needs_reload,
                recents,
            )) => {
                match recents {
                    Ok(recents) => self.recents = recents,
                    Err(error) => {
                        warnings.push(format!("Could not save libraries: {error}"));
                        self.recents.retain(|entry| entry.path() != library.path);
                        self.recents.push(RecentLibrary::from_catalog(
                            library.path.clone(),
                            &library.library,
                        ));
                        self.recents.sort_by_cached_key(|entry| {
                            (entry.name.to_lowercase(), entry.path().to_path_buf())
                        });
                    }
                }
                let keep_file_workspace = background_catalog.is_some() && self.browsing_files;
                if let Some(source) = background_catalog {
                    if matches!(&self.sidebar_selection, SidebarSelection::Library(path) if path == source)
                    {
                        self.sidebar_selection = SidebarSelection::Library(library.path.clone());
                    }
                    if self.library.as_ref().is_none_or(|open| open.path != source) {
                        let tone = if warnings.is_empty() {
                            Tone::Good
                        } else {
                            Tone::Warn
                        };
                        self.set_status(tone, "Library converted".to_owned(), warnings);
                        return;
                    }
                }
                if !keep_file_workspace {
                    self.browsing_files = false;
                    if background_catalog.is_none() || !self.library_list_open {
                        self.sidebar_selection = SidebarSelection::View(AssetView::All);
                    }
                    self.files.open_file = None;
                    self.files.clear_context_menu();
                    self.previews.clear();
                    self.viewer.close();
                }
                if background_catalog.is_none() {
                    self.library_list_open = false;
                }
                self.library_view_revision += 1;
                let opened_path = library.path.clone();
                let opened_name = library.library.name.clone();
                if let Some(ipc) = &self.ipc {
                    ipc.set_active_library(
                        library.library.id,
                        library.library.name.clone(),
                        library.library.kind,
                        library.path.clone(),
                    );
                }
                self.library = Some(library);
                self.reset_library_state();
                self.last_reconcile_at = Instant::now();
                self.background_jobs.enqueue_library_defaults(
                    opened_path,
                    opened_name,
                    self.auto_ocr,
                );
                self.library_needs_reload = needs_reload;
                self.restore_grid_focus = false;
                self.categories = categories;
                self.organization = organization;
                self.replace_rows(rows);
                if background_catalog.is_some() {
                    self.set_status(Tone::Good, "Library converted".to_owned(), Vec::new());
                } else {
                    self.announcement = Some(Word::plain("Library imported").english.to_owned());
                }
                if !warnings.is_empty() {
                    self.set_status(
                        Tone::Warn,
                        "Library opened with warnings".to_owned(),
                        warnings,
                    );
                }
            }
            Ok(Update::Found {
                browse,
                rows,
                categories,
                organization,
                search_mode,
                preserve_workspace,
            }) => {
                self.similar_label = None;
                self.similar_scores.clear();
                self.similar_thumb_raw = None;
                self.similar_thumb = None;
                self.displayed_search_mode = search_mode;
                if !preserve_workspace {
                    if self.browsing_files || self.browse.view != browse.view {
                        self.library_view_revision += 1;
                    }
                    self.browsing_files = false;
                    self.sidebar_selection = SidebarSelection::View(browse.view.clone());
                }
                self.categories = categories;
                self.organization = organization;
                if !preserve_workspace && self.browse.view != browse.view {
                    self.query.clone_from(&browse.query);
                    if let Some(id) = browse.category() {
                        self.open_category_ancestors(id);
                    }
                    if self.viewer.asset().is_some() {
                        self.viewer.close();
                        self.restore_grid_focus = true;
                    }
                }
                self.browse = browse;
                self.replace_rows(rows);
                if !preserve_workspace {
                    self.announcement = Some(format!("{} results", self.rows.len()));
                }
            }
            Ok(Update::SimilarFound {
                label,
                thumb,
                scores,
                rows,
                categories,
                organization,
            }) => {
                self.browsing_files = false;
                self.categories = categories;
                self.organization = organization;
                self.similar_label = Some(label.clone());
                self.similar_scores = scores;
                self.similar_thumb_raw = thumb;
                self.similar_thumb = None;
                self.replace_rows(rows);
                self.announcement = Some(format!(
                    "{} visually similar results to {label}",
                    self.rows.len()
                ));
            }
            Ok(Update::CategoryCreated(id, parent, categories)) => {
                self.categories = categories;
                self.category_draft = None;
                if let Some(parent) = parent {
                    self.open_categories.set(&parent, true);
                }
                self.library_view_revision += 1;
                self.browse = Browse {
                    view: AssetView::Category(id),
                    query: String::new(),
                    hide_subcategories: false,
                    ..self.browse.clone()
                };
                self.sidebar_selection = SidebarSelection::View(self.browse.view.clone());
                self.query.clear();
                self.replace_rows(Vec::new());
                self.announcement = Some("Category created".to_owned());
            }
            Ok(Update::CategoryMoved(categories, rows)) => {
                self.categories = categories;
                self.library_view_revision += 1;
                match rows {
                    Ok((rows, organization, search_mode)) => {
                        self.similar_label = None;
                        self.similar_scores.clear();
                        self.similar_thumb_raw = None;
                        self.similar_thumb = None;
                        self.displayed_search_mode = search_mode;
                        self.organization = organization;
                        self.replace_rows(rows);
                        self.announcement = Some("Category moved".to_owned());
                    }
                    Err(error) => self.set_status(
                        Tone::Warn,
                        "Category moved".to_owned(),
                        vec![error.to_string()],
                    ),
                }
            }
            Ok(Update::CategoryAppearanceChanged(id, appearance)) => {
                if let Some(category) = self
                    .categories
                    .iter_mut()
                    .find(|category| category.id == id)
                {
                    category.appearance = appearance;
                }
                self.announcement = Some("Category appearance saved".to_owned());
            }
            Ok(Update::LibraryAppearanceChanged(path, library, recents)) => {
                for entry in &mut self.recents {
                    if entry.path() == path {
                        entry.appearance = library.appearance.clone();
                    }
                }
                if let Some(open) = &mut self.library
                    && open.path == path
                {
                    open.library = library;
                }
                self.announcement = Some("Library appearance saved".to_owned());
                self.receive_recents(recents);
            }
            Ok(Update::LibraryForgotten(path, deleted, recents)) => {
                if !deleted && recents.is_err() {
                    self.receive_recents(recents);
                    return;
                }
                if deleted {
                    self.pending_notes
                        .retain(|(catalog, _), _| catalog != &path);
                }
                if self.library.as_ref().is_some_and(|open| open.path == path) {
                    self.library = None;
                    if let Some(ipc) = &self.ipc {
                        ipc.clear_active_library();
                    }
                    self.rows.clear();
                    self.positions.clear();
                    self.asset_grid = AssetGrid::default();
                    self.categories.clear();
                    self.organization = Organization::default();
                    self.reset_library_state();
                    self.previews.clear();
                    self.viewer.close();
                    self.files.open_file = None;
                    self.browsing_files = true;
                    self.library_list_open = true;
                    self.sidebar_selection = self
                        .files
                        .directory
                        .as_ref()
                        .map_or(SidebarSelection::None, |dir| {
                            SidebarSelection::Location(dir.path.clone())
                        });
                    self.status = None;
                } else if self.sidebar_selection == SidebarSelection::Library(path.clone()) {
                    self.sidebar_selection = SidebarSelection::None;
                }
                self.recents.retain(|entry| entry.path() != path);
                self.announcement = Some(if deleted {
                    "Library moved to system trash".to_owned()
                } else {
                    "Library removed".to_owned()
                });
                self.receive_recents(recents);
            }
            Ok(Update::MissingLibrariesForgotten(recents)) => {
                self.receive_recents(recents);
                if let SidebarSelection::Library(path) = &self.sidebar_selection
                    && !self.recents.iter().any(|entry| entry.path() == path)
                {
                    self.sidebar_selection = SidebarSelection::None;
                }
            }
            Ok(Update::TagCreated(_created, organization)) => {
                self.organization = organization;
                self.tag_editor_draft = None;
                self.announcement = Some("Tag created".to_owned());
            }
            Ok(Update::TagsUpdated(organization, message)) => {
                self.organization = organization;
                self.tag_editor_draft = None;
                self.announcement = Some(message.to_owned());
            }
            Ok(Update::CommentChanged(asset, retry, result)) => {
                let message = match &result {
                    Ok(CommentChange::Deleted(_)) => "Comment deleted",
                    Ok(CommentChange::Upsert(_)) if retry.is_some() => "Comment moved",
                    Ok(CommentChange::Upsert(_)) => "Comment saved",
                    Err(_) => {
                        self.closing = false;
                        "Could not apply comment change"
                    }
                };
                self.announcement = Some(Word::plain(message).english.to_owned());
                self.viewer.comment_changed(asset, retry, result);
            }
            Ok(Update::NoteSaved(path, id, text, result)) => {
                let key = (path, id);
                match result {
                    Ok(()) => {
                        if self
                            .pending_notes
                            .get(&key)
                            .is_some_and(|note| note.text == text)
                        {
                            self.pending_notes.remove(&key);
                        }
                        if self
                            .library
                            .as_ref()
                            .is_some_and(|library| library.path == key.0)
                        {
                            let entry = self.organization.assets.entry(id).or_default();
                            if entry.notes != text {
                                let previous = entry.notes.clone();
                                entry.notes = text.clone();
                                self.library_undo.push(desktop_undo::LibraryUndoEntry {
                                    label: "Edit notes".to_owned(),
                                    undo: vec![desktop_undo::LibraryCatalogStep::EditMetadata {
                                        assets: vec![id],
                                        edit: MetadataEdit::Notes(previous),
                                    }],
                                    redo: vec![desktop_undo::LibraryCatalogStep::EditMetadata {
                                        assets: vec![id],
                                        edit: MetadataEdit::Notes(text),
                                    }],
                                });
                            }
                        }
                    }
                    Err(error) => {
                        if let Some(note) = self
                            .pending_notes
                            .get_mut(&key)
                            .filter(|note| note.text == text)
                        {
                            note.retries = note.retries.saturating_add(1);
                            note.due = Instant::now() + Duration::from_secs(2);
                        }
                        if self.closing {
                            self.closing = false;
                            self.close_note_dialog = true;
                        }
                        self.failure(format!("Could not save note: {error}"));
                    }
                }
            }
            Ok(Update::CategoryDeleted(categories, browse, rows, organization)) => {
                self.categories = categories;
                self.query.clone_from(&browse.query);
                if self.browse.view != browse.view {
                    self.library_view_revision += 1;
                }
                self.browse = browse;
                self.sidebar_selection = SidebarSelection::View(self.browse.view.clone());
                self.organization = organization;
                self.replace_rows(rows);
                self.announcement = Some("Category deleted".to_owned());
            }
            Ok(Update::SmartFolderSaved(folder, organization, view_update)) => {
                self.organization = organization;
                self.smart_folder_draft = None;
                if let Some((browse, rows)) = view_update {
                    self.browse = browse;
                    self.replace_rows(rows);
                }
                self.announcement = Some(format!("Saved smart folder \"{}\"", folder.name));
            }
            Ok(Update::SmartFolderDeleted(browse, rows, organization)) => {
                self.delete_smart_folder = None;
                self.duplicates = None;
                self.query.clone_from(&browse.query);
                if self.browse.view != browse.view {
                    self.library_view_revision += 1;
                }
                self.browse = browse;
                self.sidebar_selection = SidebarSelection::View(self.browse.view.clone());
                self.organization = organization;
                self.replace_rows(rows);
                self.announcement = Some("Smart folder deleted".to_owned());
            }
            Ok(Update::DuplicatesFound(path, kind, groups)) => {
                if let Some(state) = &mut self.duplicates
                    && state.catalog == path
                {
                    state.kind = kind;
                    state.kept.clear();
                    for (idx, group) in groups.iter().enumerate() {
                        if let Some(first) = group.assets.first() {
                            state.kept.insert(idx, first.id);
                        }
                    }
                    state.groups = groups;
                    state.loading = false;
                }
            }
            Ok(Update::DuplicatesMerged(catalog_path, merged_count, trashed, rows)) => {
                let matches_open = self
                    .library
                    .as_ref()
                    .is_some_and(|open| open.path == catalog_path);
                let summary = if trashed {
                    format!(
                        "Merged metadata from {merged_count} duplicate(s) and moved them to trash"
                    )
                } else {
                    format!("Merged metadata from {merged_count} duplicate(s)")
                };
                if matches_open {
                    match rows {
                        Ok((rows, organization)) => {
                            self.similar_label = None;
                            self.similar_scores.clear();
                            self.similar_thumb_raw = None;
                            self.similar_thumb = None;
                            self.organization = organization;
                            self.replace_rows(rows);
                            self.set_status(Tone::Good, summary, Vec::new());
                        }
                        Err(error) => self.set_status(
                            Tone::Warn,
                            "Merged metadata, could not refresh view".to_owned(),
                            vec![error.to_string()],
                        ),
                    }
                } else {
                    self.set_status(Tone::Good, summary, Vec::new());
                }
                if let Some(state) = &mut self.duplicates
                    && state.catalog == catalog_path
                {
                    state.loading = true;
                    let catalog = state.catalog.clone();
                    let kind = state.kind;
                    self.submit(
                        Operation::FindDuplicates(catalog, kind),
                        Word::plain("Scanning duplicates…"),
                    );
                }
            }
            Ok(Update::WatchFolders(path, watches, notice)) => {
                if let Some(library) = self.library.as_mut()
                    && library.path == path
                {
                    library.watch_folders = watches.clone();
                }
                if let Some(dialog) = self.watch_folders_dialog.as_mut()
                    && dialog.catalog_path == path
                {
                    dialog.watches = watches;
                    dialog.loading = false;
                    if let Some(msg) = notice.clone() {
                        dialog.status = Some(msg);
                    }
                }
                if let Some(msg) = notice {
                    self.set_status(Tone::Good, msg, Vec::new());
                }
            }
            Ok(Update::WatchScanned(path, watches, imported, indexed, errors)) => {
                if let Some(library) = self.library.as_mut()
                    && library.path == path
                {
                    library.watch_folders = watches.clone();
                    if imported > 0 {
                        self.pending_background_refresh = true;
                    }
                }
                let summary = if imported > 0 {
                    format!("Imported {imported} new asset(s) ({indexed} indexed)")
                } else {
                    "Watched folders are up to date".to_owned()
                };
                if let Some(dialog) = self.watch_folders_dialog.as_mut()
                    && dialog.catalog_path == path
                {
                    dialog.watches = watches;
                    dialog.loading = false;
                    dialog.status = Some(summary.clone());
                }
                let tone = if errors.is_empty() {
                    Tone::Good
                } else {
                    Tone::Warn
                };
                self.set_status(tone, summary, errors);
            }
            Ok(Update::ExtensionActionFinished {
                catalog,
                report,
                rows,
                categories,
                organization,
                search_mode,
            }) => {
                if let Some(lib) = self.library.as_ref()
                    && lib.path == catalog
                {
                    let lib_path = lib.path.clone();
                    let lib_name = lib.library.name.clone();
                    if !report.updated_asset_ids.is_empty() {
                        if let Some((draft_id, draft_text)) = &self.notes_draft
                            && report.updated_asset_ids.contains(draft_id)
                        {
                            let saved = self
                                .organization
                                .assets
                                .get(draft_id)
                                .map(|d| d.notes.as_str())
                                .unwrap_or("");
                            if draft_text == saved {
                                self.notes_draft = None;
                            }
                        }
                        if let Some((draft_id, draft_url)) = &self.source_url_draft
                            && report.updated_asset_ids.contains(draft_id)
                        {
                            let saved = self
                                .organization
                                .assets
                                .get(draft_id)
                                .map(|d| d.source_url.as_str())
                                .unwrap_or("");
                            if draft_url == saved {
                                self.source_url_draft = None;
                            }
                        }
                        if let Some((draft_id, draft_lic)) = &self.license_draft
                            && report.updated_asset_ids.contains(draft_id)
                        {
                            let saved = self.organization.assets.get(draft_id).map(|d| &d.license);
                            if saved.is_some_and(|s| {
                                let prev = LicenseDraft::from_license(s);
                                draft_lic.preset == prev.preset
                                    && draft_lic.custom_license == prev.custom_license
                                    && draft_lic.license_url == prev.license_url
                                    && draft_lic.author_credit == prev.author_credit
                                    && draft_lic.rights_notes == prev.rights_notes
                                    && draft_lic.commercial_use == prev.commercial_use
                            }) {
                                self.license_draft = None;
                            }
                        }
                    }
                    self.displayed_search_mode = search_mode;
                    self.categories = categories;
                    self.organization = organization;
                    self.replace_rows(rows);
                    if !report.imported_asset_ids.is_empty() {
                        self.background_jobs.enqueue_library_defaults(
                            lib_path,
                            lib_name,
                            self.auto_ocr,
                        );
                    }
                }
                let msg = if !report.message.trim().is_empty() {
                    report.message
                } else {
                    format!(
                        "Extension finished ({} imported, {} updated)",
                        report.imported_asset_ids.len(),
                        report.updated_asset_ids.len()
                    )
                };
                let tone = if report.rejected_files.is_empty() {
                    Tone::Good
                } else {
                    Tone::Warn
                };
                self.set_status(tone, msg, report.rejected_files);
            }
            Ok(Update::ExtensionSourceSearched {
                extension_id,
                source_id,
                generation,
                result,
            }) => {
                if let Some(dialog) = self.extension_sources_dialog.as_mut()
                    && dialog.generation == generation
                    && dialog.active_source_key.as_ref() == Some(&(extension_id, source_id))
                {
                    let count = result.items.len();
                    dialog.items = result.items;
                    dialog.status = Some(format!("Found {count} item(s)"));
                }
            }
            Ok(Update::ExtensionSourceImported {
                catalog,
                report,
                rows,
                categories,
                organization,
                search_mode,
            }) => {
                if let Some(lib) = self.library.as_ref()
                    && lib.path == catalog
                {
                    let lib_path = lib.path.clone();
                    let lib_name = lib.library.name.clone();
                    self.displayed_search_mode = search_mode;
                    self.categories = categories;
                    self.organization = organization;
                    self.replace_rows(rows);
                    if !report.imported_asset_ids.is_empty() {
                        self.background_jobs.enqueue_library_defaults(
                            lib_path,
                            lib_name,
                            self.auto_ocr,
                        );
                    }
                }
                let msg = if !report.message.trim().is_empty() {
                    report.message
                } else {
                    format!(
                        "Imported {} asset(s) from source",
                        report.imported_asset_ids.len()
                    )
                };
                if let Some(dialog) = self.extension_sources_dialog.as_mut() {
                    dialog.status = Some(msg.clone());
                }
                let tone = if report.rejected_files.is_empty() {
                    Tone::Good
                } else {
                    Tone::Warn
                };
                self.set_status(tone, msg, report.rejected_files);
            }
            Ok(Update::ExtensionSourceAuthStarted {
                extension_id,
                source_id,
                generation,
                start,
            }) => {
                if let Some(dialog) = self.extension_sources_dialog.as_mut()
                    && dialog.generation == generation
                    && dialog.active_source_key.as_ref() == Some(&(extension_id, source_id))
                {
                    dialog.auth_start = Some(start);
                }
            }
            Ok(Update::ExtensionSourceAuthCompleted {
                extension_id,
                source_id,
                generation,
                status,
            }) => {
                if let Some(dialog) = self.extension_sources_dialog.as_mut()
                    && dialog.generation == generation
                    && dialog.active_source_key.as_ref() == Some(&(extension_id, source_id))
                {
                    dialog.status = status.message.clone().or_else(|| {
                        Some(if status.authenticated {
                            "Signed in successfully".to_owned()
                        } else {
                            "Sign-in did not complete".to_owned()
                        })
                    });
                    dialog.auth_status = Some(status);
                    dialog.auth_start = None;
                    dialog.auth_code_input.clear();
                }
            }
            Ok(Update::ExportedAssets(copied, dest_dir)) => {
                if copied > 0 {
                    self.set_status(
                        Tone::Good,
                        format!("Copied {copied} asset(s) to {}", dest_dir.display()),
                        Vec::new(),
                    );
                } else {
                    self.set_status(
                        Tone::Warn,
                        "No available assets could be copied".to_owned(),
                        Vec::new(),
                    );
                }
            }
            Ok(Update::Edited(message, rows)) => match rows {
                Ok((rows, organization, search_mode)) => {
                    let has_new_tags = organization
                        .tags
                        .keys()
                        .any(|tag| !self.organization.tags.contains_key(tag));
                    self.similar_label = None;
                    self.similar_scores.clear();
                    self.similar_thumb_raw = None;
                    self.similar_thumb = None;
                    self.displayed_search_mode = search_mode;
                    self.organization = organization;
                    self.replace_rows(rows);
                    self.announcement = Some(message.to_owned());
                    if has_new_tags && let Some(library) = &self.library {
                        self.background_jobs
                            .shared_semantic_engine()
                            .invalidate_vocab_cache();
                        self.background_jobs.enqueue_tag_vocabulary(
                            library.path.clone(),
                            library.library.name.clone(),
                        );
                    }
                }
                Err(error) => {
                    self.set_status(Tone::Warn, message.to_owned(), vec![error.to_string()])
                }
            },
            Ok(Update::TrashEmptied(outcome, rows)) => {
                let mut details: Vec<_> = outcome
                    .failures
                    .into_iter()
                    .map(|(path, error)| format!("{}: {error}", path.display()))
                    .collect();
                match rows {
                    Ok((rows, organization)) => {
                        self.organization = organization;
                        self.replace_rows(rows);
                    }
                    Err(error) => details.push(format!("Could not refresh trash: {error}")),
                }
                let tone = if details.is_empty() {
                    Tone::Good
                } else {
                    Tone::Warn
                };
                self.set_status(
                    tone,
                    format!("Removed {} items from the library trash", outcome.removed),
                    details,
                );
            }
            Ok(Update::Added(outcomes, rows, warnings)) => {
                self.report_import(outcomes, rows, warnings)
            }
            Ok(Update::EagleImported(report, categories, rows)) => {
                self.report_eagle_import(report, categories, rows)
            }
            Ok(Update::RelinkReview(review)) => {
                self.announcement = Some("Some originals could not be verified".to_owned());
                self.relink_review = Some(review);
            }
            Ok(Update::Relinked(count, rows)) => {
                let message = format!("Relinked {count} originals");
                match rows {
                    Ok((rows, organization)) => {
                        if self.viewer.asset().is_some() {
                            self.viewer.close();
                            self.restore_grid_focus = true;
                        }
                        self.organization = organization;
                        self.replace_rows(rows);
                        self.set_status(Tone::Good, message, Vec::new());
                    }
                    Err(error) => self.set_status(
                        Tone::Warn,
                        format!("{message}, but the library could not be refreshed"),
                        vec![error.to_string()],
                    ),
                }
            }
            Err(error) => {
                if alert == Some("Could not create library") && self.library_draft.is_some() {
                    self.set_status(
                        Tone::Warn,
                        "Could not create library".into(),
                        vec![error.to_string()],
                    );
                } else if let Some(title) = alert {
                    self.alert = Some(Alert {
                        title,
                        message: error.to_string(),
                    });
                } else {
                    self.failure(error.to_string());
                }
            }
        }
    }

    fn receive_recents(
        &mut self,
        recents: Result<Vec<RecentLibrary>, craft::settings::SettingsError>,
    ) {
        match recents {
            Ok(recents) => self.recents = recents,
            Err(warning) => self.set_status(
                Tone::Warn,
                "Could not save libraries".to_owned(),
                vec![warning.to_string()],
            ),
        }
    }

    fn set_status(&mut self, tone: Tone, summary: String, details: Vec<String>) {
        self.announcement = Some(summary.clone());
        let status = Status {
            tone,
            summary,
            details,
        };
        self.pending_toasts.push(status.clone());
        self.status = Some(status);
    }

    fn failure(&mut self, message: String) {
        self.set_status(Tone::Bad, message, Vec::new());
    }

    fn report_import(
        &mut self,
        outcomes: Vec<Added>,
        rows: Result<(Vec<Row>, Organization), Error>,
        warnings: Vec<String>,
    ) {
        let mut imported = 0;
        let mut existing = 0;
        let mut details = Vec::new();
        for outcome in outcomes {
            match outcome {
                Added::Imported(_) => imported += 1,
                Added::Existing(_) => existing += 1,
                Added::Rejected { path, error } => {
                    details.push(format!("{}: {error}", path.display()))
                }
            }
        }
        let rejected = details.len();
        details.extend(warnings);
        match rows {
            Ok((rows, organization)) => {
                self.organization = organization;
                self.replace_rows(rows);
            }
            Err(error) => details.push(format!("Could not refresh the list: {error}")),
        }
        if imported > 0
            && let Some(library) = &self.library
        {
            self.background_jobs.enqueue_library_defaults(
                library.path.clone(),
                library.library.name.clone(),
                self.auto_ocr,
            );
        }
        let tone = if details.is_empty() {
            Tone::Good
        } else {
            Tone::Warn
        };
        self.set_status(
            tone,
            format!("Added {imported} · Already present {existing} · Rejected {rejected}"),
            details,
        );
    }

    fn report_eagle_import(
        &mut self,
        report: assetcraft::EagleImportReport,
        categories: Result<Vec<Category>, Error>,
        rows: Result<(Vec<Row>, Organization), Error>,
    ) {
        let mut details = Vec::new();
        for rejected in &report.rejected {
            details.push(format!("{}: {}", rejected.path.display(), rejected.reason));
        }
        details.extend(report.warnings.iter().cloned());
        match categories {
            Ok(categories) => self.categories = categories,
            Err(error) => details.push(format!("Could not refresh categories: {error}")),
        }
        match rows {
            Ok((rows, organization)) => {
                self.organization = organization;
                self.replace_rows(rows);
            }
            Err(error) => details.push(format!("Could not refresh the list: {error}")),
        }
        if report.imported > 0
            && let Some(library) = &self.library
        {
            self.background_jobs.enqueue_library_defaults(
                library.path.clone(),
                library.library.name.clone(),
                self.auto_ocr,
            );
        }
        let tone = if details.is_empty() {
            Tone::Good
        } else {
            Tone::Warn
        };
        let mut parts = vec![
            format!("Eagle import: {} imported", report.imported),
            format!("{} skipped", report.skipped_existing),
        ];
        if report.trashed > 0 {
            parts.push(format!("{} trashed", report.trashed));
        }
        if report.categories_created > 0 {
            parts.push(format!("{} categories", report.categories_created));
        }
        if report.smart_folders_created > 0 {
            parts.push(format!("{} smart folders", report.smart_folders_created));
        }
        if !report.warnings.is_empty() || !report.rejected.is_empty() {
            parts.push(format!(
                "{} warnings · {} rejected",
                report.warnings.len(),
                report.rejected.len()
            ));
        }
        self.set_status(tone, parts.join(" · "), details);
    }

    fn replace_rows(&mut self, rows: Vec<Row>) {
        self.previews.retain_catalog_rows(&rows);
        for row in &rows {
            self.previews.observe_source(
                &row.preview_path,
                &row.asset.display_name,
                row.file
                    .as_ref()
                    .map(|file| craft::browse::thumbs::FileStat {
                        len: file.bytes,
                        modified: file.modified,
                    }),
                Some(row.asset.format),
                self.managed_preview(&row.asset),
            );
        }
        self.positions = rows
            .iter()
            .enumerate()
            .map(|(at, row)| (row.asset.id, at))
            .collect();
        self.rows = rows;
        self.refresh_grid();
    }

    fn refresh_grid(&mut self) {
        let asset_grid = AssetGrid::prepare(
            &self.rows,
            &self.browse,
            &self.categories,
            &self.organization,
            &self.collapsed_sections,
        );
        if self
            .viewer
            .asset()
            .is_some_and(|id| !asset_grid.visible_positions.contains_key(&id))
        {
            self.viewer.close();
            self.restore_grid_focus = true;
        }
        asset_grid.retain_selection(&mut self.selection);
        if self
            .notes_draft
            .as_ref()
            .is_some_and(|(id, _)| unique_assets(&self.selection.items).as_slice() != [*id])
        {
            self.notes_draft = None;
        }
        if self
            .source_url_draft
            .as_ref()
            .is_some_and(|(id, _)| unique_assets(&self.selection.items).as_slice() != [*id])
        {
            self.source_url_draft = None;
        }
        if self
            .license_draft
            .as_ref()
            .is_some_and(|(id, _)| unique_assets(&self.selection.items).as_slice() != [*id])
        {
            self.license_draft = None;
        }
        self.asset_grid = asset_grid;
    }

    fn open_picker(&mut self) {
        self.pick(
            Pick::Open,
            PickRequest::open("import-library").title("Import library"),
        );
    }

    fn sidebar_button(&mut self, ui: &mut Ui, sidebar: Sidebar) {
        let (hidden, icon, label, show, hide) = match sidebar {
            Sidebar::Navigation => (
                &mut self.navigation_hidden,
                "panel_left",
                "Navigation",
                "Show navigation",
                "Hide navigation",
            ),
            Sidebar::Inspector => (
                &mut self.inspector_hidden,
                "panel_right",
                "Inspector",
                "Show inspector",
                "Hide inspector",
            ),
        };
        let open = !*hidden;
        let mut button = chrome_icon(icon, label)
            .selected(open)
            .expanded(open)
            .tooltip(Word::plain(if open { hide } else { show }));
        if self.sidebar_focus == Some(sidebar) {
            button = button.request_focus(FocusRequest::Take);
            self.sidebar_focus = None;
        }
        if button.show(ui).clicked() {
            *hidden = open;
            self.sidebar_focus = Some(sidebar);
            ui.ctx().request_repaint();
        }
    }

    fn add_button(&mut self, ui: &mut Ui) {
        if chrome_icon("new_file", "Add files")
            .enabled(self.can_import())
            .show(ui)
            .clicked()
        {
            self.pick(
                Pick::Add,
                PickRequest::open_many("add-files").title("Add files"),
            );
        }
    }

    fn import_files(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() || !self.can_import() {
            return;
        }
        let Some(library) = &self.library else { return };
        let draft = ImportDraft {
            catalog: library.path.clone(),
            paths,
            browse: self.browse.clone(),
        };
        if library.library.kind == LibraryKind::Managed {
            self.trash_import_originals = false;
            self.import_draft = Some(draft);
        } else {
            self.submit(Operation::Add(draft, false), Word::plain("Adding files…"));
        }
    }

    fn can_import(&self) -> bool {
        self.catalog_idle() && self.library.is_some() && self.browse.view != AssetView::Trash
    }

    fn library_views(&mut self, ui: &mut Ui) {
        let source = keyed(&NAVIGATION_ITEMS, |(view, _, _)| view.clone())
            .with_text(|(_, name, _)| Cow::Borrowed(*name));
        let selection = match &self.sidebar_selection {
            SidebarSelection::View(view)
                if NAVIGATION_ITEMS
                    .iter()
                    .any(|(candidate, _, _)| candidate.as_ref() == Some(view)) =>
            {
                Selection::single(Some(view.clone()))
            }
            SidebarSelection::Tags => Selection::single(None),
            _ => Selection::default(),
        };
        let out = List::new(Word::plain("Library views"))
            .select(SelectMode::Single)
            .activate(ActivateOn::Click)
            .selection(Bind::given(selection))
            .sizing(Sizing::FillWidth)
            .natural_height(true)
            .show_items(ui, &source, &mut |view, row| {
                let (_, name, icon) = NAVIGATION_ITEMS[row.at];
                let item = ListRow::new(Word::plain(name)).icon(IconSpec::svg(IconId::new(icon)));
                if let Some(view) = view {
                    item.trailing(self.count(view).to_string())
                } else {
                    item.trailing(self.organization.tags.len().to_string())
                }
            });
        for event in out.events {
            if let CollectionEvent::Activate(view) = event {
                if let Some(view) = view {
                    self.navigate_to(view, ui.ctx());
                } else if self.idle() {
                    self.open_tag_manager(ui.ctx());
                }
            }
        }
    }

    fn smart_folders_list(&mut self, ui: &mut Ui) {
        if self.organization.smart_folders.is_empty() {
            Text::new(Word::plain("No smart folders yet"))
                .shade(Shade::Muted)
                .show(ui);
            return;
        }
        let selection = match &self.sidebar_selection {
            SidebarSelection::View(AssetView::SmartFolder(id))
                if self
                    .organization
                    .smart_folders
                    .iter()
                    .any(|sf| sf.id == *id) =>
            {
                Selection::single(*id)
            }
            _ => Selection::default(),
        };
        let (events, menu, response) = {
            let folders = &self.organization.smart_folders;
            let source = keyed(folders, |sf| sf.id).with_text(|sf| Cow::Borrowed(sf.name.as_str()));
            let out = List::new(Word::plain("Smart Folders"))
                .select(SelectMode::Single)
                .activate(ActivateOn::Click)
                .selection(Bind::given(selection))
                .sizing(Sizing::FillWidth)
                .natural_height(true)
                .show_items(ui, &source, &mut |id, _| {
                    let Some(sf) = folders.iter().find(|sf| sf.id == *id) else {
                        return ListRow::new("");
                    };
                    let icon = if !sf.appearance.icon.is_empty() || sf.appearance.color.is_some() {
                        appearance_icon(&sf.appearance)
                    } else {
                        IconSpec::svg(IconId::new("search"))
                    };
                    ListRow::new(sf.name.clone())
                        .icon(icon)
                        .trailing(self.count(&AssetView::SmartFolder(sf.id)).to_string())
                        .tooltip(sf.name.clone())
                });
            (out.events, out.menu, out.response)
        };
        if let Some(request) = menu {
            self.smart_folder_menu_target = Some(request.key);
        }
        let mut edit_id = None;
        let mut delete_id = None;
        if let Some(target_id) = self.smart_folder_menu_target {
            let idle = self.catalog_idle();
            let shown = Menu::context(Word::plain("Smart Folder"), &response).show(ui, |ui, _| {
                if MenuItem::new(Word::plain("Edit…"))
                    .enabled(idle)
                    .show(ui)
                    .ran
                {
                    edit_id = Some(target_id);
                }
                if MenuItem::new(Word::plain("Delete"))
                    .enabled(idle)
                    .icon(IconSpec::svg(IconId::new("trash")))
                    .show(ui)
                    .ran
                {
                    delete_id = Some(target_id);
                }
            });
            if shown.output.closed.is_some() || edit_id.is_some() || delete_id.is_some() {
                self.smart_folder_menu_target = None;
            }
        }
        if let Some(id) = edit_id {
            self.smart_folder_menu_target = None;
            if let Some(sf) = self
                .organization
                .smart_folders
                .iter()
                .find(|sf| sf.id == id)
            {
                self.smart_folder_draft = Some(SmartFolderDraft::from_folder(sf));
            }
        } else if let Some(id) = delete_id {
            self.smart_folder_menu_target = None;
            self.delete_smart_folder = Some(id);
        }
        for event in events {
            if let CollectionEvent::Activate(id) = event {
                self.navigate_to(AssetView::SmartFolder(id), ui.ctx());
            }
        }
    }

    fn count(&self, view: &AssetView) -> u64 {
        let view = if *view == AssetView::Random {
            &AssetView::All
        } else {
            view
        };
        self.organization.counts.get(view).copied().unwrap_or(0)
    }

    fn navigate_to(&mut self, view: AssetView, ctx: &Context) {
        if !self.catalog_idle() {
            return;
        }
        if self.browse.view == view && !self.browsing_files && !self.viewing_tags_page() {
            self.viewer_action(ViewerAction::Back, ctx);
        } else if let Some(library) = &self.library {
            let path = library.path.clone();
            self.sidebar_selection = SidebarSelection::View(view.clone());
            self.close_file_viewer();
            self.browsing_files = false;
            self.category_draft = None;
            let ctx = self.semantic_search_ctx();
            self.submit(
                Operation::Find(
                    path,
                    Browse {
                        shuffle: if view == AssetView::Random {
                            Uuid::new_v4()
                        } else {
                            self.browse.shuffle
                        },
                        order: if view == AssetView::Random {
                            AssetOrder::ViewDefault
                        } else {
                            self.browse.order
                        },
                        view,
                        query: String::new(),
                        hide_subcategories: false,
                        ..self.browse.clone()
                    },
                    ctx,
                    false,
                ),
                Word::plain("Opening view…"),
            );
        }
    }

    fn open_category_ancestors(&mut self, id: Uuid) {
        let mut current = id;
        while let Some(ancestor) = self
            .categories
            .iter()
            .find(|category| category.id == current)
            .and_then(|category| category.parent)
        {
            self.open_categories.set(&ancestor, true);
            current = ancestor;
        }
    }

    fn start_category(&mut self, parent: Option<Uuid>) {
        if let Some(parent) = parent {
            self.open_categories.set(&parent, true);
            self.open_category_ancestors(parent);
        }
        self.category_draft = Some(CategoryDraft {
            category: Category {
                id: DRAFT_CATEGORY,
                parent,
                name: String::new(),
                appearance: Appearance::default(),
                sort_order: 0,
            },
            focus: true,
        });
    }

    fn category_tree(&mut self, ui: &mut Ui) {
        let draft = self.category_draft.as_ref();
        if self.categories.is_empty() && draft.is_none() {
            return;
        }
        let idle = self.idle();
        let focus = draft.is_some_and(|draft| draft.focus);
        let selection = if draft.is_some() {
            Selection::single(DRAFT_CATEGORY)
        } else {
            match &self.sidebar_selection {
                SidebarSelection::View(AssetView::Category(id)) => Selection::single(*id),
                _ => Selection::default(),
            }
        };
        let dragging_category = drag::active::<craft::ui::contract::ListDrag<Uuid>>(ui.ctx())
            .is_some_and(|active| active.grabbed != DRAFT_CATEGORY);
        let tree = CategoryTree::new(
            &self.categories,
            draft.map(|draft| &draft.category),
            &self.open_categories,
            dragging_category,
        );
        let edited = RefCell::new(None);
        let create = Cell::new(false);
        let cancel = Cell::new(false);
        let draft_icon = Cell::new(None);
        let can_drop = idle && self.browse.view != AssetView::Trash;
        let can_reorder = idle && draft.is_none();
        let rows_snapshot: Vec<(Uuid, Option<Uuid>)> = tree
            .rows
            .iter()
            .map(|(cat, _)| (cat.id, cat.parent))
            .collect();
        let mut list = List::new(Word::plain("Categories"))
            .select(SelectMode::Single)
            .tree(true)
            .tree_leaves(TreeLeaves::Aligned)
            .natural_height(true)
            .takes_drop(DropKind::new::<DraggedAssets>(
                DropPlace::Onto,
                move |_, at| can_drop && matches!(at, DropAt::Onto(id) if *id != DRAFT_CATEGORY),
            ))
            .activate(ActivateOn::Click)
            .selection(Bind::given(selection))
            .sizing(Sizing::FillWidth)
            .header(false)
            .columns(vec![ColumnSpec::new(
                CATEGORY_NAME,
                "",
                ColumnWidth::fill(1.0),
            )]);
        if can_reorder {
            list = list.reorder(craft::ui::contract::ReorderRule::new().into_groups());
        }
        if focus {
            list = list.reveal(DRAFT_CATEGORY);
        }
        let out = list.show_items(ui, &tree, &mut |id, cx| {
            let (category, depth) = tree.rows[cx.at];
            let title = if *id == DRAFT_CATEGORY {
                if category.parent.is_some() {
                    "New subcategory"
                } else {
                    "New category"
                }
            } else {
                &category.name
            };
            let row = ListRow::new(title.to_owned())
                .depth(depth)
                .cells(cx.cells());
            if *id == DRAFT_CATEGORY {
                let label = Word::plain(if category.parent.is_some() {
                    "Subcategory name"
                } else {
                    "Category name"
                });
                let mut field = TextField::new(label, Bind::given(category.name.clone()))
                    .placeholder(label)
                    .size(ControlSize::Sm)
                    .submits()
                    .enabled(idle);
                if focus {
                    field = field.request_focus(FocusRequest::Take);
                }
                let (edited, create, cancel) = (&edited, &create, &cancel);
                let draft_icon = &draft_icon;
                row.lead_painter(move |_, rect| draft_icon.set(Some(rect)))
                    .cell_field(CATEGORY_NAME, field, move |output| {
                        let name = output.shown.as_ref().and_then(|shown| shown.same());
                        edited.replace(Some(name.map(|name| name.as_ref().clone())));
                        create.set(create.get() || output.submitted);
                        cancel.set(cancel.get() || output.escaped);
                    })
                    .trailing_field(
                        chrome_icon("check", "Create category")
                            .enabled(idle && !category.name.trim().is_empty()),
                        move |output| {
                            create.set(create.get() || output.clicked());
                        },
                    )
            } else {
                let row = row
                    .icon(appearance_icon(&category.appearance))
                    .trailing(self.count(&AssetView::Category(*id)).to_string());
                if tree.has_real_children(cx.at) {
                    row.group(tree.open(cx.at))
                } else {
                    row
                }
            }
        });
        let mut change = None;
        if let (Some(rect), Some(draft)) = (draft_icon.get(), draft) {
            let opener = chrome_icon_with(
                appearance_icon(&draft.category.appearance),
                "Category appearance",
            )
            .id_salt("draft-category-appearance")
            .size(ControlSize::Sm)
            .enabled(idle)
            .show_at(ui, rect);
            let _ = Menu::new(Word::plain("Category appearance"))
                .opened_by(&opener, Trigger::Click)
                .show(ui, |ui, _| {
                    change = appearance_menu(ui, &draft.category.appearance)
                        .map(|look| (DRAFT_CATEGORY, look));
                    Divider::horizontal().show(ui);
                    if MenuItem::new(Word::plain("Cancel")).show(ui).ran {
                        cancel.set(true);
                    }
                });
        }
        let mut move_to_root = None;
        if let Some(id) = out.menu.as_ref().map(|request| request.key)
            && id != DRAFT_CATEGORY
            && let Some(at) = tree.index_of(&id)
        {
            let category = tree.rows[at].0;
            let appearance = &category.appearance;
            let is_nested = category.parent.is_some();
            let _ = Menu::context(Word::plain("Category appearance"), &out.response).show(
                ui,
                |ui, _| {
                    change = appearance_menu(ui, appearance).map(|look| (id, look));
                    if is_nested {
                        Divider::horizontal().show(ui);
                        if MenuItem::new(Word::plain("Move to top level"))
                            .enabled(idle)
                            .show(ui)
                            .ran
                        {
                            move_to_root = Some(id);
                        }
                    }
                    Divider::horizontal().show(ui);
                    if MenuItem::new(Word::plain("Delete category…"))
                        .enabled(idle)
                        .show(ui)
                        .ran
                    {
                        self.delete_category = Some(id);
                    }
                },
            );
        }
        if let Some(name) = edited.into_inner()
            && let Some(draft) = &mut self.category_draft
        {
            draft.focus = false;
            if let Some(name) = name {
                draft.category.name = name;
            }
        }
        if idle {
            if let Some((id, appearance)) = change {
                if id == DRAFT_CATEGORY {
                    if let Some(draft) = &mut self.category_draft {
                        draft.category.appearance = appearance;
                        draft.focus = true;
                    }
                } else if let Some(library) = &self.library {
                    self.submit(
                        Operation::SetCategoryAppearance(library.path.clone(), id, appearance),
                        Word::plain("Saving category appearance…"),
                    );
                }
            }
            if cancel.get() {
                self.category_draft = None;
            } else if create.get()
                && let Some(draft) = &self.category_draft
                && !draft.category.name.trim().is_empty()
                && let Some(library) = &self.library
            {
                self.submit(
                    Operation::CreateCategory(library.path.clone(), draft.category.clone()),
                    Word::plain("Creating category…"),
                );
            }
        }
        let mut pending_category_move = move_to_root.map(|id| {
            let root_count = self
                .categories
                .iter()
                .filter(|c| c.parent.is_none() && c.id != id)
                .count();
            (id, None, root_count)
        });
        for event in out.events {
            match event {
                CollectionEvent::Dropped { at, payload, .. } => {
                    if let (DropAt::Onto(id), Some(assets)) = (&at, payload.get::<DraggedAssets>())
                        && can_drop
                        && *id != DRAFT_CATEGORY
                    {
                        self.edit_metadata(
                            assets.0.clone(),
                            MetadataEdit::Category {
                                id: *id,
                                linked: true,
                            },
                        );
                    }
                }
                CollectionEvent::Reorder(edit) => {
                    if can_reorder
                        && let Some(mv) = edit.value()
                        && let Some((new_parent, new_index)) = resolve_category_reorder(
                            &self.categories,
                            &rows_snapshot,
                            &self.open_categories,
                            mv.key,
                            mv.parent,
                            mv.to,
                        )
                    {
                        pending_category_move = Some((mv.key, new_parent, new_index));
                    }
                }
                CollectionEvent::Activate(id) if id != DRAFT_CATEGORY => {
                    self.navigate_to(AssetView::Category(id), ui.ctx())
                }
                CollectionEvent::Open(change) => {
                    let groups = self
                        .categories
                        .iter()
                        .filter_map(|category| category.parent)
                        .chain(
                            self.category_draft
                                .as_ref()
                                .and_then(|draft| draft.category.parent),
                        )
                        .collect::<std::collections::HashSet<_>>();
                    self.open_categories
                        .apply(&change.key, change.open, change.all, &groups);
                }
                _ => {}
            }
        }
        if let Some((id, new_parent, new_index)) = pending_category_move {
            self.move_category(id, new_parent, new_index);
        }
        // While dragging a subcategory, show a dedicated drop strip right below the tree so
        // promoting it to a top-level (root) category is always one easy drop away.
        if can_reorder
            && let Some(dragged) = drag::active::<craft::ui::contract::ListDrag<Uuid>>(ui.ctx())
            && self
                .categories
                .iter()
                .any(|c| c.id == dragged.grabbed && c.parent.is_some())
        {
            let dragged_id = dragged.grabbed;
            let env = Env::of(ui);
            let width = ui.available_width().max(60.0);
            let (rect, resp) =
                ui.allocate_exact_size(craft::egui::vec2(width, 26.0), craft::egui::Sense::hover());
            let hovered = ui.ctx().input(|input| {
                input
                    .pointer
                    .latest_pos()
                    .is_some_and(|pos| rect.contains(pos))
            });
            let bg = if hovered {
                craft::egui::Color32::from(craft::theme::Srgba::from(env.tokens.color.accent.soft))
            } else {
                craft::egui::Color32::from(craft::theme::Srgba::from(
                    env.tokens.color.surface.raised,
                ))
            };
            let border = if hovered {
                craft::egui::Color32::from(craft::theme::Srgba::from(
                    env.tokens.color.accent.strong,
                ))
            } else {
                craft::egui::Color32::from(craft::theme::Srgba::from(env.tokens.color.line.border))
            };
            let text_color =
                craft::egui::Color32::from(craft::theme::Srgba::from(env.tokens.color.text.muted));
            ui.painter().rect(
                rect,
                craft::egui::CornerRadius::same(4),
                bg,
                craft::egui::Stroke::new(1.0, border),
                craft::egui::StrokeKind::Inside,
            );
            ui.painter().text(
                rect.center(),
                craft::egui::Align2::CENTER_CENTER,
                "Drop here for top-level",
                craft::egui::FontId::proportional(11.5),
                text_color,
            );
            let released = ui.ctx().input(|input| input.pointer.any_released());
            if hovered && released {
                let root_count = self
                    .categories
                    .iter()
                    .filter(|c| c.parent.is_none() && c.id != dragged_id)
                    .count();
                self.move_category(dragged_id, None, root_count);
            }
            let _ = resp;
        }
    }

    fn move_category(&mut self, id: Uuid, new_parent: Option<Uuid>, new_index: usize) {
        if let Some(parent) = new_parent {
            self.open_categories.set(&parent, true);
            self.open_category_ancestors(parent);
        }
        if !self.idle() {
            return;
        }
        let Some(library) = &self.library else {
            return;
        };
        if let Some((old_parent, old_index)) = category_sibling_position(&self.categories, id)
            && (old_parent != new_parent || old_index != new_index)
        {
            self.library_undo.push(desktop_undo::LibraryUndoEntry {
                label: "Move category".to_owned(),
                undo: vec![desktop_undo::LibraryCatalogStep::MoveCategory {
                    id,
                    parent: old_parent,
                    position: old_index,
                }],
                redo: vec![desktop_undo::LibraryCatalogStep::MoveCategory {
                    id,
                    parent: new_parent,
                    position: new_index,
                }],
            });
        }
        if let Some(parent_id) = new_parent {
            self.open_categories.set(&parent_id, true);
        }
        let path = library.path.clone();
        let browse = self.browse.clone();
        let ctx = self.semantic_search_ctx();
        self.submit(
            Operation::MoveCategory(path, id, new_parent, new_index, browse, ctx),
            Word::plain("Moving category…"),
        );
    }

    fn build_metadata_undo_entry(
        &self,
        assets: &[Uuid],
        edit: &MetadataEdit,
    ) -> Option<desktop_undo::LibraryUndoEntry> {
        use desktop_undo::{LibraryCatalogStep, LibraryUndoEntry};
        let mut undo_steps = Vec::new();
        let label = match edit {
            MetadataEdit::Tags { add, remove } => {
                for &id in assets {
                    let existing = self
                        .organization
                        .assets
                        .get(&id)
                        .map(|details| &details.tags);
                    let undo_remove: Vec<String> = add
                        .iter()
                        .filter(|tag| existing.is_none_or(|tags| !tags.contains(*tag)))
                        .cloned()
                        .collect();
                    let undo_add: Vec<String> = remove
                        .iter()
                        .filter(|tag| existing.is_some_and(|tags| tags.contains(*tag)))
                        .cloned()
                        .collect();
                    if !undo_add.is_empty() || !undo_remove.is_empty() {
                        undo_steps.push(LibraryCatalogStep::EditMetadata {
                            assets: vec![id],
                            edit: MetadataEdit::Tags {
                                add: undo_add,
                                remove: undo_remove,
                            },
                        });
                    }
                }
                if !add.is_empty() && remove.is_empty() {
                    "Add tags".to_owned()
                } else if add.is_empty() && !remove.is_empty() {
                    "Remove tags".to_owned()
                } else {
                    "Update tags".to_owned()
                }
            }
            MetadataEdit::Category { id: cat_id, linked } => {
                let changed: Vec<Uuid> = assets
                    .iter()
                    .copied()
                    .filter(|asset_id| {
                        let had = self
                            .organization
                            .assets
                            .get(asset_id)
                            .is_some_and(|details| details.categories.contains(cat_id));
                        had != *linked
                    })
                    .collect();
                if !changed.is_empty() {
                    undo_steps.push(LibraryCatalogStep::EditMetadata {
                        assets: changed,
                        edit: MetadataEdit::Category {
                            id: *cat_id,
                            linked: !linked,
                        },
                    });
                }
                if *linked {
                    "Assign category".to_owned()
                } else {
                    "Remove from category".to_owned()
                }
            }
            MetadataEdit::Rating(new_rating) => {
                let mut by_prev: HashMap<u8, Vec<Uuid>> = HashMap::new();
                for &id in assets {
                    let prev = self
                        .organization
                        .assets
                        .get(&id)
                        .map_or(0, |details| details.rating);
                    if prev != *new_rating {
                        by_prev.entry(prev).or_default().push(id);
                    }
                }
                for (prev, ids) in by_prev {
                    undo_steps.push(LibraryCatalogStep::EditMetadata {
                        assets: ids,
                        edit: MetadataEdit::Rating(prev),
                    });
                }
                "Change rating".to_owned()
            }
            MetadataEdit::Notes(new_notes) => {
                for &id in assets {
                    let prev = self
                        .organization
                        .assets
                        .get(&id)
                        .map_or_else(String::new, |details| details.notes.clone());
                    if prev != *new_notes {
                        undo_steps.push(LibraryCatalogStep::EditMetadata {
                            assets: vec![id],
                            edit: MetadataEdit::Notes(prev),
                        });
                    }
                }
                "Edit notes".to_owned()
            }
            MetadataEdit::SourceUrl(new_url) => {
                for &id in assets {
                    let prev = self
                        .organization
                        .assets
                        .get(&id)
                        .map_or_else(String::new, |details| details.source_url.clone());
                    if prev != *new_url {
                        undo_steps.push(LibraryCatalogStep::EditMetadata {
                            assets: vec![id],
                            edit: MetadataEdit::SourceUrl(prev),
                        });
                    }
                }
                "Edit source URL".to_owned()
            }
        };
        if undo_steps.is_empty() {
            return None;
        }
        Some(LibraryUndoEntry {
            label,
            undo: undo_steps,
            redo: vec![LibraryCatalogStep::EditMetadata {
                assets: assets.to_vec(),
                edit: edit.clone(),
            }],
        })
    }

    fn edit_metadata(&mut self, assets: Vec<Uuid>, edit: MetadataEdit) {
        if self.idle()
            && !assets.is_empty()
            && let Some(library) = &self.library
        {
            if let Some(undo_entry) = self.build_metadata_undo_entry(&assets, &edit) {
                self.library_undo.push(undo_entry);
            }
            let ctx = self.semantic_search_ctx();
            self.submit(
                Operation::Metadata(library.path.clone(), assets, edit, self.browse.clone(), ctx),
                Word::plain("Saving asset details…"),
            );
        }
    }

    fn inspector(&mut self, ui: &mut Ui) {
        ui.add_enabled_ui(!self.viewer.editing_comment(), |ui| {
            self.inspector_content(ui)
        });
    }

    fn preview_paths(&self, assets: &[Uuid]) -> [SelectionPreview<'_>; 3] {
        let mut first = [usize::MAX; 3];
        for &at in assets.iter().filter_map(|id| self.positions.get(id)) {
            if let Some(place) = first.iter().position(|previous| at < *previous) {
                first[place..].rotate_right(1);
                first[place] = at;
            }
        }
        first.map(|at| {
            self.rows
                .get(at)
                .filter(|row| row.available)
                .map_or(SelectionPreview::Unavailable, |row| {
                    SelectionPreview::File(&row.preview_path)
                })
        })
    }

    fn inspector_preview(&self, ui: &mut Ui, paths: [SelectionPreview<'_>; 3], count: usize) {
        let label: craft::ui::runtime::env::Label = if count > 1 {
            let label = Env::of(ui)
                .view()
                .resolve(&Word::plain("Selected items preview").into());
            format!("{} · {count}", label.as_str()).into()
        } else {
            Word::plain("Selected image").into()
        };
        let width = ui.available_width();
        let sizes = &Env::of(ui).tokens.size.thumb;
        let height = if count == 1 {
            (match paths[0] {
                SelectionPreview::File(path) => self.previews.dimensions(path),
                _ => None,
            })
            .map_or(width, |size| {
                width * size.height as f32 / size.width.max(1) as f32
            })
            .clamp(sizes.lg.min(width), width)
        } else {
            width
        };
        let (rect, _) = ui.allocate_exact_size(
            craft::egui::vec2(width, height),
            craft::egui::Sense::hover(),
        );
        Picture::painter(label, ThumbAspect::SQUARE, |cx, rect| {
            self.previews
                .paint_selection(cx, rect, paths, count, PreviewSurface::Inspector);
        })
        .show_at(ui, rect);
    }

    fn drive_outbound_drag(&mut self, ui: &Ui, frame: Option<&eframe::Frame>) {
        let ctx = ui.ctx();
        let active_files = drag::active::<DraggedFiles>(ctx);
        let active_assets = drag::active::<DraggedAssets>(ctx);
        if active_files.is_none() && active_assets.is_none() {
            self.outbound_drag_triggered = false;
            return;
        }
        if self.outbound_drag_triggered {
            return;
        }
        let native_wayland = self.drag_out_staging.is_native_wayland(frame);
        let initial_pos = ctx.input(|input| input.pointer.latest_pos());
        if !native_wayland {
            // On X11/macOS/Windows, hand off to the OS when the pointer leaves the inner window
            // bounds while primary button is held and no in-app drop target is highlighted.
            if drag::mark(ctx).is_some() {
                return;
            }
            let window = ctx.content_rect();
            let inner = window.shrink(6.0);
            let crossed_edge = ctx.input(|input| {
                if !input.pointer.primary_down() {
                    return false;
                }
                match input.pointer.hover_pos() {
                    None => true,
                    Some(pos) => !inner.contains(pos),
                }
            });
            if !crossed_edge {
                return;
            }
        }

        let palette =
            desktop_thumbnails::DragPreviewPalette::from_colors(&Env::of(ui).tokens.color);

        // On native Wayland with a Managed library, start `wl_data_device.start_drag` immediately
        // without materializing files on the UI thread; files are materialized lazily off-thread
        // only if an external app actually requests `wl_data_source::Event::Send`.
        #[cfg(target_os = "linux")]
        if native_wayland
            && let Some(assets) = &active_assets
            && let Some(library) = &self.library
            && library.library.kind == LibraryKind::Managed
        {
            let preview_paths: Vec<PathBuf> = assets
                .0
                .iter()
                .filter_map(|id| self.positions.get(id).and_then(|&at| self.rows.get(at)))
                .filter(|row| row.available)
                .take(3)
                .map(|row| row.preview_path.clone())
                .collect();
            self.outbound_drag_triggered = true;
            if let desktop_drag_out::OutboundDragOutcome::Unavailable(err) =
                self.drag_out_staging.begin_outbound_wayland_managed_drag(
                    frame,
                    Some(ctx),
                    &library.path,
                    &assets.0,
                    &preview_paths,
                    Some(&self.previews),
                    &palette,
                    initial_pos,
                )
                && frame.is_some()
            {
                self.set_status(
                    Tone::Warn,
                    "Could not start external drag-and-drop".to_owned(),
                    vec![err],
                );
            }
            return;
        }

        let (paths, preview_paths) = if let Some(files) = active_files {
            let preview_paths: Vec<PathBuf> = files.paths.iter().take(3).cloned().collect();
            (files.paths.clone(), preview_paths)
        } else if let Some(assets) = active_assets {
            let Some(library) = &self.library else {
                return;
            };
            let preview_paths: Vec<PathBuf> = assets
                .0
                .iter()
                .filter_map(|id| self.positions.get(id).and_then(|&at| self.rows.get(at)))
                .filter(|row| row.available)
                .take(3)
                .map(|row| row.preview_path.clone())
                .collect();
            let paths = if library.library.kind == LibraryKind::Linked {
                assets
                    .0
                    .iter()
                    .filter_map(|id| self.positions.get(id).and_then(|&at| self.rows.get(at)))
                    .filter(|row| row.available)
                    .map(|row| row.asset.path.clone())
                    .collect()
            } else {
                match self.drag_out_staging.prepare_library_paths(
                    &library.path,
                    library.library.kind,
                    &assets.0,
                ) {
                    Ok(paths) => paths,
                    Err(err) => {
                        self.outbound_drag_triggered = true;
                        self.set_status(
                            Tone::Warn,
                            "Could not prepare assets for external drag-and-drop".to_owned(),
                            vec![err],
                        );
                        return;
                    }
                }
            };
            (paths, preview_paths)
        } else {
            return;
        };

        if paths.is_empty() {
            return;
        }

        self.outbound_drag_triggered = true;
        match self.drag_out_staging.begin_outbound_os_drag(
            frame,
            Some(ctx),
            &paths,
            &preview_paths,
            Some(&self.previews),
            &palette,
            initial_pos,
        ) {
            desktop_drag_out::OutboundDragOutcome::Started { .. } => {
                // On native Wayland, keep the in-app drag active so `wl_data_device` Enter/Motion/Drop
                // events seamlessly drive in-app drop targets both before leaving and after re-entering.
                if !native_wayland {
                    drag::cancel(ctx, craft::behavior::CancelReason::HostChanged);
                }
            }
            desktop_drag_out::OutboundDragOutcome::Unavailable(err) => {
                if frame.is_some() {
                    self.set_status(
                        Tone::Warn,
                        "Could not start external drag-and-drop".to_owned(),
                        vec![err],
                    );
                }
            }
        }
    }

    fn paint_drag_preview(&self, ui: &Ui) {
        if self.drag_out_staging.is_wayland_self_drag_active() {
            return;
        }
        let ctx = ui.ctx();
        let files = drag::active::<DraggedFiles>(ctx);
        let (paths, count) = if let Some(files) = &files {
            (
                std::array::from_fn(|i| match files.paths.get(i) {
                    Some(_) if files.preview_folders[i] => SelectionPreview::Folder,
                    Some(path) => SelectionPreview::File(path),
                    None => SelectionPreview::Unavailable,
                }),
                files.paths.len(),
            )
        } else if let Some(assets) = drag::active::<DraggedAssets>(ctx) {
            (self.preview_paths(&assets.0), assets.0.len())
        } else {
            return;
        };
        let Some(pointer) = ctx.input(|input| {
            input
                .pointer
                .primary_down()
                .then(|| input.pointer.latest_pos())
                .flatten()
        }) else {
            return;
        };
        let env = Env::of(ui);
        let window = ctx.content_rect();
        let side = env
            .tokens
            .size
            .thumb
            .card
            .min(window.width() * 0.45)
            .min(window.height() * 0.45);
        let offset = env.tokens.space.gap.row;
        let x = if pointer.x + offset + side <= window.right() {
            pointer.x + offset
        } else {
            pointer.x - offset - side
        };
        let y = if pointer.y + offset + side <= window.bottom() {
            pointer.y + offset
        } else {
            pointer.y - offset - side
        };
        let origin = craft::egui::pos2(
            x.clamp(window.left(), window.right() - side),
            y.clamp(window.top(), window.bottom() - side),
        );
        let rect = Rect::from_min_size(origin, craft::egui::Vec2::splat(side));
        let painter = craft::ui::contract::ghost::painter(ctx);
        let cx = ContentPainterCx::new(painter, &env, Ink::OnPanel);
        self.previews
            .paint_selection(&cx, rect, paths, count, PreviewSurface::Drag);
    }

    fn library_information(&mut self, ui: &mut Ui, path: &std::path::Path) {
        let entry = self
            .recents
            .iter()
            .find(|entry| entry.path() == path)
            .cloned();
        let active = self
            .library
            .as_ref()
            .is_some_and(|library| library.path == path);
        let name = entry.as_ref().map_or_else(
            || {
                path.file_stem()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Library".to_owned())
            },
            |entry| entry.name.clone(),
        );
        let gap = Env::of(ui).tokens.space.gap;
        Text::new(name).role(TypeRole::BodyStrong).show(ui);
        if let Some(entry) = &entry {
            ui.add_space(gap.tight);
            Icon::new(appearance_icon(&entry.appearance))
                .size(ControlSize::Md)
                .show(ui);
        }
        let properties = vec![
            ("Path", path.display().to_string()),
            ("State", if active { "Open" } else { "Not open" }.to_owned()),
        ];
        property_table(ui, "Library", &properties);
        ui.add_space(gap.section);
        if Button::new(Word::plain("Show library"))
            .size(ControlSize::Sm)
            .sizing(Sizing::FillWidth)
            .enabled(self.idle())
            .show(ui)
            .clicked()
        {
            self.choose_library(path.to_path_buf());
        }
        if let Some(folder) = path.parent()
            && Button::new(SHOW_IN_FILE_MANAGER)
                .size(ControlSize::Sm)
                .sizing(Sizing::FillWidth)
                .enabled(self.file_manager_idle())
                .show(ui)
                .clicked()
        {
            self.browse_directory(folder.to_path_buf());
        }
    }

    fn inspector_content(&mut self, ui: &mut Ui) {
        let assets = self
            .viewer
            .asset()
            .map_or_else(|| unique_assets(&self.selection.items), |id| vec![id]);
        if assets.len() != 1 {
            Text::new(Word::plain("Inspector"))
                .role(TypeRole::BodyStrong)
                .show(ui);
            let text = if assets.is_empty() {
                Word::plain("No selection")
            } else {
                Word::plain("Multiple assets selected")
            };
            Text::new(text).shade(Shade::Muted).show(ui);
            if !assets.is_empty() {
                self.inspector_preview(ui, self.preview_paths(&assets), assets.len());
                self.asset_metadata(ui, &assets);
            }
            return;
        }
        let selected = assets[0];
        let Some(&at) = self.positions.get(&selected) else {
            return;
        };
        let row = &self.rows[at];
        let dedicated_viewer = row.asset.format.is_font() || row.asset.format.is_audio();
        if row.available && !(dedicated_viewer && self.viewer.asset().is_some()) {
            self.inspector_preview(ui, self.preview_paths(&assets), assets.len());
        }
        let gap = Env::of(ui).tokens.space.gap;
        ui.add_space(gap.row);
        Text::new(row.asset.display_name.clone())
            .role(TypeRole::BodyStrong)
            .elide(Elide::Middle)
            .show(ui);
        self.inspector_palette(ui, selected);
        let Some(&at) = self.positions.get(&selected) else {
            return;
        };
        let row = &self.rows[at];
        if row.available && self.viewer.asset().is_none() {
            let is_animated = row.asset.format == Format::Gif
                || self
                    .organization
                    .assets
                    .get(&selected)
                    .and_then(|d| d.meta.as_ref())
                    .is_some_and(|m| m.is_animated);
            let label = if row.asset.format.is_model() {
                "Open 3D preview"
            } else if row.asset.format.is_video() || row.asset.format.is_audio() || is_animated {
                "Open player"
            } else if row.asset.format.is_font() {
                "Open font specimen"
            } else if row.asset.format == Format::Pdf {
                "Open PDF reader"
            } else {
                "Open preview"
            };
            if Button::new(Word::plain(label))
                .size(ControlSize::Sm)
                .enabled(self.idle())
                .show(ui)
                .clicked()
            {
                self.open_asset(at, ui.ctx());
                return;
            }
        } else if !row.available {
            Text::new(Word::plain("Original unavailable"))
                .tone(Tone::Warn)
                .show(ui);
            if self
                .library
                .as_ref()
                .is_some_and(|library| library.library.kind == LibraryKind::Linked)
                && Button::new(Word::plain("Relink folder…"))
                    .size(ControlSize::Sm)
                    .enabled(self.idle())
                    .show(ui)
                    .clicked()
            {
                self.relink_original = Some(row.asset.path.clone());
            }
        }

        if Button::new(SHOW_IN_FILE_MANAGER)
            .size(ControlSize::Sm)
            .enabled(self.file_manager_idle() && row.asset.path.parent().is_some())
            .show(ui)
            .clicked()
        {
            self.reveal_library_asset(at);
            return;
        }
        if !self.disable_all_ai
            && !row.state.trashed
            && Button::new(Word::plain("Find visually similar"))
                .size(ControlSize::Sm)
                .icon(IconSpec::svg(IconId::new("search")))
                .enabled(self.idle())
                .show(ui)
                .clicked()
        {
            let label = row.asset.display_name.clone();
            self.request_find_similar_asset(selected, label);
            return;
        }

        let state = row.state;
        let format = row.asset.format;
        self.asset_metadata(ui, &assets);
        self.inspector_timed_comments(ui, selected, format);
        self.inspector_text(ui, selected, format);
        self.inspector_provenance_and_license(ui, selected);
        self.file_properties(ui, &self.rows[at]);
        ui.add_space(gap.section);
        let idle = self.idle();
        if let Some(library) = &self.library
            && library.library.kind == LibraryKind::Managed
            && Button::new(Word::plain("Dependencies and usage…"))
                .size(ControlSize::Sm)
                .enabled(idle)
                .show(ui)
                .clicked()
        {
            self.submit(
                Operation::ReadManagedResources(
                    library.path.clone(),
                    selected,
                    self.rows[at].asset.sha256_at_import,
                ),
                Word::plain("Reading dependencies…"),
            );
        }
        let trash_action = if state.trashed {
            Button::new(Word::plain("Restore from trash"))
        } else {
            Button::new(Word::plain("Move to trash"))
                .icon(IconSpec::svg(IconId::new("trash")))
                .variant(Variant::DANGER)
        };
        if trash_action
            .size(ControlSize::Sm)
            .enabled(idle)
            .show(ui)
            .clicked()
            && let Some(library) = &self.library
        {
            let new_trashed = !state.trashed;
            self.library_undo.push(desktop_undo::LibraryUndoEntry {
                label: if new_trashed {
                    "Move to trash".to_owned()
                } else {
                    "Restore from trash".to_owned()
                },
                undo: vec![desktop_undo::LibraryCatalogStep::SetTrashed {
                    id: selected,
                    value: state.trashed,
                }],
                redo: vec![desktop_undo::LibraryCatalogStep::SetTrashed {
                    id: selected,
                    value: new_trashed,
                }],
            });
            let ctx = self.semantic_search_ctx();
            self.submit(
                Operation::Edit(
                    library.path.clone(),
                    selected,
                    AssetEdit::Trash(new_trashed),
                    self.browse.clone(),
                    ctx,
                ),
                Word::plain("Updating asset…"),
            );
        }
    }

    fn file_properties(&self, ui: &mut Ui, row: &Row) {
        let format = row.asset.format.name();
        let mut properties = vec![("Format", format.to_owned())];
        let meta = self
            .organization
            .assets
            .get(&row.asset.id)
            .and_then(|details| details.meta.as_ref());
        if row.available
            && let Some(size) = self.previews.dimensions(&row.preview_path)
        {
            properties.push(("Dimensions", format!("{} × {} px", size.width, size.height)));
        } else if let Some(meta) = meta
            && let (Some(w), Some(h)) = (meta.width, meta.height)
        {
            properties.push(("Dimensions", format!("{w} × {h} px")));
        }
        if let Some(meta) = meta {
            let mut flags = Vec::new();
            if meta.has_alpha {
                flags.push("Transparent");
            }
            if meta.is_animated {
                flags.push("Animated");
            }
            if meta.is_hdr {
                flags.push("HDR");
            }
            if !flags.is_empty() {
                properties.push(("Features", flags.join(", ")));
            }
            if !meta.color_space.is_empty() {
                properties.push(("Color space", meta.color_space.clone()));
            }
            if !meta.font_family.is_empty() {
                properties.push(("Font family", meta.font_family.clone()));
            }
            if !meta.font_subfamily.is_empty() {
                properties.push(("Font style", meta.font_subfamily.clone()));
            }
        }
        // Prefer catalog metadata for fields that the preview can also supply.
        let catalog_fields: HashSet<_> = properties.iter().map(|(name, _)| *name).collect();
        properties.extend(
            self.previews
                .properties(&row.preview_path)
                .into_iter()
                .filter(|(name, _)| !catalog_fields.contains(name)),
        );
        if let Some(file) = &row.file {
            let size = file_size(file.bytes);
            properties.push(("File size", size));
            if let Some(created) = file.created {
                properties.push(("File created", format_local_date(created.into())));
            }
            if let Some(modified) = file.modified {
                properties.push(("File modified", format_local_date(modified.into())));
            }
        }
        if let Some(imported) =
            chrono::DateTime::from_timestamp_millis(row.asset.imported_at_unix_ms)
        {
            properties.push((
                "Imported",
                format_local_date(imported.with_timezone(&chrono::Local)),
            ));
        }
        properties.push(("Original location", row.asset.path.display().to_string()));
        property_table(ui, "Properties", &properties);

        if let Some(meta) = meta {
            let mut exif = Vec::new();
            let camera = match (meta.camera_make.is_empty(), meta.camera_model.is_empty()) {
                (false, false) => {
                    if meta
                        .camera_model
                        .to_ascii_lowercase()
                        .starts_with(&meta.camera_make.to_ascii_lowercase())
                    {
                        meta.camera_model.clone()
                    } else {
                        format!("{} {}", meta.camera_make, meta.camera_model)
                    }
                }
                (false, true) => meta.camera_make.clone(),
                (true, false) => meta.camera_model.clone(),
                (true, true) => String::new(),
            };
            if !camera.is_empty() {
                exif.push(("Camera", camera));
            }
            if !meta.lens_model.is_empty() {
                exif.push(("Lens", meta.lens_model.clone()));
            }
            if !meta.captured_at.is_empty() {
                exif.push(("Captured", meta.captured_at.clone()));
            }
            if !meta.artist.is_empty() {
                exif.push(("Artist", meta.artist.clone()));
            }
            if !meta.copyright.is_empty() {
                exif.push(("Copyright", meta.copyright.clone()));
            }
            if !meta.exif_title.is_empty() {
                exif.push(("Title", meta.exif_title.clone()));
            }
            if !meta.exif_caption.is_empty() {
                exif.push(("Caption", meta.exif_caption.clone()));
            }
            if !meta.exif_keywords.is_empty() {
                exif.push(("Keywords", meta.exif_keywords.clone()));
            }
            if !exif.is_empty() {
                property_table(ui, "Metadata", &exif);
            }
        }
    }

    fn inspector_timed_comments(&mut self, ui: &mut Ui, asset_id: Uuid, format: Format) {
        if !(format.is_video() || format.is_audio()) || self.viewer.asset() != Some(asset_id) {
            return;
        }
        let timed: Vec<(i64, u64, String, String)> = self
            .viewer
            .comments()
            .iter()
            .filter_map(|comment| {
                let ts = comment.timestamp_ms?;
                Some((
                    comment.id,
                    ts,
                    assetcraft::format_comment_timestamp(ts),
                    comment.body.clone(),
                ))
            })
            .collect();
        let can_write = self.can_write_comment();
        let gap = Env::of(ui).tokens.space.gap.section;
        ui.add_space(gap);
        ui.horizontal(|ui| {
            Text::new(Word::plain("Timed comments"))
                .role(TypeRole::SectionCaption)
                .shade(Shade::Muted)
                .show(ui);
            if can_write
                && Button::new(Word::plain("Add"))
                    .size(ControlSize::Sm)
                    .variant(Variant::GHOST)
                    .show(ui)
                    .clicked()
            {
                self.viewer.start_timed_comment();
                ui.ctx().request_repaint();
            }
        });
        if timed.is_empty() {
            Text::new(Word::plain("No timed comments yet."))
                .role(TypeRole::Caption)
                .shade(Shade::Muted)
                .show(ui);
            return;
        }
        let mut seek_target = None;
        for (id, ts_ms, label, body) in timed {
            ui.horizontal_top(|ui| {
                if Button::new(label)
                    .id_salt(("inspector-timed-comment", asset_id, id))
                    .size(ControlSize::Sm)
                    .variant(Variant::GHOST)
                    .show(ui)
                    .clicked()
                {
                    seek_target = Some((id, ts_ms));
                }
                Text::new(body)
                    .role(TypeRole::Caption)
                    .elide(Elide::End)
                    .show(ui);
            });
        }
        if let Some((id, ts_ms)) = seek_target {
            self.viewer.seek_to_comment(id, ts_ms);
            ui.ctx().request_repaint();
        }
    }

    fn inspector_text(&mut self, ui: &mut Ui, asset_id: Uuid, format: Format) {
        let ocr_eligible = assetcraft::is_ocr_eligible_format(format);
        let text = if let Some(library) = &self.library {
            let cached = self
                .asset_text_cache
                .as_ref()
                .filter(|(path, id, _)| *path == library.path && *id == asset_id)
                .map(|(_, _, text)| text.clone());
            match cached {
                Some(text) => text,
                None => {
                    let already_loading = self.asset_text_job.as_ref().is_some_and(|job| {
                        job.catalog_path == library.path && job.asset_id == asset_id
                    });
                    if !already_loading {
                        self.asset_text_job =
                            Some(AssetTextLoadJob::start(library.path.clone(), asset_id));
                    }
                    assetcraft::AssetText::default()
                }
            }
        } else {
            assetcraft::AssetText::default()
        };
        let combined = match (
            text.ocr_text.trim().is_empty(),
            text.native_text.trim().is_empty(),
        ) {
            (false, true) => text.ocr_text.trim().to_owned(),
            (true, false) => text.native_text.trim().to_owned(),
            (false, false) => format!("{}\n\n{}", text.ocr_text.trim(), text.native_text.trim()),
            (true, true) => String::new(),
        };
        let show_ocr_action = !self.disable_all_ai && ocr_eligible;
        if !show_ocr_action && combined.is_empty() {
            return;
        }
        let gap = Env::of(ui).tokens.space.gap.section;
        ui.add_space(gap);
        ui.horizontal(|ui| {
            Text::new(Word::plain("Text"))
                .role(TypeRole::SectionCaption)
                .shade(Shade::Muted)
                .show(ui);
            if !combined.is_empty()
                && Button::new(Word::plain("Copy"))
                    .size(ControlSize::Sm)
                    .show(ui)
                    .clicked()
            {
                ui.ctx().copy_text(combined.clone());
                self.set_status(
                    Tone::Good,
                    "Text copied to clipboard".to_owned(),
                    Vec::new(),
                );
            }
            if show_ocr_action {
                let running = self
                    .on_demand_ocr
                    .as_ref()
                    .is_some_and(|job| job.asset_id == asset_id);
                let busy = self.on_demand_ocr.is_some();
                let label = if running {
                    "Extracting…"
                } else if text.ocr_text.trim().is_empty() {
                    "Extract text (OCR)"
                } else {
                    "Re-run OCR"
                };
                if Button::new(Word::plain(label))
                    .size(ControlSize::Sm)
                    .enabled(!busy && self.browse.view != AssetView::Trash)
                    .show(ui)
                    .clicked()
                {
                    self.request_asset_ocr(asset_id, true);
                }
            }
        });
        if !combined.is_empty() {
            let mut display_text = combined;
            craft::egui::ScrollArea::vertical()
                .id_salt(("inspector-text", asset_id))
                .max_height(140.0)
                .show(ui, |ui| {
                    ui.add(
                        craft::egui::TextEdit::multiline(&mut display_text)
                            .desired_width(f32::INFINITY)
                            .interactive(true),
                    );
                });
        }
    }

    fn asset_metadata(&mut self, ui: &mut Ui, ids: &[Uuid]) {
        let mut tag_counts = BTreeMap::new();
        let mut category_counts = HashMap::new();
        let mut ratings = ids.iter().map(|id| {
            self.organization
                .assets
                .get(id)
                .map_or(0, |asset| asset.rating)
        });
        let mut rating = ratings.next().unwrap_or(0);
        let mixed_rating = ratings.any(|value| value != rating);
        if mixed_rating {
            rating = 0;
        }
        for details in ids.iter().filter_map(|id| self.organization.assets.get(id)) {
            for tag in &details.tags {
                *tag_counts.entry(tag.clone()).or_insert(0) += 1;
            }
            for category in &details.categories {
                *category_counts.entry(*category).or_insert(0) += 1;
            }
        }
        let enabled = self.idle() && self.browse.view != AssetView::Trash;
        let gap = Env::of(ui).tokens.space.gap.section;
        let mut edit = None;
        ui.add_space(gap);
        Text::new(Word::plain("Tags"))
            .role(TypeRole::SectionCaption)
            .shade(Shade::Muted)
            .show(ui);
        if !tag_counts.is_empty() {
            let max_width = ui.available_width();
            ui.horizontal_wrapped(|ui| {
                for (tag, count) in &tag_counts {
                    if membership_chip(
                        ui,
                        ("tag", tag),
                        tag_icon(&self.organization.tag_infos, tag),
                        membership_label(tag, *count, ids.len()),
                        format!("Remove tag: {tag}"),
                        max_width,
                        enabled,
                    ) {
                        edit = Some(MetadataEdit::Tags {
                            add: Vec::new(),
                            remove: vec![tag.clone()],
                        });
                    }
                }
            });
        }
        let available = self
            .organization
            .tags
            .keys()
            .filter(|tag| tag_counts.get(*tag) != Some(&ids.len()));
        if Button::new(Word::plain("Add tag"))
            .size(ControlSize::Sm)
            .enabled(enabled)
            .show(ui)
            .clicked()
        {
            self.add_tags_draft = Some(AddTagsDraft {
                assets: ids.to_vec(),
                available: available.cloned().collect(),
                selected: BTreeSet::new(),
                input: String::new(),
                focus_input: true,
            });
        }

        // Non-invasive zero-shot tag suggestions for single or multi-selected non-trashed assets.
        if !self.disable_all_ai && !ids.is_empty() && self.browse.view != AssetView::Trash {
            let suggesting = self
                .tag_suggest_job
                .as_ref()
                .is_some_and(|job| job.asset_ids == ids);
            let busy = self.tag_suggest_job.is_some();
            ui.add_space(Env::of(ui).tokens.space.gap.tight);
            let cached_for_selection = self
                .suggested_tags
                .as_ref()
                .filter(|(cached_ids, _)| cached_ids.as_slice() == ids)
                .map(|(_, list)| list.clone());
            let remaining: Vec<assetcraft::TagSuggestion> = cached_for_selection
                .as_ref()
                .map(|list| {
                    list.iter()
                        .filter(|s| {
                            !tag_counts.iter().any(|(k, count)| {
                                k.eq_ignore_ascii_case(&s.tag) && *count == ids.len()
                            })
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();

            let mut apply_tags: Vec<String> = Vec::new();
            ui.horizontal_wrapped(|ui| {
                let label = if suggesting {
                    "Suggesting tags…".to_owned()
                } else if cached_for_selection.is_some() {
                    "Refresh".to_owned()
                } else if ids.len() == 1 {
                    "Suggest tags (AI)".to_owned()
                } else {
                    format!("Suggest tags for {} assets (AI)", ids.len())
                };
                if Button::new(label)
                    .size(ControlSize::Sm)
                    .enabled(enabled && !busy)
                    .show(ui)
                    .clicked()
                {
                    self.request_suggest_tags(ids.to_vec());
                }
                if remaining.len() >= 2
                    && Button::new(Word::plain("Apply all"))
                        .size(ControlSize::Sm)
                        .variant(Variant::PRIMARY)
                        .enabled(enabled && !busy)
                        .show(ui)
                        .clicked()
                {
                    apply_tags = remaining.iter().map(|s| s.tag.clone()).collect();
                }
            });
            if !remaining.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for s in &remaining {
                        let pct = (s.score.clamp(0.0, 1.0) * 100.0).round() as u32;
                        let source = if s.is_library_tag {
                            "Library tag"
                        } else {
                            "Suggested new tag"
                        };
                        let label = format!("+ {}", s.tag);
                        if Button::new(label)
                            .size(ControlSize::Sm)
                            .enabled(enabled)
                            .show(ui)
                            .response
                            .on_hover_text(format!("{pct}% match · {source}"))
                            .clicked()
                        {
                            apply_tags.push(s.tag.clone());
                        }
                    }
                });
            }
            if !apply_tags.is_empty()
                && let Some(library) = &self.library
            {
                self.background_jobs
                    .shared_semantic_engine()
                    .invalidate_vocab_cache();
                let notice = if apply_tags.len() > 1 {
                    Word::plain("Applying tags…")
                } else {
                    Word::plain("Applying tag…")
                };
                let ctx = self.semantic_search_ctx();
                self.submit(
                    Operation::ApplySuggestedTags(
                        library.path.clone(),
                        ids.to_vec(),
                        apply_tags,
                        self.browse.clone(),
                        ctx,
                    ),
                    notice,
                );
            }
        }

        ui.add_space(gap);
        Text::new(Word::plain("Categories"))
            .role(TypeRole::SectionCaption)
            .shade(Shade::Muted)
            .show(ui);
        let mut categories: Vec<_> = self
            .categories
            .iter()
            .map(|category| (category_path(&self.categories, category), category))
            .collect();
        categories.sort_by(|(a, _), (b, _)| a.cmp(b));
        if !category_counts.is_empty() {
            let max_width = ui.available_width();
            ui.horizontal_wrapped(|ui| {
                for (path, category) in &categories {
                    if let Some(count) = category_counts.get(&category.id)
                        && membership_chip(
                            ui,
                            ("category", category.id),
                            appearance_icon(&category.appearance),
                            membership_label(&category.name, *count, ids.len()),
                            format!("Remove from {path}"),
                            max_width,
                            enabled,
                        )
                    {
                        edit = Some(MetadataEdit::Category {
                            id: category.id,
                            linked: false,
                        });
                    }
                }
            });
        }
        let opener = Button::new(Word::plain("Add category"))
            .size(ControlSize::Sm)
            .enabled(
                enabled
                    && categories
                        .iter()
                        .any(|(_, category)| category_counts.get(&category.id) != Some(&ids.len())),
            )
            .show(ui);
        let _ = Menu::new(Word::plain("Add category"))
            .opened_by(&opener, Trigger::Click)
            .show(ui, |ui, _| {
                for (path, category) in categories
                    .iter()
                    .filter(|(_, category)| category_counts.get(&category.id) != Some(&ids.len()))
                {
                    if MenuItem::new(path.clone())
                        .id_salt(category.id)
                        .icon(appearance_icon(&category.appearance))
                        .show(ui)
                        .ran
                    {
                        edit = Some(MetadataEdit::Category {
                            id: category.id,
                            linked: true,
                        });
                    }
                }
            });

        ui.add_space(gap);
        Text::new(Word::plain("Rating"))
            .role(TypeRole::SectionCaption)
            .shade(Shade::Muted)
            .show(ui);
        if mixed_rating {
            Text::new(Word::plain("Mixed ratings"))
                .shade(Shade::Muted)
                .show(ui);
        }
        let previous = rating;
        Rating::new(Bind::bound(&mut rating), 5)
            .label(Word::plain("Rating"))
            .size(ControlSize::Sm)
            .enabled(enabled)
            .show(ui);
        if rating != previous {
            edit = Some(MetadataEdit::Rating(rating));
        }
        if (rating > 0 || mixed_rating)
            && Button::new(Word::plain("Clear rating"))
                .size(ControlSize::Sm)
                .enabled(enabled)
                .show(ui)
                .clicked()
        {
            edit = Some(MetadataEdit::Rating(0));
        }

        if let [id] = ids {
            self.favorite_switch(ui, *id);
            self.edit_notes(ui, *id);
            self.edit_source_url(ui, *id);
        }
        if let Some(edit) = edit {
            self.edit_metadata(ids.to_vec(), edit);
        }
    }

    fn inspector_palette(&mut self, ui: &mut Ui, id: Uuid) {
        let colors: Vec<assetcraft::PaletteColor> = self
            .organization
            .assets
            .get(&id)
            .map(|details| details.colors.clone())
            .unwrap_or_default();
        if colors.is_empty() {
            return;
        }
        ui.add_space(Env::of(ui).tokens.space.gap.row);
        let asset_name = self
            .positions
            .get(&id)
            .and_then(|&idx| self.rows.get(idx))
            .map(|row| row.asset.display_name.clone())
            .unwrap_or_else(|| "palette".to_owned());
        let active_color = self.browse.filters.color;
        let mut search_color: Option<[u8; 3]> = None;
        let mut copied_value: Option<(String, String)> = None;
        let mut export_format: Option<assetcraft::PaletteExportFormat> = None;
        let idle = self.idle();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = craft::egui::vec2(6.0, 6.0);
            for (idx, swatch) in colors.iter().enumerate() {
                let fill =
                    craft::egui::Color32::from_rgb(swatch.rgb[0], swatch.rgb[1], swatch.rgb[2]);
                let is_selected = active_color == Some(swatch.rgb);
                let (rect, response) = ui.allocate_exact_size(
                    craft::egui::vec2(26.0, 22.0),
                    craft::egui::Sense::click(),
                );
                let stroke = if is_selected {
                    craft::egui::Stroke::new(2.0, ui.visuals().selection.stroke.color)
                } else {
                    craft::egui::Stroke::new(
                        1.0,
                        ui.visuals().widgets.noninteractive.bg_stroke.color,
                    )
                };
                let swatch_radius = UiTokens::corner(Env::of(ui).tokens.shape.radius.control);
                ui.painter().rect(
                    rect,
                    swatch_radius,
                    fill,
                    stroke,
                    craft::egui::StrokeKind::Inside,
                );
                let pct = (swatch.weight * 100.0).round() as u32;
                let response = response.on_hover_text(format!("{} · {pct}%", swatch.hex));

                let hex_str = swatch.hex.clone();
                let rgb_str = format!(
                    "rgb({}, {}, {})",
                    swatch.rgb[0], swatch.rgb[1], swatch.rgb[2]
                );
                let (h, s, l) = rgb_to_hsl(swatch.rgb);
                let hsl_str = format!("hsl({h}, {s}%, {l}%)");
                let [ol, oa, ob] = swatch.oklab;
                let c = (oa * oa + ob * ob).sqrt();
                let hue = ob.atan2(oa).to_degrees().rem_euclid(360.0);
                let oklch_str = format!("oklch({ol:.3} {c:.3} {hue:.1})");
                let oklab_str = format!("oklab({ol:.3} {oa:.3} {ob:.3})");

                let _ = Menu::new(Word::plain("Color swatch"))
                    .id_salt(("inspector-swatch", id, idx))
                    .opened_by(&response, Trigger::Click)
                    .show(ui, |ui, _| {
                        Menu::submenu_row(ui, Word::plain("Copy"), |ui, _| {
                            for (label, value) in [
                                (format!("HEX  ({hex_str})"), hex_str.as_str()),
                                (format!("RGB  ({rgb_str})"), rgb_str.as_str()),
                                (format!("HSL  ({hsl_str})"), hsl_str.as_str()),
                                (format!("OKLCH  ({oklch_str})"), oklch_str.as_str()),
                                (format!("OKLab  ({oklab_str})"), oklab_str.as_str()),
                            ] {
                                if MenuItem::new(label).show(ui).ran {
                                    copied_value =
                                        Some((format!("Copied {value}"), value.to_owned()));
                                }
                            }
                        });
                        let search_label = if is_selected {
                            Word::plain("Clear color filter")
                        } else {
                            Word::plain("Search by this color")
                        };
                        if MenuItem::new(search_label)
                            .icon(IconSpec::swatch(craft::theme::Srgba::rgb(
                                f32::from(swatch.rgb[0]) / 255.0,
                                f32::from(swatch.rgb[1]) / 255.0,
                                f32::from(swatch.rgb[2]) / 255.0,
                            )))
                            .show(ui)
                            .ran
                        {
                            search_color = Some(swatch.rgb);
                        }
                    });
            }
            let palette_trigger = chrome_icon("more", "Export palette")
                .size(ControlSize::Sm)
                .show(ui);
            let _ = Menu::new(Word::plain("Palette export"))
                .id_salt(("inspector-palette-export", id))
                .opened_by(&palette_trigger, Trigger::Click)
                .show(ui, |ui, _| {
                    Menu::submenu_row(ui, Word::plain("Copy palette as"), |ui, _| {
                        for fmt in assetcraft::PaletteExportFormat::ALL {
                            if MenuItem::new(Word::plain(fmt.label())).show(ui).ran {
                                let formatted =
                                    assetcraft::format_palette(fmt, &asset_name, &colors);
                                copied_value =
                                    Some((format!("Copied palette ({})", fmt.label()), formatted));
                            }
                        }
                    });
                    Menu::submenu_row(ui, Word::plain("Export palette file…"), |ui, _| {
                        for fmt in assetcraft::PaletteExportFormat::ALL {
                            if MenuItem::new(Word::plain(fmt.label()))
                                .enabled(idle)
                                .show(ui)
                                .ran
                            {
                                export_format = Some(fmt);
                            }
                        }
                    });
                });
        });
        if let Some((notice, value)) = copied_value {
            ui.ctx().copy_text(value);
            self.set_status(Tone::Good, notice, Vec::new());
        }
        if let Some(fmt) = export_format
            && self.idle()
        {
            let content = assetcraft::format_palette(fmt, &asset_name, &colors);
            let file_name = format!(
                "{}.{}",
                assetcraft::palette_slug(&asset_name),
                fmt.extension()
            );
            self.pick(
                Pick::ExportPalette {
                    content,
                    format_label: fmt.label(),
                },
                PickRequest::save("export-palette")
                    .title("Export palette")
                    .file_name(file_name)
                    .suggested_extension(fmt.extension())
                    .filter(fmt.filter_name(), &[fmt.extension()]),
            );
        }
        if let Some(rgb) = search_color
            && self.idle()
            && let Some(library) = &self.library
        {
            let mut next = self.browse.clone();
            next.filters.color = if next.filters.color == Some(rgb) {
                None
            } else {
                Some(rgb)
            };
            self.custom_color_draft = PickedColor::rgb(craft::theme::Srgba::rgb(
                f32::from(rgb[0]) / 255.0,
                f32::from(rgb[1]) / 255.0,
                f32::from(rgb[2]) / 255.0,
            ));
            let ctx = self.semantic_search_ctx();
            self.submit(
                Operation::Find(library.path.clone(), next, ctx, false),
                Word::plain("Filtering by color…"),
            );
        }
    }

    fn favorite_switch(&mut self, ui: &mut Ui, id: Uuid) {
        let Some(&at) = self.positions.get(&id) else {
            return;
        };
        let state = self.rows[at].state;
        if state.trashed {
            return;
        }
        let mut favorite = state.favorite;
        ui.add_space(Env::of(ui).tokens.space.gap.row);
        Switch::new(Bind::bound(&mut favorite))
            .label(Word::plain("Favorite"))
            .size(ControlSize::Sm)
            .enabled(self.idle())
            .show(ui);
        if favorite != state.favorite
            && let Some(library) = &self.library
        {
            self.library_undo.push(desktop_undo::LibraryUndoEntry {
                label: if favorite {
                    "Add to favorites".to_owned()
                } else {
                    "Remove from favorites".to_owned()
                },
                undo: vec![desktop_undo::LibraryCatalogStep::SetFavorite {
                    id,
                    value: state.favorite,
                }],
                redo: vec![desktop_undo::LibraryCatalogStep::SetFavorite {
                    id,
                    value: favorite,
                }],
            });
            let ctx = self.semantic_search_ctx();
            self.submit(
                Operation::Edit(
                    library.path.clone(),
                    id,
                    AssetEdit::Favorite(favorite),
                    self.browse.clone(),
                    ctx,
                ),
                Word::plain("Updating asset…"),
            );
        }
    }

    fn edit_notes(&mut self, ui: &mut Ui, id: Uuid) {
        let Some(library) = &self.library else {
            return;
        };
        let editable = self.browse.view != AssetView::Trash
            && !self.closing
            && self.library_lifecycle.as_ref() != Some(&library.path)
            && self.catalog_job.is_none();
        let key = (library.path.clone(), id);
        if self
            .notes_draft
            .as_ref()
            .is_none_or(|(current, _)| *current != id)
        {
            let stored = self
                .organization
                .assets
                .get(&id)
                .map_or("", |asset| asset.notes.as_str());
            let text = self
                .pending_notes
                .get(&key)
                .map_or(stored, |note| note.text.as_str());
            self.notes_draft = Some((id, text.to_owned()));
        }
        let Some((_, draft)) = &mut self.notes_draft else {
            return;
        };
        let previous = draft.clone();
        ui.add_space(Env::of(ui).tokens.space.gap.section);
        Text::new(Word::plain("Notes"))
            .role(TypeRole::SectionCaption)
            .shade(Shade::Muted)
            .show(ui);
        TextField::new(
            Word::plain("Notes"),
            Bind::bound(draft).policy(EditPolicy::WriteThrough),
        )
        .id_salt(id)
        .lines(3)
        .max_lines(5)
        .sizing(Sizing::FillWidth)
        .enabled(editable)
        .show(ui);
        if editable && *draft != previous {
            self.pending_notes.insert(
                key,
                PendingNote {
                    text: draft.clone(),
                    due: Instant::now() + NOTE_DELAY,
                    retries: 0,
                },
            );
            ui.ctx().request_repaint_after(NOTE_DELAY);
        }
    }

    fn edit_source_url(&mut self, ui: &mut Ui, id: Uuid) {
        if self.library.is_none() {
            return;
        }
        let editable = self.idle() && self.browse.view != AssetView::Trash;
        let stored = self
            .organization
            .assets
            .get(&id)
            .map_or("", |asset| asset.source_url.as_str())
            .to_owned();
        if self
            .source_url_draft
            .as_ref()
            .is_none_or(|(current, _)| *current != id)
        {
            self.source_url_draft = Some((id, stored.clone()));
        }
        let Some((_, draft)) = &mut self.source_url_draft else {
            return;
        };
        ui.add_space(Env::of(ui).tokens.space.gap.section);
        Text::new(Word::plain("Source URL"))
            .role(TypeRole::SectionCaption)
            .shade(Shade::Muted)
            .show(ui);
        let field = TextField::new(Word::plain("Source URL"), Bind::bound(draft))
            .id_salt(("source-url", id))
            .placeholder(Word::plain("https://…"))
            .submits()
            .sizing(Sizing::FillWidth)
            .enabled(editable)
            .show(ui);
        let dirty = draft.trim() != stored.trim();
        let trimmed = draft.trim().to_owned();
        let valid_url = trimmed.starts_with("http://") || trimmed.starts_with("https://");
        let mut save = field.submitted && dirty;
        if dirty || valid_url {
            ui.horizontal(|ui| {
                if dirty
                    && Button::new(Word::plain("Save URL"))
                        .size(ControlSize::Sm)
                        .enabled(editable)
                        .show(ui)
                        .clicked()
                {
                    save = true;
                }
                if valid_url
                    && Button::new(Word::plain("Open link"))
                        .size(ControlSize::Sm)
                        .show(ui)
                        .clicked()
                {
                    ui.ctx()
                        .open_url(craft::egui::OpenUrl::new_tab(trimmed.clone()));
                }
            });
        }
        if save && editable {
            self.edit_metadata(vec![id], MetadataEdit::SourceUrl(trimmed));
        }
    }

    fn inspector_provenance_and_license(&mut self, ui: &mut Ui, asset_id: Uuid) {
        if self.library.is_none() {
            return;
        }
        let editable = self.idle() && self.browse.view != AssetView::Trash;
        let details = self.organization.assets.get(&asset_id);
        let provenance = details.and_then(|d| d.provenance.clone());
        let stored_license = details.map(|d| d.license.clone()).unwrap_or_default();

        ui.add_space(Env::of(ui).tokens.space.gap.section);
        Text::new(Word::plain("Provenance & License"))
            .role(TypeRole::SectionCaption)
            .shade(Shade::Muted)
            .show(ui);

        // Compact status badges row when C2PA, AI-generated, or License is present.
        let has_c2pa = provenance.as_ref().is_some_and(|p| p.has_c2pa);
        let is_ai = provenance.as_ref().is_some_and(|p| p.is_ai_generated);
        let has_license = !stored_license.license_id.trim().is_empty();
        if has_c2pa || is_ai || has_license {
            ui.horizontal_wrapped(|ui| {
                if let Some(ref prov) = provenance
                    && prov.has_c2pa
                {
                    let (label, tone) = match prov.c2pa_status {
                        assetcraft::C2paStatus::AiGenerated => ("C2PA · AI", Tone::Warn),
                        assetcraft::C2paStatus::Invalid => ("C2PA · Invalid", Tone::Bad),
                        assetcraft::C2paStatus::Present => ("C2PA", Tone::Accent),
                        assetcraft::C2paStatus::None => ("C2PA", Tone::Neutral),
                    };
                    Text::new(Word::plain(label))
                        .role(TypeRole::Caption)
                        .tone(tone)
                        .show(ui);
                }
                if let Some(ref prov) = provenance
                    && prov.is_ai_generated
                {
                    let label = if prov.ai_generator.is_empty() {
                        "AI-generated".to_owned()
                    } else {
                        format!("AI · {}", prov.ai_generator)
                    };
                    Text::new(label)
                        .role(TypeRole::Caption)
                        .tone(Tone::Warn)
                        .show(ui);
                }
                if has_license {
                    Text::new(stored_license.license_id.clone())
                        .role(TypeRole::Caption)
                        .tone(Tone::Accent)
                        .show(ui);
                }
            });
        }

        // Read-only provenance summary (C2PA + AI generation details).
        if let Some(ref prov) = provenance
            && !prov.is_empty()
        {
            let mut rows: Vec<(&str, String)> = Vec::new();
            if prov.has_c2pa {
                let status_label = match prov.c2pa_status {
                    assetcraft::C2paStatus::Present => "Present",
                    assetcraft::C2paStatus::AiGenerated => "AI-generated",
                    assetcraft::C2paStatus::Invalid => "Invalid / truncated",
                    assetcraft::C2paStatus::None => "None",
                };
                rows.push(("C2PA status", status_label.to_owned()));
            }
            if !prov.c2pa_generator.is_empty() {
                rows.push(("Claim generator", prov.c2pa_generator.clone()));
            }
            if !prov.c2pa_signer.is_empty() {
                rows.push(("Claimed signer", prov.c2pa_signer.clone()));
            }
            if !prov.c2pa_title.is_empty() {
                rows.push(("Credential title", prov.c2pa_title.clone()));
            }
            if !prov.ai_generator.is_empty() {
                rows.push(("AI generator", prov.ai_generator.clone()));
            }
            if !prov.ai_model.is_empty() {
                rows.push(("AI model", prov.ai_model.clone()));
            }
            if !prov.ai_seed.is_empty() {
                rows.push(("Seed", prov.ai_seed.clone()));
            }
            if let Some(steps) = prov.ai_steps {
                rows.push(("Steps", steps.to_string()));
            }
            if let Some(cfg) = prov.ai_cfg_scale {
                rows.push(("CFG scale", format!("{cfg:.1}")));
            }
            if !prov.ai_sampler.is_empty() {
                rows.push(("Sampler", prov.ai_sampler.clone()));
            }
            if !rows.is_empty() {
                property_table(ui, "Provenance", &rows);
            }
            if !prov.ai_prompt.is_empty() {
                ui.add_space(Env::of(ui).tokens.space.gap.tight);
                ui.horizontal(|ui| {
                    Text::new(Word::plain("Prompt"))
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .show(ui);
                    if Button::new(Word::plain("Copy prompt"))
                        .size(ControlSize::Sm)
                        .show(ui)
                        .clicked()
                    {
                        ui.ctx().copy_text(prov.ai_prompt.clone());
                        self.set_status(
                            Tone::Good,
                            "Prompt copied to clipboard".to_owned(),
                            Vec::new(),
                        );
                    }
                });
                SelectableText::new(Word::plain("Prompt"), &prov.ai_prompt).show(ui);
            }
            if !prov.ai_negative_prompt.is_empty() {
                Text::new(Word::plain("Negative prompt"))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                SelectableText::new(Word::plain("Negative prompt"), &prov.ai_negative_prompt)
                    .show(ui);
            }
        }

        // Editable per-asset license & rights form.
        if self
            .license_draft
            .as_ref()
            .is_none_or(|(current, _)| *current != asset_id)
        {
            self.license_draft = Some((asset_id, LicenseDraft::from_license(&stored_license)));
        }
        let Some((_, draft)) = &mut self.license_draft else {
            return;
        };

        ui.add_space(Env::of(ui).tokens.space.gap.tight);
        let preset_label = format!("License: {}", draft.preset);
        let preset_opener = Button::new(preset_label)
            .size(ControlSize::Sm)
            .popup(PopupKind::Menu)
            .enabled(editable)
            .show(ui);
        let _ = Menu::new(Word::plain("License preset"))
            .opened_by(&preset_opener, Trigger::Click)
            .show(ui, |ui, _| {
                for &preset in assetcraft::LICENSE_PRESETS {
                    if MenuItem::new(Word::plain(preset))
                        .check(draft.preset == preset)
                        .show(ui)
                        .ran
                    {
                        draft.preset = preset.to_owned();
                    }
                }
            });

        if draft.preset == "Custom" {
            TextField::new(
                Word::plain("Custom license"),
                Bind::bound(&mut draft.custom_license),
            )
            .id_salt(("license-custom", asset_id))
            .placeholder(Word::plain("SPDX or custom license ID"))
            .sizing(Sizing::FillWidth)
            .enabled(editable)
            .show(ui);
        }

        TextField::new(
            Word::plain("Author / Credit"),
            Bind::bound(&mut draft.author_credit),
        )
        .id_salt(("license-author", asset_id))
        .placeholder(Word::plain("Author or studio credit"))
        .sizing(Sizing::FillWidth)
        .enabled(editable)
        .show(ui);

        TextField::new(
            Word::plain("License URL"),
            Bind::bound(&mut draft.license_url),
        )
        .id_salt(("license-url", asset_id))
        .placeholder(Word::plain("https://…"))
        .sizing(Sizing::FillWidth)
        .enabled(editable)
        .show(ui);

        ui.horizontal_wrapped(|ui| {
            Text::new(Word::plain("Commercial use:"))
                .role(TypeRole::Caption)
                .shade(Shade::Muted)
                .show(ui);
            let comm_label = match draft.commercial_use {
                None => "Unspecified",
                Some(true) => "Allowed",
                Some(false) => "Restricted",
            };
            let comm_opener = Button::new(Word::plain(comm_label))
                .size(ControlSize::Sm)
                .popup(PopupKind::Menu)
                .enabled(editable)
                .show(ui);
            let _ = Menu::new(Word::plain("Commercial use"))
                .opened_by(&comm_opener, Trigger::Click)
                .show(ui, |ui, _| {
                    for (val, label) in [
                        (None, "Unspecified"),
                        (Some(true), "Allowed"),
                        (Some(false), "Restricted"),
                    ] {
                        if MenuItem::new(Word::plain(label))
                            .check(draft.commercial_use == val)
                            .show(ui)
                            .ran
                        {
                            draft.commercial_use = val;
                        }
                    }
                });
        });

        TextField::new(
            Word::plain("Rights notes"),
            Bind::bound(&mut draft.rights_notes),
        )
        .id_salt(("license-notes", asset_id))
        .placeholder(Word::plain("Usage restrictions or attribution notes"))
        .sizing(Sizing::FillWidth)
        .enabled(editable)
        .show(ui);

        let dirty = draft.is_dirty(&stored_license);
        let trimmed_url = draft.license_url.trim().to_owned();
        let valid_url = trimmed_url.starts_with("http://") || trimmed_url.starts_with("https://");
        let mut save_update: Option<assetcraft::LicenseUpdate> = None;
        if dirty || valid_url {
            ui.horizontal(|ui| {
                if dirty
                    && Button::new(Word::plain("Save license"))
                        .size(ControlSize::Sm)
                        .variant(Variant::PRIMARY)
                        .enabled(editable)
                        .show(ui)
                        .clicked()
                {
                    save_update = Some(assetcraft::LicenseUpdate {
                        license_id: Some(draft.effective_license_id()),
                        license_url: Some(draft.license_url.trim().to_owned()),
                        author_credit: Some(draft.author_credit.trim().to_owned()),
                        rights_notes: Some(draft.rights_notes.trim().to_owned()),
                        commercial_use: Some(draft.commercial_use),
                    });
                }
                if valid_url
                    && Button::new(Word::plain("Open license"))
                        .size(ControlSize::Sm)
                        .show(ui)
                        .clicked()
                {
                    ui.ctx()
                        .open_url(craft::egui::OpenUrl::new_tab(trimmed_url.clone()));
                }
            });
        }
        if let Some(update) = save_update
            && editable
            && let Some(library) = &self.library
        {
            let ctx = self.semantic_search_ctx();
            self.submit(
                Operation::UpdateLicense(
                    library.path.clone(),
                    vec![asset_id],
                    update,
                    self.browse.clone(),
                    ctx,
                ),
                Word::plain("Saving license…"),
            );
        }
    }

    fn viewing_tags_page(&self) -> bool {
        !self.browsing_files
            && self.library.is_some()
            && self.sidebar_selection == SidebarSelection::Tags
    }

    fn open_tag_manager(&mut self, ctx: &Context) {
        self.status = None;
        self.close_file_viewer();
        self.viewer_action(ViewerAction::Back, ctx);
        self.browsing_files = false;
        self.sidebar_selection = SidebarSelection::Tags;
        self.tag_editor_draft = None;
    }

    fn tags_workspace_toolbar(&mut self, ui: &mut Ui, room: Rect) {
        let idle = self.idle();
        let count = self.organization.tags.len();
        ui.scope_builder(
            UiBuilder::new()
                .id_salt("tags-toolbar")
                .max_rect(room)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(room));
                Text::new(Word::plain("All Tags"))
                    .role(TypeRole::BodyStrong)
                    .show(ui);
                Text::new(format!("{count}"))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if Button::new(Word::plain("New tag"))
                        .icon(IconSpec::svg(IconId::new("plus")))
                        .size(ControlSize::Sm)
                        .enabled(idle)
                        .show(ui)
                        .clicked()
                    {
                        self.status = None;
                        self.tag_editor_draft = Some(TagDraft::default());
                    }
                });
            },
        );
    }

    fn tags_page(&mut self, ui: &mut Ui) {
        let idle = self.idle();
        let mut open_new_tag = false;
        let mut edit_tag: Option<String> = None;
        let mut open_tag_view: Option<String> = None;
        Frame::new()
            .inner_margin(Margin::same(panel_padding(ui)))
            .show(ui, |ui| {
                if self.organization.tags.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(48.0);
                        Text::new(Word::plain("No tags in this library yet"))
                            .role(TypeRole::BodyStrong)
                            .show(ui);
                        ui.add_space(4.0);
                        Text::new(Word::plain(
                            "Create tags with colors, hierarchy, and aliases to organize your assets.",
                        ))
                        .shade(Shade::Muted)
                        .show(ui);
                        ui.add_space(12.0);
                        if Button::new(Word::plain("New tag"))
                            .icon(IconSpec::svg(IconId::new("plus")))
                            .variant(Variant::PRIMARY)
                            .enabled(idle)
                            .show(ui)
                            .clicked()
                        {
                            open_new_tag = true;
                        }
                    });
                    return;
                }
                let row_width = ui.available_width();
                craft::egui::ScrollArea::vertical()
                    .id_salt("tags-main-list")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_min_width(row_width);
                        for (tag, &uses) in &self.organization.tags {
                            let info = self.organization.tag_infos.get(tag);
                            let mut meta_parts = Vec::new();
                            if let Some(parent) = info.and_then(|i| i.parent.as_deref()) {
                                meta_parts.push(format!("↳ {parent}"));
                            }
                            if let Some(aliases) =
                                info.map(|i| &i.aliases).filter(|a| !a.is_empty())
                            {
                                meta_parts.push(aliases.join(", "));
                            }
                            let subtitle = meta_parts.join(" · ");
                            ui.push_id(("tags-page-row", tag), |ui| {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.set_min_width(row_width);
                                    Icon::new(tag_icon(&self.organization.tag_infos, tag))
                                        .size(ControlSize::Sm)
                                        .show(ui);
                                    let text_width = (row_width - 120.0).max(120.0);
                                    ui.vertical(|ui| {
                                        ui.set_min_width(text_width);
                                        ui.set_max_width(text_width);
                                        if Button::new(tag.clone())
                                            .variant(Variant::GHOST)
                                            .size(ControlSize::Sm)
                                            .enabled(idle)
                                            .show(ui)
                                            .clicked()
                                        {
                                            open_tag_view = Some(tag.clone());
                                        }
                                        if !subtitle.is_empty() {
                                            Text::new(subtitle)
                                                .role(TypeRole::Caption)
                                                .shade(Shade::Muted)
                                                .elide(Elide::End)
                                                .show(ui);
                                        }
                                    });
                                    ui.with_layout(
                                        craft::egui::Layout::right_to_left(
                                            craft::egui::Align::Center,
                                        ),
                                        |ui| {
                                            let trigger = chrome_icon("more", "Tag actions")
                                                .enabled(idle)
                                                .show(ui);
                                            let _ = Menu::new(Word::plain("Tag actions"))
                                                .opened_by(&trigger, Trigger::Click)
                                                .show(ui, |ui, _| {
                                                    if MenuItem::new(Word::plain("Edit…"))
                                                        .icon(IconSpec::svg(IconId::new("pencil")))
                                                        .enabled(idle)
                                                        .show(ui)
                                                        .ran
                                                    {
                                                        edit_tag = Some(tag.clone());
                                                    }
                                                    if MenuItem::new(Word::plain("View assets"))
                                                        .icon(IconSpec::svg(IconId::new("search")))
                                                        .enabled(idle)
                                                        .show(ui)
                                                        .ran
                                                    {
                                                        open_tag_view = Some(tag.clone());
                                                    }
                                                });
                                            Text::new(uses.to_string())
                                                .role(TypeRole::Caption)
                                                .shade(Shade::Muted)
                                                .show(ui);
                                        },
                                    );
                                });
                                ui.add_space(4.0);
                                Divider::horizontal().show(ui);
                            });
                        }
                    });
            });
        if open_new_tag {
            self.status = None;
            self.tag_editor_draft = Some(TagDraft::default());
        } else if let Some(tag) = edit_tag {
            self.status = None;
            self.tag_editor_draft = Some(TagDraft::from_tag(&tag, &self.organization.tag_infos));
        } else if let Some(tag) = open_tag_view {
            self.navigate_to(AssetView::Tag(tag), ui.ctx());
        }
    }

    fn workspace_header(&mut self, ui: &mut Ui) {
        let available = ui.available_rect_before_wrap();
        let env = Env::of(ui);
        let control = env.tokens.size.control.md;
        let icon_side = (env.tokens.size.icon.md * 1.25).min(control);
        let spacing = ui.spacing().item_spacing.x;
        let viewed = if self.browsing_files {
            None
        } else {
            self.viewed_position()
        };
        let file_viewing = self.browsing_files && self.files.open_file.is_some();

        let icon_width = self.app_icon.as_ref().map_or(0.0, |_| icon_side + spacing);
        let nav_right = (available.left() + icon_width + control).min(available.right());
        let nav_rect = Rect::from_min_max(
            available.min,
            craft::egui::pos2(nav_right, available.bottom()),
        );
        ui.scope_builder(
            UiBuilder::new()
                .id_salt("nav-header")
                .max_rect(nav_rect)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                if let Some(icon) = &self.app_icon {
                    let (rect, _) = ui.allocate_exact_size(
                        craft::egui::vec2(icon_side, icon_side),
                        craft::egui::Sense::hover(),
                    );
                    ui.painter().image(
                        icon.id(),
                        rect,
                        Rect::from_min_max(craft::egui::Pos2::ZERO, craft::egui::pos2(1.0, 1.0)),
                        craft::egui::Color32::WHITE,
                    );
                }
                self.sidebar_button(ui, Sidebar::Navigation);
            },
        );

        let right_controls_width = control * 2.0 + spacing;
        let inspector_left = (available.right() - right_controls_width).max(nav_right);
        let toolbar_left = (nav_right + spacing).min(inspector_left);
        let toolbar_right = (inspector_left - spacing).max(toolbar_left);
        let rect = Rect::from_min_max(
            craft::egui::pos2(toolbar_left, available.top()),
            craft::egui::pos2(toolbar_right, available.bottom()),
        );
        if let Some(at) = viewed {
            let writable = self.can_write_comment();
            let (position, count) = self
                .asset_navigation(self.rows[at].asset.id)
                .unwrap_or((0, 1));
            ui.scope_builder(
                UiBuilder::new().id_salt("viewer-toolbar").max_rect(rect),
                |ui| {
                    ui.set_clip_rect(ui.clip_rect().intersect(rect));
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        if let Some(action) = self.viewer.header(
                            ui,
                            &self.rows[at].asset.display_name,
                            position,
                            count,
                            writable,
                        ) {
                            self.viewer_action(action, ui.ctx());
                        }
                    });
                },
            );
        } else if file_viewing {
            ui.scope_builder(
                UiBuilder::new()
                    .id_salt("file-viewer-toolbar")
                    .max_rect(rect),
                |ui| {
                    ui.set_clip_rect(ui.clip_rect().intersect(rect));
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        if let Some(action) = self.file_viewer_header(ui) {
                            self.file_viewer_action(action);
                        }
                    });
                },
            );
        } else if self.browsing_files {
            self.file_workspace_toolbar(ui, rect);
        } else if self.viewing_tags_page() {
            self.tags_workspace_toolbar(ui, rect);
        } else {
            self.workspace_toolbar(ui, rect);
        }
        let inspector_rect = Rect::from_min_max(
            craft::egui::pos2(inspector_left, available.top()),
            available.max,
        );
        ui.scope_builder(
            UiBuilder::new()
                .id_salt("inspector-header")
                .max_rect(inspector_rect)
                .layout(Layout::right_to_left(Align::Center)),
            |ui| {
                self.sidebar_button(ui, Sidebar::Inspector);
                let shortcut_hint = if cfg!(target_os = "macos") {
                    "Preferences (Cmd+,)"
                } else {
                    "Preferences (Ctrl+,)"
                };
                if IconButton::new(IconSpec::svg(IconId::new("settings")))
                    .id_salt("header-preferences-button")
                    .label(Word::plain("Preferences"))
                    .tooltip(Word::plain(shortcut_hint))
                    .show(ui)
                    .clicked()
                {
                    self.open_preferences(None);
                }
            },
        );
    }

    fn asset_navigation(&self, id: Uuid) -> Option<(usize, usize)> {
        if self.display == DisplayMode::List {
            let entries = self.asset_grid.direct_entries();
            let position = entries.iter().position(|entry| entry.asset() == Some(id))?;
            Some((position, entries.len()))
        } else {
            Some((
                *self.asset_grid.visible_positions.get(&id)?,
                self.asset_grid.visible_assets.len(),
            ))
        }
    }

    fn viewed_position(&self) -> Option<usize> {
        self.positions.get(&self.viewer.asset()?).copied()
    }

    fn can_write_comment(&self) -> bool {
        self.idle() && self.browse.view != AssetView::Trash && !self.closing
    }

    fn managed_preview(&self, asset: &Asset) -> Option<ManagedPreview> {
        let library = self.library.as_ref()?;
        asset.managed_compound.then(|| ManagedPreview {
            catalog: library.path.clone(),
            asset: asset.id,
        })
    }

    fn open_asset(&mut self, at: usize, ctx: &Context) {
        let asset = &self.rows[at].asset;
        if let Some(preview) = self.managed_preview(asset) {
            if self.idle() {
                self.submit(
                    Operation::PrepareManagedPreview(preview, false),
                    Word::plain("Preparing preview…"),
                );
            }
        } else {
            self.show_asset(at, asset.path.clone());
        }
        ctx.request_repaint();
    }

    fn reveal_library_asset(&mut self, at: usize) {
        let asset = &self.rows[at].asset;
        if let Some(preview) = self.managed_preview(asset) {
            self.submit(
                Operation::PrepareManagedPreview(preview, true),
                Word::plain("Preparing files…"),
            );
        } else {
            self.reveal_file(asset.path.clone());
        }
    }

    fn show_asset(&mut self, at: usize, path: PathBuf) {
        let Some(library) = &self.library else { return };
        let row = &self.rows[at];
        let Some((position, count)) = self.asset_navigation(row.asset.id) else {
            return;
        };
        self.viewer.open(
            path,
            &row.asset.display_name,
            Some(row.asset.format),
            Some((row.asset.id, library.path.clone())),
        );
        self.announcement = Some(format!(
            "{} · {} / {}",
            row.asset.display_name,
            position + 1,
            count
        ));
    }

    fn viewer_action(&mut self, action: ViewerAction, ctx: &Context) {
        let Some(at) = self.viewed_position() else {
            return;
        };
        let Some((position, _)) = self.asset_navigation(self.rows[at].asset.id) else {
            return;
        };
        let next = match action {
            ViewerAction::ToggleCommentTool => {
                if self.can_write_comment() {
                    self.viewer.toggle_comment_tool();
                }
                ctx.request_repaint();
                return;
            }
            ViewerAction::AddTimedComment => {
                if self.can_write_comment() {
                    self.viewer.start_timed_comment();
                }
                ctx.request_repaint();
                return;
            }
            ViewerAction::EditComment(edit) => {
                if self.can_write_comment()
                    && let Some(library) = &self.library
                {
                    self.viewer.set_saving_comment();
                    self.submit(
                        Operation::EditComment(library.path.clone(), self.rows[at].asset.id, edit),
                        Word::plain("Updating comment…"),
                    );
                }
                return;
            }
            ViewerAction::Back => {
                self.viewer.close();
                self.restore_grid_focus = true;
                self.announcement = Some(Word::plain("Library").english.to_owned());
                ctx.request_repaint();
                return;
            }
            ViewerAction::OpenExternal => {
                if self.idle()
                    && let Some(path) = self.viewer.path()
                {
                    let operation = if let Some(library) = &self.library
                        && library.library.kind == LibraryKind::Managed
                    {
                        Operation::OpenManagedAsset(
                            library.path.clone(),
                            self.rows[at].asset.id,
                            path.to_path_buf(),
                        )
                    } else {
                        Operation::OpenFile(path.to_path_buf())
                    };
                    self.submit(operation, Word::plain("Opening file…"));
                }
                return;
            }
            ViewerAction::PickSubtitle => {
                self.open_subtitle_picker();
                return;
            }
            ViewerAction::OpenSubtitleSettings => {
                self.open_preferences(Some("general"));
                return;
            }
            ViewerAction::UpdateSubtitlePreferences(prefs) => {
                self.subtitles = prefs;
                desktop_recents::set_subtitle_preferences(prefs);
                self.viewer.set_subtitle_preferences(prefs);
                return;
            }
            ViewerAction::Previous => position.checked_sub(1),
            ViewerAction::Next => Some(position + 1),
        };
        let next = next.and_then(|index| {
            if self.display == DisplayMode::List {
                self.asset_grid.direct_entries().get(index)?.asset()
            } else {
                self.asset_grid.visible_assets.get(index).copied()
            }
        });
        if let Some(next) = next
            && let Some(&at) = self.positions.get(&next)
        {
            self.open_asset(at, ctx);
        }
    }

    fn viewer_status(&mut self, ui: &mut Ui) {
        let pad = panel_padding(ui);
        Frame::new()
            .inner_margin(Margin::symmetric(pad, 0))
            .show(ui, |ui| {
                self.viewer.status(ui);
            });
    }

    fn active_sidebar_library(&self) -> Option<&OpenLibrary> {
        self.library.as_ref().filter(|_| !self.library_list_open)
    }

    fn library_section(&mut self, ui: &mut Ui) {
        let active = self.active_sidebar_library();
        let list_visible = active.is_none();
        let appearance = active.map(|library| library.library.appearance.clone());
        let reveal_folder = match active {
            Some(library) => library.path.parent().map(std::path::Path::to_path_buf),
            None => default_library_location(),
        };
        let idle = self.catalog_idle();
        let file_manager_idle = self.file_manager_idle();
        let mut action = None;
        let mut show_list = false;
        let ai_enabled = !self.disable_all_ai;
        let auto_ocr = self.auto_ocr;
        let hover_preview = self.hover_preview;
        let semantic_perf = self.semantic_perf;
        let semantic_loaded =
            self.background_jobs.shared_semantic_engine().memory_state() == Some(true);
        let shown = Section::new(Word::plain("Library"))
            .id_salt("sidebar-library")
            .controls(|ui, _| {
                action = ui
                    .push_id(("library-dropdown", list_visible), |ui| {
                        library_dropdown(
                            ui,
                            appearance.as_ref(),
                            file_manager_idle,
                            idle,
                            reveal_folder.as_deref(),
                            ai_enabled,
                            auto_ocr,
                            hover_preview,
                            semantic_perf,
                            semantic_loaded,
                        )
                    })
                    .inner;
                if !list_visible && chrome_icon("list", "All libraries").show(ui).clicked() {
                    show_list = true;
                }
            })
            .show(ui, |ui, _| {
                if list_visible {
                    self.library_list(ui);
                } else if self.library.is_some() {
                    self.library_views(ui);
                }
            });
        let library_rect = shown.response.rect;
        if self.can_import()
            && let Some(files) = drag::active::<DraggedFiles>(ui.ctx())
        {
            let pointer = ui.ctx().input(|input| input.pointer.latest_pos());
            let hovered = pointer.is_some_and(|at| library_rect.contains(at));
            if hovered {
                let env = Env::of(ui);
                ui.painter().rect_stroke(
                    library_rect,
                    UiTokens::corner(env.tokens.shape.radius.panel),
                    craft::egui::Stroke::new(
                        2.0,
                        craft::egui::Color32::from(craft::theme::Srgba::from(
                            env.tokens.color.accent.strong,
                        )),
                    ),
                    craft::egui::StrokeKind::Inside,
                );
            }
            if hovered && ui.ctx().input(|input| input.pointer.any_released()) {
                self.import_files(files.paths.clone());
            }
        }
        if show_list {
            self.library_list_open = true;
            if let Some(library) = &self.library {
                self.sidebar_selection = SidebarSelection::Library(library.path.clone());
            }
        }
        if let Some(action) = action {
            self.apply_library_menu(action, ui.ctx());
        }
        if self.library.is_none() || self.library_list_open {
            return;
        }
        let idle = self.catalog_idle();
        let mut add_smart = false;
        let _ = Section::new(Word::plain("Smart Folders"))
            .id_salt("sidebar-smart-folders")
            .initially_open(false)
            .controls(|ui, _| {
                add_smart = chrome_icon("plus", "New smart folder").show(ui).clicked();
            })
            .show(ui, |ui, _| self.smart_folders_list(ui));
        if add_smart && idle {
            self.smart_folder_draft = Some(SmartFolderDraft::new_blank());
        }
        let parent = self.browse.category();
        let label = if parent.is_some() {
            "New subcategory"
        } else {
            "New category"
        };
        let mut add = false;
        let _ = Section::new(Word::plain("Categories"))
            .id_salt("sidebar-categories")
            .controls(|ui, _| {
                add = chrome_icon("plus", label).show(ui).clicked();
            })
            .show(ui, |ui, _| self.category_tree(ui));
        if add && idle {
            self.start_category(parent);
        }
    }

    fn apply_library_menu(&mut self, action: LibraryMenuAction, ctx: &Context) {
        match action {
            LibraryMenuAction::Reveal(folder) => self.browse_directory(folder),
            LibraryMenuAction::RevealDefault(folder) => match std::fs::create_dir_all(&folder) {
                Ok(()) => self.browse_directory(folder),
                Err(error) => self.failure(format!("Could not open {}: {error}", folder.display())),
            },
            LibraryMenuAction::Create => self.open_create_library(ctx),
            LibraryMenuAction::Open => self.open_picker(),
            LibraryMenuAction::OpenFolder => self.pick(
                Pick::OpenLibraryFolder,
                PickRequest::folder("import-library-folder").title("Import library folder"),
            ),
            LibraryMenuAction::SetAppearance(appearance) => {
                if let Some(library) = self.active_sidebar_library() {
                    let path = library.path.clone();
                    self.submit(
                        Operation::SetLibraryAppearance(path, appearance),
                        Word::plain("Saving library appearance…"),
                    );
                }
            }
            LibraryMenuAction::ImportEagleLibrary => self.pick(
                Pick::ImportEagleLibrary,
                PickRequest::folder("import-eagle-library")
                    .title("Import Eagle library (.library)"),
            ),
            LibraryMenuAction::ImportEaglePack => self.pick(
                Pick::ImportEaglePack,
                PickRequest::open("import-eagle-pack").title("Import Eagle pack (.eaglepack)"),
            ),
            LibraryMenuAction::Reindex => {
                if let Some(library) = self.active_sidebar_library() {
                    let path = library.path.clone();
                    let name = library.library.name.clone();
                    self.background_jobs
                        .enqueue(path, name, IncrementalTask::IndexMetadata, true);
                }
            }
            LibraryMenuAction::RunOcr => {
                if let Some(library) = self.active_sidebar_library() {
                    let path = library.path.clone();
                    let name = library.library.name.clone();
                    self.request_library_ocr(path, name, false);
                }
            }
            LibraryMenuAction::ToggleAutoOcr => {
                self.auto_ocr = !self.auto_ocr;
                desktop_recents::set_auto_ocr_enabled(self.auto_ocr);
                if self.auto_ocr
                    && assetcraft::ocrs_model_status().installed
                    && let Some(library) = &self.library
                {
                    self.background_jobs.enqueue(
                        library.path.clone(),
                        library.library.name.clone(),
                        IncrementalTask::Ocr,
                        false,
                    );
                }
            }
            LibraryMenuAction::ToggleHoverPreview => {
                self.hover_preview = !self.hover_preview;
                desktop_recents::set_hover_preview_enabled(self.hover_preview);
                self.previews.set_hover_preview_enabled(self.hover_preview);
                ctx.request_repaint();
            }
            LibraryMenuAction::RunSemantic => {
                if let Some(library) = self.active_sidebar_library() {
                    let path = library.path.clone();
                    let name = library.library.name.clone();
                    self.request_library_semantic(path, name, false);
                }
            }
            LibraryMenuAction::ReindexSemantic => {
                if let Some(library) = self.active_sidebar_library() {
                    let path = library.path.clone();
                    let name = library.library.name.clone();
                    self.request_library_semantic(path, name, true);
                }
            }
            LibraryMenuAction::ManageSemanticModels => {
                self.open_preferences(Some("semantic"));
            }
            LibraryMenuAction::SetSemanticPerf(perf) => {
                self.set_semantic_perf(perf);
            }
            LibraryMenuAction::UnloadSemanticModels => {
                self.background_jobs.shared_semantic_engine().unload();
                self.set_status(
                    Tone::Good,
                    "Semantic AI models unloaded from RAM".to_owned(),
                    Vec::new(),
                );
            }
            LibraryMenuAction::FindDuplicates => {
                if let Some(library) = self.active_sidebar_library() {
                    let path = library.path.clone();
                    let name = library.library.name.clone();
                    let kind = assetcraft::DuplicateKind::ExactSha256;
                    self.duplicates = Some(DuplicatesState::new(path.clone(), name, kind));
                    self.submit(
                        Operation::FindDuplicates(path, kind),
                        Word::plain("Scanning duplicates…"),
                    );
                }
            }
            LibraryMenuAction::WatchFolders => {
                if let Some(library) = self.active_sidebar_library() {
                    let path = library.path.clone();
                    let name = library.library.name.clone();
                    self.watch_folders_dialog = Some(
                        desktop_watch_folders::WatchFoldersDialogState::new(path.clone(), name),
                    );
                    self.submit(
                        Operation::ListWatchFolders(path),
                        Word::plain("Loading watched folders…"),
                    );
                }
            }
            LibraryMenuAction::ManageExtensions => {
                self.reload_extensions_registry();
                self.extensions_dialog = Some(desktop_extensions::ExtensionsManagerDialog::open());
            }
            LibraryMenuAction::BrowseExtensionSources => {
                self.reload_extensions_registry();
                if let Some(library) = self.active_sidebar_library() {
                    let path = library.path.clone();
                    let id = library.library.id;
                    let kind = library.library.kind;
                    self.extension_sources_dialog =
                        Some(desktop_extensions::ExtensionSourcesDialog::new(
                            path,
                            id,
                            kind,
                            &self.extensions_registry,
                        ));
                }
            }
        }
    }

    fn library_list(&mut self, ui: &mut Ui) {
        if self.recents.is_empty() {
            Text::new(Word::plain("No libraries yet"))
                .shade(Shade::Muted)
                .show(ui);
            return;
        }
        let selection = match &self.sidebar_selection {
            SidebarSelection::Library(path)
                if self
                    .recents
                    .iter()
                    .any(|entry| entry.path() == path.as_path()) =>
            {
                Selection::single(path.clone())
            }
            _ => Selection::default(),
        };
        let (events, menu, response) = {
            let entries: Vec<_> = self.recents.iter().collect();
            let source = keyed(&entries, |entry| entry.path().to_path_buf())
                .with_text(|entry| Cow::Borrowed(entry.name.as_str()));
            let rows = List::new(Word::plain("Libraries"))
                .select(SelectMode::Single)
                .activate(ActivateOn::DoubleClick)
                .selection(Bind::given(selection))
                .sizing(Sizing::FillWidth)
                .natural_height(true)
                .show_items(ui, &source, &mut |path, _| {
                    let Some(entry) = self
                        .recents
                        .iter()
                        .find(|entry| entry.path() == path.as_path())
                    else {
                        return ListRow::new("");
                    };
                    ListRow::new(entry.name.clone())
                        .tooltip(entry.path().display().to_string())
                        .icon(appearance_icon(&entry.appearance))
                });
            (rows.events, rows.menu, rows.response)
        };
        let mut open = None;
        let mut remove = None;
        let mut delete = None;
        let mut convert = None;
        let mut reveal = None;
        let mut reindex: Option<(PathBuf, String)> = None;
        let mut run_ocr: Option<(PathBuf, String)> = None;
        let mut find_duplicates: Option<(PathBuf, String)> = None;
        let mut watch_folders: Option<(PathBuf, String)> = None;
        if let Some(request) = menu {
            self.library_menu_target = Some(request.key);
        }
        if let Some(path) = self.library_menu_target.clone() {
            let shown = Menu::context(Word::plain("Library"), &response).show(ui, |ui, _| {
                if MenuItem::new(Word::plain("Show library"))
                    .enabled(self.catalog_idle())
                    .icon(IconSpec::svg(IconId::new("folder_open")))
                    .show(ui)
                    .ran
                {
                    open = Some(path.clone());
                }
                if let Some(folder) = path.parent()
                    && MenuItem::new(SHOW_IN_FILE_MANAGER)
                        .enabled(self.file_manager_idle())
                        .show(ui)
                        .ran
                {
                    reveal = Some(folder.to_path_buf());
                }
                if MenuItem::new(Word::plain("Re-index library"))
                    .icon(IconSpec::svg(IconId::new("refresh")))
                    .enabled(!self.background_jobs.is_active())
                    .show(ui)
                    .ran
                {
                    let name = self
                        .recents
                        .iter()
                        .find(|entry| entry.path() == path)
                        .map_or_else(|| "Library".to_owned(), |entry| entry.name.clone());
                    reindex = Some((path.clone(), name));
                }
                if !self.disable_all_ai
                    && MenuItem::new(Word::plain("Run OCR on library"))
                        .icon(IconSpec::svg(IconId::new("search")))
                        .show(ui)
                        .ran
                {
                    let name = self
                        .recents
                        .iter()
                        .find(|entry| entry.path() == path)
                        .map_or_else(|| "Library".to_owned(), |entry| entry.name.clone());
                    run_ocr = Some((path.clone(), name));
                }
                if MenuItem::new(Word::plain("Find duplicates…"))
                    .icon(IconSpec::svg(IconId::new("search")))
                    .enabled(self.catalog_idle())
                    .show(ui)
                    .ran
                {
                    let name = self
                        .recents
                        .iter()
                        .find(|entry| entry.path() == path)
                        .map_or_else(|| "Library".to_owned(), |entry| entry.name.clone());
                    find_duplicates = Some((path.clone(), name));
                }
                if MenuItem::new(Word::plain("Watched Folders…"))
                    .icon(IconSpec::svg(IconId::new("folder_open")))
                    .enabled(self.catalog_idle())
                    .show(ui)
                    .ran
                {
                    let name = self
                        .recents
                        .iter()
                        .find(|entry| entry.path() == path)
                        .map_or_else(|| "Library".to_owned(), |entry| entry.name.clone());
                    watch_folders = Some((path.clone(), name));
                }
                if self
                    .recents
                    .iter()
                    .any(|entry| entry.path() == path && entry.kind == LibraryKind::Linked)
                    && MenuItem::new(Word::plain("Convert to Managed…"))
                        .enabled(self.can_schedule_conversion(&path))
                        .show(ui)
                        .ran
                {
                    convert = Some(path.clone());
                }
                if MenuItem::new(Word::plain("Remove library from list"))
                    .enabled(self.catalog_idle())
                    .icon(IconSpec::svg(IconId::new("trash")))
                    .show(ui)
                    .ran
                {
                    remove = Some(path.clone());
                }
                if MenuItem::new(Word::plain("Delete"))
                    .icon(IconSpec::svg(IconId::new("trash")))
                    .enabled(
                        self.catalog_idle()
                            && cfg!(any(target_os = "linux", target_os = "macos", windows))
                            && !self
                                .pending_notes
                                .keys()
                                .any(|(catalog, _)| catalog == &path),
                    )
                    .show(ui)
                    .ran
                {
                    delete = Some(path.clone());
                }
            });
            if shown.output.closed.is_some()
                || reveal.is_some()
                || open.is_some()
                || reindex.is_some()
                || find_duplicates.is_some()
                || watch_folders.is_some()
                || convert.is_some()
                || remove.is_some()
                || delete.is_some()
            {
                self.library_menu_target = None;
            }
        }
        let mut activated = None;
        for event in events {
            match event {
                CollectionEvent::Activate(path) => activated = Some(path),
                CollectionEvent::Picked { key, .. } => {
                    self.sidebar_selection = SidebarSelection::Library(key);
                }
                CollectionEvent::Selection {
                    change: SelectionChange::Set(items),
                    ..
                } => {
                    if let Some(path) = items.last() {
                        self.sidebar_selection = SidebarSelection::Library(path.clone());
                    }
                }
                _ => {}
            }
        }
        if let Some(path) = activated {
            open = Some(path);
        }
        if let Some(folder) = reveal {
            self.browse_directory(folder);
        } else if let Some((path, name)) = reindex {
            self.background_jobs
                .enqueue(path, name, IncrementalTask::IndexMetadata, true);
        } else if let Some((path, name)) = run_ocr {
            self.request_library_ocr(path, name, false);
        } else if let Some((path, name)) = find_duplicates {
            let kind = assetcraft::DuplicateKind::ExactSha256;
            self.duplicates = Some(DuplicatesState::new(path.clone(), name, kind));
            self.submit(
                Operation::FindDuplicates(path, kind),
                Word::plain("Scanning duplicates…"),
            );
        } else if let Some((path, name)) = watch_folders {
            self.watch_folders_dialog = Some(desktop_watch_folders::WatchFoldersDialogState::new(
                path.clone(),
                name,
            ));
            self.submit(
                Operation::ListWatchFolders(path),
                Word::plain("Loading watched folders…"),
            );
        } else if let Some(path) = convert {
            self.trash_conversion_originals = false;
            self.convert_library = Some(path);
            self.conversion_location = None;
        } else if let Some(path) = delete {
            self.delete_library = Some(path);
        } else if let Some(path) = remove {
            self.submit(
                Operation::ForgetLibrary(path),
                Word::plain("Removing library…"),
            );
        } else if let Some(path) = open {
            self.choose_library(path);
        }
    }

    fn choose_library(&mut self, path: PathBuf) {
        if !self.catalog_idle() {
            return;
        }
        if !self.library_needs_reload
            && self
                .library
                .as_ref()
                .is_some_and(|library| library.path == path)
        {
            self.close_file_viewer();
            self.browsing_files = false;
            self.library_list_open = false;
            self.sidebar_selection = SidebarSelection::View(self.browse.view.clone());
        } else {
            self.sidebar_selection = SidebarSelection::Library(path.clone());
            self.submit(Operation::Open(path), Word::plain("Importing library…"));
        }
    }

    fn view_title(&self) -> String {
        match &self.browse.view {
            AssetView::Category(id) => self
                .categories
                .iter()
                .find(|category| category.id == *id)
                .map(|category| category_path(&self.categories, category))
                .unwrap_or_else(|| "Category".to_owned()),
            AssetView::Tag(tag) => tag.clone(),
            AssetView::SmartFolder(id) => self
                .organization
                .smart_folders
                .iter()
                .find(|sf| sf.id == *id)
                .map(|sf| sf.name.clone())
                .unwrap_or_else(|| "Smart folder".to_owned()),
            view => NAVIGATION_ITEMS
                .iter()
                .find(|(candidate, _, _)| candidate.as_ref() == Some(view))
                .map_or_else(|| "Library".to_owned(), |(_, name, _)| (*name).to_owned()),
        }
    }

    fn display_control(&mut self, ui: &mut Ui) {
        let (icon, label) = match self.display {
            DisplayMode::Justified => ("layout_grid", "View: Justified"),
            DisplayMode::Grid => ("grid", "View: Grid"),
            DisplayMode::List => ("list", "View: List"),
        };
        let opener = chrome_icon(icon, label)
            .popup(PopupKind::Menu)
            .popup_mark(PopupMark::Menu)
            .show(ui);
        let _ = Menu::new(Word::plain("View"))
            .opened_by(&opener, Trigger::Click)
            .show(ui, |ui, _| {
                for (mode, item_icon, title) in [
                    (DisplayMode::Justified, "layout_grid", "Justified"),
                    (DisplayMode::Grid, "grid", "Grid"),
                    (DisplayMode::List, "list", "List"),
                ] {
                    if MenuItem::new(Word::plain(title))
                        .icon(IconSpec::svg(IconId::new(item_icon)))
                        .check(self.display == mode)
                        .show(ui)
                        .ran
                    {
                        self.display = mode;
                    }
                }
            });
    }

    fn workspace_toolbar(&mut self, ui: &mut Ui, room: Rect) {
        let env = Env::of(ui);
        let tight = env.tokens.space.gap.tight;
        let group_gap = env.tokens.space.gap.row;
        let control = env.tokens.size.control.md;
        let rail = env.tokens.size.rail.width;

        // Mirror the File Manager header:
        // Left: view title + Add files; Center: search bar + Search by image + Filters; Right: View + Sort.
        let left_width = (rail * 2.4).min((room.width() * 0.28).max(0.0));
        let right_width = (control * 3.5 + tight * 2.0).min((room.width() * 0.25).max(0.0));
        let left = Rect::from_min_max(
            room.min,
            craft::egui::pos2((room.left() + left_width).min(room.right()), room.bottom()),
        );
        let right = Rect::from_min_max(
            craft::egui::pos2((room.right() - right_width).max(left.right()), room.top()),
            room.max,
        );
        let center_left = (left.right() + group_gap).min(right.left());
        let center_right = (right.left() - group_gap).max(center_left);
        let center = Rect::from_min_max(
            craft::egui::pos2(center_left, room.top()),
            craft::egui::pos2(center_right, room.bottom()),
        );

        ui.scope_builder(
            UiBuilder::new()
                .id_salt("view-title")
                .max_rect(left)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(left));
                ui.spacing_mut().item_spacing.x = tight;
                Text::new(self.view_title())
                    .role(TypeRole::BodyStrong)
                    .elide(Elide::Middle)
                    .show(ui);
                self.add_button(ui);
            },
        );

        let idle = self.idle();
        let mut next = self.browse.clone();
        let mut submitted = false;
        let mut search_by_image = false;
        let mut open_custom_color = false;
        let mut save_smart_folder = false;
        let prev_search_mode = self.semantic_search_mode;
        let ai_enabled = !self.disable_all_ai;
        let search_buttons_w = if ai_enabled {
            control * 2.5 + tight * 2.0
        } else {
            control * 1.5 + tight
        };
        let inline_search = center.width() >= 96.0 + search_buttons_w;

        ui.scope_builder(
            UiBuilder::new()
                .id_salt("library-search")
                .max_rect(center)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(center));
                ui.spacing_mut().item_spacing.x = tight;
                if inline_search {
                    let search_w = (center.width() - search_buttons_w).max(0.0);
                    submitted = self.search_field(ui, search_w, idle);
                    if ai_enabled
                        && chrome_icon("image", "Search by image…")
                            .selected(self.similar_label.is_some())
                            .enabled(idle)
                            .show(ui)
                            .clicked()
                    {
                        search_by_image = true;
                    }
                }
                let filters = chrome_icon("funnel", "Filters")
                    .selected(next.filters != Filters::default() || self.color_filter_open)
                    .popup(PopupKind::Menu)
                    .popup_mark(PopupMark::Menu)
                    .enabled(idle)
                    .show(ui);
                let can_save_smart_folder = next.filters != Filters::default()
                    || !self.query.trim().is_empty()
                    || self.browse.view == AssetView::Favorites
                    || self.browse.view == AssetView::Untagged;
                let _ = Menu::new(Word::plain("Filters"))
                    .opened_by(&filters, Trigger::Click)
                    .show(ui, |ui, _| {
                        if !inline_search {
                            submitted |= self.search_field(ui, rail * 4.0, idle);
                            Divider::horizontal().show(ui);
                        }
                        filter_menu(
                            ui,
                            &mut next.filters,
                            &self.organization.tags,
                            &self.organization.licenses,
                            &mut open_custom_color,
                            can_save_smart_folder,
                            &mut save_smart_folder,
                            ai_enabled,
                            &mut self.semantic_search_mode,
                            &mut search_by_image,
                        );
                    });
                let mut close_color_popover = false;
                let _ = Popover::new(
                    Word::plain("Custom color filter"),
                    Bind::bound(&mut self.color_filter_open),
                )
                .opened_by(&filters)
                .show(ui, |ui, _| {
                    let _ = ColorPicker::new(
                        Word::plain("Custom color"),
                        Bind::bound(&mut self.custom_color_draft).policy(EditPolicy::WriteThrough),
                    )
                    .show(ui);
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if Button::new(Word::plain("Apply color"))
                            .size(ControlSize::Sm)
                            .show(ui)
                            .clicked()
                        {
                            let c = self.custom_color_draft.color;
                            let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                            next.filters.color = Some([to_u8(c.r), to_u8(c.g), to_u8(c.b)]);
                            close_color_popover = true;
                        }
                        if next.filters.color.is_some()
                            && Button::new(Word::plain("Clear"))
                                .size(ControlSize::Sm)
                                .show(ui)
                                .clicked()
                        {
                            next.filters.color = None;
                            close_color_popover = true;
                        }
                    });
                });
                if close_color_popover {
                    self.color_filter_open = false;
                }
            },
        );

        let mut reshuffle = false;
        ui.scope_builder(
            UiBuilder::new()
                .id_salt("search")
                .max_rect(right)
                .layout(Layout::right_to_left(Align::Center)),
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(right));
                ui.spacing_mut().item_spacing.x = tight;
                let sort = chrome_icon("sort_ascending", "Sort")
                    .selected(next.order != AssetOrder::ViewDefault)
                    .popup(PopupKind::Menu)
                    .popup_mark(PopupMark::Menu)
                    .enabled(idle)
                    .show(ui);
                let _ = Menu::new(Word::plain("Sort"))
                    .opened_by(&sort, Trigger::Click)
                    .show(ui, |ui, _| {
                        order_menu(ui, &mut next.order, &mut reshuffle);
                    });
                self.display_control(ui);
            },
        );
        if reshuffle {
            next.shuffle = Uuid::new_v4();
        }

        let search_mode_changed = self.semantic_search_mode != prev_search_mode;
        if search_mode_changed {
            desktop_recents::set_semantic_search_mode(self.semantic_search_mode);
        }
        if search_by_image && idle {
            self.pick(
                Pick::SearchByImage,
                PickRequest::open("search-by-image").title("Choose an image to match"),
            );
        }
        if save_smart_folder && idle {
            let mut browse_for_draft = next.clone();
            browse_for_draft.query = self.query.clone();
            self.smart_folder_draft = Some(SmartFolderDraft::from_browse(&browse_for_draft));
        }
        if open_custom_color {
            if let Some([r, g, b]) = next.filters.color {
                self.custom_color_draft = PickedColor::rgb(craft::theme::Srgba::rgb(
                    f32::from(r) / 255.0,
                    f32::from(g) / 255.0,
                    f32::from(b) / 255.0,
                ));
            }
            self.color_filter_open = true;
        }
        if submitted {
            next.query.clone_from(&self.query);
        }
        if idle
            && (submitted
                || next != self.browse
                || (search_mode_changed && !next.query.trim().is_empty()))
            && let Some(library) = &self.library
        {
            let ctx = self.semantic_search_ctx();
            self.submit(
                Operation::Find(library.path.clone(), next, ctx, false),
                Word::plain("Searching…"),
            );
        }
    }

    fn search_field(&mut self, ui: &mut Ui, width: f32, enabled: bool) -> bool {
        let sizes = Env::of(ui).tokens.size;
        let rail = sizes.rail.width;
        let width = width.min(rail * 8.0);
        let compact = width < rail * 2.0;
        let ai_ready = !self.disable_all_ai
            && self.semantic_perf != SemanticPerfProfile::Off
            && assetcraft::semantic_model_status(self.semantic_profile).installed;
        let placeholder = if compact {
            ""
        } else if ai_ready && self.semantic_search_mode == assetcraft::SearchMode::Semantic {
            "Search semantically…"
        } else if ai_ready && self.semantic_search_mode == assetcraft::SearchMode::Hybrid {
            "Search by keyword or concept…"
        } else {
            "Search"
        };
        ui.allocate_ui_with_layout(
            craft::egui::vec2(width, sizes.control.md),
            Layout::left_to_right(Align::Center),
            |ui| {
                let mut search_field =
                    TextField::search(Word::plain("Search assets"), Bind::bound(&mut self.query))
                        .placeholder(Word::plain(placeholder))
                        .sizing(Sizing::FillWidth)
                        .clear_button(!compact)
                        .size(ControlSize::Md)
                        .submits()
                        .enabled(enabled);
                if std::mem::take(&mut self.focus_library_search) {
                    search_field = search_field.request_focus(FocusRequest::Take);
                }
                search_field.show(ui).submitted
            },
        )
        .inner
    }

    fn zoom_spec(&self, scale: f64) -> TileZoom {
        let step = ((self.zoom_limit - 0.6) / 12.0).clamp(0.1, 0.25);
        TileZoom::bounded(
            0.6 * scale,
            self.zoom_limit * scale,
            step * scale,
            1.0_f64.min(self.zoom_limit) * scale,
        )
    }

    fn zoom_controls(&mut self, ui: &mut Ui) {
        let zoom = self.zoom_spec(1.0);
        tile_zoom_controls(ui, &mut self.zoom, zoom);
    }

    fn status_strip(&mut self, ui: &mut Ui) {
        let pad = panel_padding(ui);
        Frame::new()
            .inner_margin(Margin::symmetric(pad, 0))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    Text::new(format!(
                        "{} assets · {} selected",
                        self.rows.len(),
                        unique_assets(&self.selection.items).len()
                    ))
                    .role(TypeRole::Caption)
                    .shade(Shade::Muted)
                    .show(ui);
                    ui.with_layout(Layout::right_to_left(craft::egui::Align::Center), |ui| {
                        self.zoom_controls(ui);
                        if self.display != DisplayMode::List {
                            let label = if self.show_details {
                                "Hide thumbnail details"
                            } else {
                                "Show thumbnail details"
                            };
                            if chrome_icon("info", label)
                                .size(ControlSize::Sm)
                                .selected(self.show_details)
                                .show(ui)
                                .clicked()
                            {
                                self.show_details = !self.show_details;
                            }
                        }
                        let has_children = self.browse.category().is_some_and(|parent| {
                            self.categories
                                .iter()
                                .any(|category| category.parent == Some(parent))
                        });
                        if has_children {
                            let sub_label = if self.browse.hide_subcategories {
                                "Show subcategories"
                            } else {
                                "Hide subcategories"
                            };
                            let idle = self.idle();
                            if chrome_icon("folder_open", sub_label)
                                .size(ControlSize::Sm)
                                .selected(!self.browse.hide_subcategories)
                                .enabled(idle)
                                .show(ui)
                                .clicked()
                                && idle
                                && let Some(library) = &self.library
                            {
                                let mut next = self.browse.clone();
                                next.hide_subcategories = !next.hide_subcategories;
                                let ctx = self.semantic_search_ctx();
                                self.submit(
                                    Operation::Find(library.path.clone(), next, ctx, false),
                                    Word::plain("Refreshing library…"),
                                );
                            }
                        }
                    });
                })
            });
    }

    fn file_status_strip(&mut self, ui: &mut Ui) {
        let pad = panel_padding(ui);
        let items = self
            .files
            .directory
            .as_ref()
            .map_or(0, |directory| directory.entries.len());
        let selected = self.files.file_selection.items.len();
        Frame::new()
            .inner_margin(Margin::symmetric(pad, 0))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    Text::new(format!("{items} items · {selected} selected"))
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .show(ui);
                    ui.with_layout(Layout::right_to_left(craft::egui::Align::Center), |ui| {
                        self.zoom_controls(ui);
                        self.file_labels_button(ui);
                    });
                });
            });
    }

    fn import_window_drop(&mut self, drop: &OsFiles) {
        if self.browse.view == AssetView::Trash {
            self.failure("Open another view before adding files".to_owned());
        } else if self.can_import()
            && self.library_draft.is_none()
            && self.delete_category.is_none()
        {
            let paths: Vec<_> = drop
                .files
                .iter()
                .filter_map(|file| file.path.clone())
                .collect();
            if paths.is_empty() {
                self.failure("Drop files with a location on disk".to_owned());
                return;
            }
            self.import_files(paths);
        } else {
            self.failure(
                "Open a library and finish the current action before dropping files".to_owned(),
            );
        }
    }

    fn pick_relink_folder(&mut self, source: PathBuf) {
        self.pick(
            Pick::RelinkFolder(source),
            PickRequest::folder("relink-folder").title("Choose the new folder location"),
        );
    }

    fn workspace(&mut self, ui: &mut Ui, files: bool) {
        let navigation_hidden = self.navigation_hidden;
        let inspector_hidden = self.inspector_hidden;
        let room = ui.available_rect_before_wrap();
        let left = room.left() + sidebar_width(ui, navigation_hidden);
        let right = room.right() - sidebar_width(ui, inspector_hidden);
        let at = |x, right| {
            Rect::from_min_max(
                craft::egui::pos2(x, room.top()),
                craft::egui::pos2(right, room.bottom()),
            )
        };
        let selected_library = match &self.sidebar_selection {
            SidebarSelection::Library(path) => Some(path.clone()),
            _ => None,
        };
        if !navigation_hidden {
            let _ = ShellRegion::chrome(
                ShellPane::new("workspace-navigation")
                    .edge(PaneEdge::Start)
                    .at(at(room.left(), left)),
            )
            .label(Word::plain("Navigation"))
            .show(ui, |ui, _| {
                let area = ui.available_rect_before_wrap();
                Stack::new()
                    .id_salt("navigation-scroll")
                    .pad(Pad::Regular)
                    .scroll(Scroll::vertical())
                    .show_at(ui, area, |ui, _| {
                        ui.add_enabled_ui(!self.viewer.editing_comment(), |ui| {
                            self.resource_list(ui);
                            self.library_section(ui);
                        });
                    });
            });
        }
        if !inspector_hidden {
            let _ = ShellRegion::chrome(
                ShellPane::new("workspace-information")
                    .edge(PaneEdge::End)
                    .at(at(right, room.right())),
            )
            .label(Word::plain(if selected_library.is_some() {
                "Library"
            } else if files {
                "Information"
            } else {
                "Asset inspector"
            }))
            .show(ui, |ui, _| {
                let area = ui.available_rect_before_wrap();
                Stack::new()
                    .id_salt("inspector-scroll")
                    .pad(Pad::Regular)
                    .scroll(Scroll::vertical())
                    .show_at(ui, area, |ui, _| {
                        if let Some(path) = &selected_library {
                            self.library_information(ui, path);
                        } else if files && self.sidebar_selection == SidebarSelection::Trash {
                            Text::new(Word::plain("System Trash")).show(ui);
                        } else if files {
                            self.file_information(ui);
                        } else {
                            self.inspector(ui);
                        }
                    });
            });
        }
        let viewed = self.viewed_position();
        ui.scope_builder(
            UiBuilder::new()
                .id_salt(if files {
                    ("file-workspace", 0)
                } else if viewed.is_some() {
                    ("asset-viewer", 0)
                } else {
                    ("asset-grid", self.library_view_revision)
                })
                .max_rect(at(left, right)),
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(at(left, right)));
                if files {
                    if self.sidebar_selection == SidebarSelection::Trash {
                        Frame::new()
                            .inner_margin(Margin::same(panel_padding(ui)))
                            .show(ui, |ui| self.trash_contents(ui));
                    } else if self.files.open_file.is_some() {
                        self.file_viewer_body(ui);
                    } else {
                        Frame::new()
                            .inner_margin(Margin::same(panel_padding(ui)))
                            .show(ui, |ui| {
                                self.file_browser_contents(ui);
                            });
                    }
                    return;
                }
                if !self.disable_all_ai
                    && let Some(similar) = self.similar_label.clone()
                {
                    if self.similar_thumb.is_none()
                        && let Some((ref rgb, w, h)) = self.similar_thumb_raw
                        && w > 0
                        && h > 0
                        && rgb.len() == (w as usize) * (h as usize) * 3
                    {
                        let img = craft::egui::ColorImage::from_rgb([w as usize, h as usize], rgb);
                        self.similar_thumb = Some(ui.ctx().load_texture(
                            "assetcraft-similar-ref",
                            img,
                            craft::egui::TextureOptions::LINEAR,
                        ));
                    }
                    let pad = panel_padding(ui);
                    let mut clear_similar = false;
                    let match_count = self.rows.len();
                    let env_radius = Env::of(ui).tokens.shape.radius;
                    let panel_radius = UiTokens::corner(env_radius.panel);
                    let control_radius = UiTokens::corner(env_radius.control);
                    Frame::new()
                        .inner_margin(Margin::symmetric(pad, 6))
                        .show(ui, |ui| {
                            Frame::new()
                                .fill(ui.visuals().faint_bg_color)
                                .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                                .corner_radius(panel_radius)
                                .inner_margin(Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        if let Some(tex) = &self.similar_thumb {
                                            let sz = tex.size_vec2();
                                            let scale = (36.0 / sz.x.max(sz.y).max(1.0)).min(1.0);
                                            let draw_size = sz * scale;
                                            ui.add(
                                                craft::egui::Image::new((tex.id(), draw_size))
                                                    .corner_radius(control_radius),
                                            );
                                        }
                                        ui.vertical(|ui| {
                                            Text::new(format!("Visually similar to \"{similar}\""))
                                                .role(TypeRole::BodyStrong)
                                                .show(ui);
                                            Text::new(format!(
                                                "{match_count} {} sorted by similarity",
                                                if match_count == 1 { "match" } else { "matches" }
                                            ))
                                            .role(TypeRole::Caption)
                                            .shade(Shade::Muted)
                                            .show(ui);
                                        });
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if Button::new(Word::plain("Clear"))
                                                    .size(ControlSize::Sm)
                                                    .enabled(self.idle())
                                                    .show(ui)
                                                    .clicked()
                                                {
                                                    clear_similar = true;
                                                }
                                            },
                                        );
                                    });
                                });
                        });
                    if clear_similar && let Some(library) = &self.library {
                        let ctx = self.semantic_search_ctx();
                        self.submit(
                            Operation::Find(library.path.clone(), self.browse.clone(), ctx, false),
                            Word::plain("Restoring view…"),
                        );
                    }
                } else {
                    self.active_search_bar(ui);
                }
                if self.viewing_tags_page() {
                    self.tags_page(ui);
                } else if let Some(at) = viewed {
                    let writable = self.can_write_comment();
                    if let Some(action) =
                        self.viewer
                            .body(ui, &self.rows[at].asset.display_name, writable)
                    {
                        self.viewer_action(action, ui.ctx());
                    }
                } else {
                    self.body(ui);
                }
            },
        );
    }

    fn open_create_library(&mut self, ctx: &Context) {
        self.status = None;
        self.library_draft = Some(LibraryDraft {
            focus_name: true,
            ..LibraryDraft::default()
        });
        ctx.request_repaint();
    }

    fn jobs_status(&mut self, ui: &mut Ui) {
        self.poll_background_jobs(ui.ctx());
        let active = usize::from(self.catalog_job.is_some())
            + usize::from(self.work.is_some())
            + usize::from(self.tag_suggest_job.is_some())
            + usize::from(self.on_demand_ocr.is_some())
            + self.background_jobs.active_count();
        let queued = self.queued_catalog_jobs.len() + self.background_jobs.queued().len();
        if Button::new(Word::plain("Jobs"))
            .icon(IconSpec::svg(IconId::new("layers")))
            .size(ControlSize::Sm)
            .show(ui)
            .clicked()
            && !craft::ui::runtime::measure::active(ui.ctx())
        {
            self.job_history_open = true;
        }
        if active != 0 || queued != 0 {
            let count = if queued == 0 {
                format!("{active} active")
            } else {
                format!("{active} active · {queued} queued")
            };
            Text::new(count)
                .role(TypeRole::Caption)
                .shade(Shade::Muted)
                .show(ui);
        } else if self
            .job_reports
            .first()
            .is_some_and(|(_, status)| matches!(status.tone, Tone::Warn | Tone::Bad))
        {
            Text::new(Word::plain("Needs attention"))
                .role(TypeRole::Caption)
                .show(ui);
        }
    }

    fn active_search_bar(&mut self, ui: &mut Ui) {
        let query = self.browse.query.trim().to_owned();
        let has_query = !query.is_empty();
        let has_filters = self.browse.filters != Filters::default();
        if !has_query && !has_filters {
            return;
        }
        let idle = self.idle();
        let ai_ready = !self.disable_all_ai
            && self.semantic_perf != SemanticPerfProfile::Off
            && assetcraft::semantic_model_status(self.semantic_profile).installed;
        let result_count = self.rows.len();
        let pad = panel_padding(ui);
        let mut next = self.browse.clone();
        let mut clear_all = false;
        let mut new_mode = self.semantic_search_mode;

        let panel_radius = UiTokens::corner(Env::of(ui).tokens.shape.radius.panel);
        Frame::new()
            .inner_margin(Margin::symmetric(pad, 6))
            .show(ui, |ui| {
                Frame::new()
                    .fill(ui.visuals().faint_bg_color)
                    .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
                    .corner_radius(panel_radius)
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if has_query {
                                let mode_title = if self.disable_all_ai {
                                    "Search"
                                } else {
                                    match self.displayed_search_mode {
                                        assetcraft::SearchMode::Hybrid => "Hybrid search",
                                        assetcraft::SearchMode::Keyword => "Keyword search",
                                        assetcraft::SearchMode::Semantic => "Semantic search",
                                    }
                                };
                                Text::new(format!("{mode_title} for \"{query}\""))
                                    .role(TypeRole::BodyStrong)
                                    .show(ui);
                            } else {
                                Text::new(Word::plain("Filtered view"))
                                    .role(TypeRole::BodyStrong)
                                    .show(ui);
                            }
                            Text::new(format!(
                                "· {result_count} {}",
                                if result_count == 1 {
                                    "result"
                                } else {
                                    "results"
                                }
                            ))
                            .role(TypeRole::Caption)
                            .shade(Shade::Muted)
                            .show(ui);

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if Button::new(Word::plain("Clear"))
                                    .size(ControlSize::Sm)
                                    .enabled(idle)
                                    .show(ui)
                                    .clicked()
                                {
                                    clear_all = true;
                                }
                                if has_query && ai_ready {
                                    for (mode, label) in [
                                        (assetcraft::SearchMode::Semantic, "Semantic"),
                                        (assetcraft::SearchMode::Keyword, "Keyword"),
                                        (assetcraft::SearchMode::Hybrid, "Hybrid"),
                                    ] {
                                        let active = new_mode == mode;
                                        let mut btn = Button::new(Word::plain(label))
                                            .size(ControlSize::Sm)
                                            .enabled(idle);
                                        if active {
                                            btn = btn.variant(Variant::PRIMARY);
                                        }
                                        if btn.show(ui).clicked() {
                                            new_mode = mode;
                                        }
                                    }
                                }
                            });
                        });

                        if has_filters {
                            ui.add_space(Env::of(ui).tokens.space.gap.tight);
                            ui.horizontal_wrapped(|ui| {
                                if let Some(fmt) = next.filters.format
                                    && Button::new(format!("× Type: {}", fmt.label()))
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui)
                                        .clicked()
                                {
                                    next.filters.format = None;
                                }
                                if let Some(avail) = next.filters.available
                                    && Button::new(if avail {
                                        "× Available only"
                                    } else {
                                        "× Missing only"
                                    })
                                    .size(ControlSize::Sm)
                                    .enabled(idle)
                                    .show(ui)
                                    .clicked()
                                {
                                    next.filters.available = None;
                                }
                                if let Some(tag) = next.filters.tag.clone()
                                    && Button::new(format!("× Tag: {tag}"))
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui)
                                        .clicked()
                                {
                                    next.filters.tag = None;
                                }
                                if let Some([r, g, b]) = next.filters.color
                                    && Button::new(format!("× #{r:02x}{g:02x}{b:02x}"))
                                        .icon(IconSpec::swatch(craft::theme::Srgba::rgb(
                                            f32::from(r) / 255.0,
                                            f32::from(g) / 255.0,
                                            f32::from(b) / 255.0,
                                        )))
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui)
                                        .clicked()
                                {
                                    next.filters.color = None;
                                }
                                if let Some(orient) = next.filters.orientation {
                                    let label = match orient {
                                        assetcraft::OrientationFilter::Landscape => "× Landscape",
                                        assetcraft::OrientationFilter::Portrait => "× Portrait",
                                        assetcraft::OrientationFilter::Square => "× Square",
                                    };
                                    if Button::new(Word::plain(label))
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui)
                                        .clicked()
                                    {
                                        next.filters.orientation = None;
                                    }
                                }
                                if let Some(rating) = next.filters.min_rating
                                    && Button::new(format!("× {rating}★+"))
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui)
                                        .clicked()
                                {
                                    next.filters.min_rating = None;
                                }
                                if next.filters.has_alpha
                                    && Button::new(Word::plain("× Transparent"))
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui)
                                        .clicked()
                                {
                                    next.filters.has_alpha = false;
                                }
                                if next.filters.is_animated
                                    && Button::new(Word::plain("× Animated"))
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui)
                                        .clicked()
                                {
                                    next.filters.is_animated = false;
                                }
                                if next.filters.is_hdr
                                    && Button::new(Word::plain("× HDR"))
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui)
                                        .clicked()
                                {
                                    next.filters.is_hdr = false;
                                }
                                if next.filters.has_text
                                    && Button::new(Word::plain("× Has text"))
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui)
                                        .clicked()
                                {
                                    next.filters.has_text = false;
                                }
                                if next.filters.has_c2pa
                                    && Button::new(Word::plain("× Has C2PA"))
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui)
                                        .clicked()
                                {
                                    next.filters.has_c2pa = false;
                                }
                                if next.filters.is_ai_generated
                                    && Button::new(Word::plain("× AI-generated"))
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui)
                                        .clicked()
                                {
                                    next.filters.is_ai_generated = false;
                                }
                                if let Some(ref lic) = next.filters.license.clone() {
                                    let label = match lic.as_str() {
                                        "any" => "× With license".to_owned(),
                                        "none" => "× Unspecified license".to_owned(),
                                        other => format!("× License: {other}"),
                                    };
                                    if Button::new(label)
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui)
                                        .clicked()
                                    {
                                        next.filters.license = None;
                                    }
                                }
                            });
                        }
                    });
            });

        let mode_changed = new_mode != self.semantic_search_mode;
        if mode_changed {
            self.semantic_search_mode = new_mode;
            desktop_recents::set_semantic_search_mode(new_mode);
        }
        if clear_all {
            self.query.clear();
            next.query.clear();
            next.filters = Filters::default();
        }
        if idle
            && (clear_all || next != self.browse || mode_changed)
            && let Some(library) = &self.library
        {
            let ctx = self.semantic_search_ctx();
            self.submit(
                Operation::Find(library.path.clone(), next, ctx, false),
                Word::plain("Searching…"),
            );
        }
    }

    fn ai_status_pill(&mut self, ui: &mut Ui) {
        let installed = assetcraft::semantic_model_status(self.semantic_profile).installed;
        let memory_state = self.background_jobs.shared_semantic_engine().memory_state();
        let indexing = self.background_jobs.active_semantic_progress();
        let label = if let Some((done, total)) = indexing {
            format!("AI · {done}/{total}")
        } else if self.semantic_perf == SemanticPerfProfile::Off {
            "AI · Off".to_owned()
        } else if !installed {
            "AI · Setup".to_owned()
        } else {
            match self.semantic_search_mode {
                assetcraft::SearchMode::Hybrid => "AI · Hybrid".to_owned(),
                assetcraft::SearchMode::Keyword => "AI · Keyword".to_owned(),
                assetcraft::SearchMode::Semantic => "AI · Semantic".to_owned(),
            }
        };
        let compute_info = self
            .background_jobs
            .shared_semantic_engine()
            .active_device_info(self.semantic_compute);
        let compute_tag = if compute_info.is_gpu {
            format!("GPU · {}", compute_info.label)
        } else {
            compute_info.label
        };
        let tooltip = format!(
            "{} · {} · {} · {}",
            self.semantic_profile.display_name(),
            self.semantic_perf.label(),
            compute_tag,
            match memory_state {
                Some(true) if compute_info.is_gpu => "Loaded in VRAM/RAM",
                Some(true) => "Loaded in RAM",
                Some(false) => "Unloaded (0 MB)",
                None => "Model in use",
            }
        );
        let trigger = Button::new(label)
            .icon(IconSpec::svg(IconId::new("scan")))
            .size(ControlSize::Sm)
            .selected(
                installed
                    && self.semantic_perf != SemanticPerfProfile::Off
                    && self.semantic_search_mode != assetcraft::SearchMode::Keyword,
            )
            .show(ui);
        trigger.response.clone().on_hover_text(tooltip);

        let prev_mode = self.semantic_search_mode;
        let mut open_models = false;
        let mut pick_image = false;
        let mut run_index = false;
        let mut unload_now = false;
        let idle = self.idle();
        let has_library = self.library.is_some();

        let _ = Menu::new(Word::plain("Semantic AI"))
            .opened_by(&trigger, Trigger::Click)
            .show(ui, |ui, _| {
                for (mode, text) in [
                    (assetcraft::SearchMode::Hybrid, "Hybrid (Keyword + AI)"),
                    (assetcraft::SearchMode::Keyword, "Keyword only"),
                    (assetcraft::SearchMode::Semantic, "Semantic AI only"),
                ] {
                    if MenuItem::new(Word::plain(text))
                        .check(self.semantic_search_mode == mode)
                        .show(ui)
                        .ran
                    {
                        self.semantic_search_mode = mode;
                    }
                }
                if has_library {
                    Divider::horizontal().show(ui);
                    if MenuItem::new(Word::plain("Search by image…"))
                        .icon(IconSpec::svg(IconId::new("image")))
                        .enabled(idle)
                        .show(ui)
                        .ran
                    {
                        pick_image = true;
                    }
                    if MenuItem::new(Word::plain("Index library for AI search"))
                        .icon(IconSpec::svg(IconId::new("scan")))
                        .show(ui)
                        .ran
                    {
                        run_index = true;
                    }
                }
                Divider::horizontal().show(ui);
                if MenuItem::new(Word::plain("Manage AI models & settings…"))
                    .show(ui)
                    .ran
                {
                    open_models = true;
                }
                if memory_state == Some(true)
                    && MenuItem::new(Word::plain("Unload AI from RAM"))
                        .show(ui)
                        .ran
                {
                    unload_now = true;
                }
            });

        if self.semantic_search_mode != prev_mode {
            desktop_recents::set_semantic_search_mode(self.semantic_search_mode);
            if idle
                && !self.browse.query.trim().is_empty()
                && let Some(library) = &self.library
            {
                let ctx = self.semantic_search_ctx();
                self.submit(
                    Operation::Find(library.path.clone(), self.browse.clone(), ctx, false),
                    Word::plain("Searching…"),
                );
            }
        }
        if pick_image && idle {
            self.pick(
                Pick::SearchByImage,
                PickRequest::open("search-by-image").title("Choose an image to match"),
            );
        }
        if run_index && let Some((path, name)) = self.open_library_info() {
            self.request_library_semantic(path, name, false);
        }
        if open_models {
            self.open_preferences(Some("semantic"));
        }
        if unload_now {
            self.background_jobs.shared_semantic_engine().unload();
            notify_model_result(
                ui.ctx(),
                Tone::Good,
                "Semantic AI models unloaded from RAM",
                Vec::new(),
            );
        }
    }

    fn window_status(&mut self, ui: &mut Ui, viewing: bool, opened: bool) {
        let browsing = self.browsing_files && self.sidebar_selection != SidebarSelection::Trash;
        Frame::new()
            .inner_margin(Margin::symmetric(panel_padding(ui), 0))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    self.jobs_status(ui);
                    if self.pending_pick.is_some() {
                        ui.separator();
                        Text::new(Word::plain("Waiting for system dialog…"))
                            .role(TypeRole::Caption)
                            .shade(Shade::Muted)
                            .show(ui);
                        if Button::new(Word::plain("Cancel"))
                            .size(ControlSize::Sm)
                            .show(ui)
                            .clicked()
                            && !craft::ui::runtime::measure::active(ui.ctx())
                        {
                            self.cancel_pending_pick();
                        }
                    }
                    if !self.disable_all_ai {
                        ui.separator();
                        self.ai_status_pill(ui);
                    }
                    if viewing || opened || browsing {
                        ui.separator();
                    }
                    if viewing {
                        self.viewer_status(ui);
                    } else if opened {
                        self.status_strip(ui);
                    } else if browsing {
                        self.file_status_strip(ui);
                    }
                });
            });
    }

    fn empty_message(&self) -> &'static str {
        if !self.browse.query.is_empty() || self.browse.filters != Filters::default() {
            "No matching files"
        } else {
            match self.browse.view {
                AssetView::All | AssetView::Random => "No files in this library",
                AssetView::Recent => "No files added in the last 30 days",
                AssetView::Favorites => "No favorites",
                AssetView::Untagged => "No untagged files",
                AssetView::Trash => "Trash is empty",
                AssetView::Category(_) => "This category is empty",
                AssetView::Tag(_) => "No files with this tag",
                AssetView::SmartFolder(_) => "No files match this smart folder",
            }
        }
    }

    fn asset_list(&mut self, ui: &mut Ui) {
        const ASSET_NAME: ColumnKey = ColumnKey::new("asset-name");
        const ASSET_FORMAT: ColumnKey = ColumnKey::new("asset-format");
        const ASSET_SIZE: ColumnKey = ColumnKey::new("asset-size");
        const ASSET_MODIFIED: ColumnKey = ColumnKey::new("asset-modified");
        let idle = self.idle();
        let source = LibraryList::new(
            &self.asset_grid,
            &self.rows,
            &self.positions,
            &self.categories,
            &self.organization,
        );
        let empty = self.empty_message();
        if source.len() == 0 {
            empty_state(ui, "folder_open", empty, "Add files or drop them here");
            return;
        }
        let columns = vec![
            ColumnSpec::new(ASSET_NAME, Word::plain("Name"), ColumnWidth::fill(2.2))
                .resizable()
                .movable(),
            ColumnSpec::new(ASSET_FORMAT, Word::plain("Format"), ColumnWidth::fill(1.0))
                .resizable()
                .movable(),
            ColumnSpec::new(ASSET_SIZE, Word::plain("Size"), ColumnWidth::fill(1.0))
                .numeric()
                .resizable()
                .movable(),
            ColumnSpec::new(
                ASSET_MODIFIED,
                Word::plain("Modified"),
                ColumnWidth::fill(1.4),
            )
            .resizable()
            .movable(),
        ];
        let space_preview = self
            .shortcuts
            .binding(ShortcutAction::QuickPreview)
            .is_plain_space();
        let mut table = Table::new(Word::plain("Library assets"), columns)
            .select(SelectMode::Multi)
            .activate(ActivateOn::DoubleClick)
            .space(if space_preview {
                craft::ui::contract::SpaceAction::Preview
            } else {
                craft::ui::contract::SpaceAction::Activate
            })
            .selection(Bind::bound(&mut self.selection))
            .takes_drop(DropKind::new::<DraggedFiles>(DropPlace::Between, |_, _| {
                true
            }))
            .empty(Word::plain(empty))
            .sizing(Sizing::FillWidth);
        if !craft::ui::runtime::measure::active(ui.ctx())
            && std::mem::take(&mut self.restore_grid_focus)
        {
            table = table.request_focus(FocusRequest::Take);
        }
        let pad = panel_padding(ui);
        let shown = ui
            .add_enabled_ui(idle, |ui| {
                Frame::new()
                    .inner_margin(Margin::same(pad))
                    .show(ui, |ui| {
                        table.show_items(ui, &source, &mut |entry, cx| {
                            let GridEntry::Asset { id, .. } = entry else {
                                let GridEntry::Category(id) = entry else {
                                    return ListRow::new("");
                                };
                                let Some(category) = source.category(*id) else {
                                    return ListRow::new("");
                                };
                                return ListRow::new(category.name.clone())
                                    .cells(cx.cells())
                                    .tooltip(category.name.clone())
                                    .icon(appearance_icon(&category.appearance))
                                    .trailing(source.count(*id).to_string());
                            };
                            let Some(&at) = self.positions.get(id) else {
                                return ListRow::new("");
                            };
                            let row = &self.rows[at];
                            let name = row.asset.display_name.clone();
                            let format_cell =
                                if let Some(&score) = self.similar_scores.get(&row.asset.id) {
                                    let pct = (score.clamp(0.0, 1.0) * 100.0).round() as u32;
                                    format!("{} · {pct}%", row.asset.format.name())
                                } else {
                                    row.asset.format.name().to_owned()
                                };
                            let mut item = ListRow::new(name.clone())
                                .cells(cx.cells())
                                .tooltip(name)
                                .cell(ASSET_FORMAT, format_cell)
                                .cell(
                                    ASSET_SIZE,
                                    row.file
                                        .as_ref()
                                        .map_or_else(String::new, |file| file_size(file.bytes)),
                                )
                                .cell(
                                    ASSET_MODIFIED,
                                    row.file
                                        .as_ref()
                                        .and_then(|file| file.modified)
                                        .map_or_else(String::new, |modified| {
                                            format_local_date(modified.into())
                                        }),
                                );
                            if row.available {
                                let path = &row.preview_path;
                                item = item.thumb(thumb_size_for_zoom(self.zoom), |cx, rect| {
                                    if !self.previews.paint(cx, rect, path, PreviewSurface::Grid) {
                                        paint_file_icon(
                                            cx,
                                            rect,
                                            std::path::Path::new(&row.asset.display_name),
                                        );
                                    }
                                });
                            } else {
                                item = item.icon(IconSpec::svg(IconId::new("file")));
                            }
                            item
                        })
                    })
                    .inner
            })
            .inner;
        let mut dropped = None;
        let mut activated = None;
        let mut previewed = None;
        if self.asset_location_menu(
            ui,
            shown.menu.as_ref().and_then(|request| request.key.asset()),
            &shown.response,
        ) {
            return;
        }
        for event in shown.events {
            match event {
                CollectionEvent::Dropped { payload, .. } => {
                    dropped = payload
                        .get::<DraggedFiles>()
                        .map(|files| files.paths.clone());
                }
                CollectionEvent::Activate(entry) => activated = Some(entry),
                CollectionEvent::Preview(entry) => previewed = Some(entry),
                _ => {}
            }
        }
        if let Some(paths) = dropped {
            if idle {
                self.import_files(paths);
            }
        } else if idle && let Some(entry) = activated {
            match entry {
                GridEntry::Category(id) => {
                    self.navigate_to(AssetView::Category(id), ui.ctx());
                }
                GridEntry::Asset { id, .. } => {
                    if let Some(&at) = self.positions.get(&id) {
                        self.open_asset(at, ui.ctx());
                    }
                }
            }
        } else if idle
            && let Some(GridEntry::Asset { id, .. }) = previewed
            && let Some(&at) = self.positions.get(&id)
        {
            self.quick_preview_hold_started = Some(std::time::Instant::now());
            self.open_asset(at, ui.ctx());
        }
    }

    fn can_empty_trash(&self) -> bool {
        self.idle()
            && self.browse.view == AssetView::Trash
            && self
                .organization
                .counts
                .get(&AssetView::Trash)
                .is_some_and(|count| *count > 0)
            && self.library.as_ref().is_some_and(|library| {
                (library.library.kind == LibraryKind::Linked
                    || cfg!(any(target_os = "linux", target_os = "macos", windows)))
                    && !self
                        .pending_notes
                        .keys()
                        .any(|(path, _)| path == &library.path)
            })
    }

    fn select_all_library_assets(&mut self) {
        let items: Vec<GridEntry> = if self.display == DisplayMode::List {
            self.asset_grid
                .direct_entries()
                .iter()
                .copied()
                .filter(|entry| entry.asset().is_some())
                .collect()
        } else {
            self.asset_grid
                .entries
                .iter()
                .copied()
                .filter(|entry| entry.asset().is_some())
                .collect()
        };
        let count = unique_assets(&items).len();
        let lead = items.last().copied();
        let anchor = items.first().copied();
        self.selection = Selection::new(items, lead, anchor);
        self.announcement = Some(if count == 1 {
            "Selected 1 asset".to_owned()
        } else {
            format!("Selected {count} assets")
        });
    }

    fn selected_library_asset_ids(&self, target: Option<Uuid>) -> Vec<Uuid> {
        let selected = unique_assets(&self.selection.items);
        if let Some(target_id) = target {
            if selected.contains(&target_id) {
                selected
            } else {
                vec![target_id]
            }
        } else {
            selected
        }
    }

    fn copy_library_assets(&mut self, ids: Vec<Uuid>, cut_from_category: Option<Uuid>) {
        if ids.is_empty() || !self.idle() {
            return;
        }
        let Some(library) = &self.library else { return };
        let assets: Vec<desktop_clipboard::CopiedLibraryAsset> = ids
            .into_iter()
            .filter_map(|id| self.positions.get(&id).copied())
            .map(|at| {
                let row = &self.rows[at];
                desktop_clipboard::CopiedLibraryAsset {
                    id: row.asset.id,
                    display_name: row.asset.display_name.clone(),
                    path: row.asset.path.clone(),
                }
            })
            .collect();
        if assets.is_empty() {
            return;
        }
        self.submit(
            Operation::CopyLibraryAssetsToClipboard {
                catalog: library.path.clone(),
                library_kind: library.library.kind,
                assets,
                cut_from_category,
            },
            Word::plain("Copying assets…"),
        );
    }

    fn paste_into_library(&mut self) {
        if !self.idle() {
            return;
        }
        let Some(library) = &self.library else { return };
        let catalog_path = library.path.clone();
        let library_kind = library.library.kind;
        let Some(resolved) = self
            .clipboard
            .resolve_paste(&desktop_clipboard::SystemOsClipboard)
        else {
            self.announcement = Some("Clipboard is empty".to_owned());
            return;
        };
        match resolved {
            desktop_clipboard::ResolvedPaste::Library {
                catalog,
                assets,
                cut_from_category,
                ..
            } => {
                if catalog == catalog_path {
                    let Some(dest_cat) = self.browse.category() else {
                        self.announcement =
                            Some("Open a category to paste library assets".to_owned());
                        return;
                    };
                    let ids: Vec<Uuid> = assets.into_iter().map(|a| a.id).collect();
                    if ids.is_empty() {
                        return;
                    }
                    let mut steps = Vec::new();
                    let mut undo_steps = Vec::new();
                    let to_link: Vec<Uuid> = ids
                        .iter()
                        .copied()
                        .filter(|id| {
                            !self
                                .organization
                                .assets
                                .get(id)
                                .is_some_and(|d| d.categories.contains(&dest_cat))
                        })
                        .collect();
                    if !to_link.is_empty() {
                        steps.push(desktop_undo::LibraryCatalogStep::EditMetadata {
                            assets: to_link.clone(),
                            edit: MetadataEdit::Category {
                                id: dest_cat,
                                linked: true,
                            },
                        });
                        undo_steps.push(desktop_undo::LibraryCatalogStep::EditMetadata {
                            assets: to_link,
                            edit: MetadataEdit::Category {
                                id: dest_cat,
                                linked: false,
                            },
                        });
                    }
                    let moved_from = cut_from_category.filter(|&src| src != dest_cat);
                    if let Some(src_cat) = moved_from {
                        let to_unlink: Vec<Uuid> = ids
                            .iter()
                            .copied()
                            .filter(|id| {
                                self.organization
                                    .assets
                                    .get(id)
                                    .is_some_and(|d| d.categories.contains(&src_cat))
                            })
                            .collect();
                        if !to_unlink.is_empty() {
                            steps.push(desktop_undo::LibraryCatalogStep::EditMetadata {
                                assets: to_unlink.clone(),
                                edit: MetadataEdit::Category {
                                    id: src_cat,
                                    linked: false,
                                },
                            });
                            undo_steps.push(desktop_undo::LibraryCatalogStep::EditMetadata {
                                assets: to_unlink,
                                edit: MetadataEdit::Category {
                                    id: src_cat,
                                    linked: true,
                                },
                            });
                        }
                    }
                    if steps.is_empty() {
                        self.announcement = Some("Assets are already in this category".to_owned());
                        return;
                    }
                    if moved_from.is_some() {
                        self.clipboard.clear_cut_state();
                    }
                    let label = if moved_from.is_some() {
                        "Move to category".to_owned()
                    } else {
                        "Assign category".to_owned()
                    };
                    let entry = desktop_undo::LibraryUndoEntry {
                        label: label.clone(),
                        undo: undo_steps,
                        redo: steps.clone(),
                    };
                    let ctx = self.semantic_search_ctx();
                    self.submit(
                        Operation::ApplyLibrarySteps {
                            catalog: catalog_path,
                            steps,
                            browse: self.browse.clone(),
                            semantic_ctx: ctx,
                            label,
                            history_entry: Some(entry),
                            is_undo: None,
                        },
                        Word::plain("Updating category…"),
                    );
                } else if self.can_import() {
                    let paths: Vec<PathBuf> = assets
                        .into_iter()
                        .map(|a| a.path)
                        .filter(|p| p.exists())
                        .collect();
                    if !paths.is_empty() {
                        let draft = ImportDraft {
                            catalog: catalog_path,
                            paths,
                            browse: self.browse.clone(),
                        };
                        self.submit(Operation::Add(draft, false), Word::plain("Adding files…"));
                    }
                }
            }
            desktop_clipboard::ResolvedPaste::FileManager { paths, .. }
            | desktop_clipboard::ResolvedPaste::ExternalFiles { paths, .. } => {
                if !self.can_import() {
                    return;
                }
                let files: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_file()).collect();
                if files.is_empty() {
                    self.announcement = Some("No importable files on clipboard".to_owned());
                    return;
                }
                let draft = ImportDraft {
                    catalog: catalog_path,
                    paths: files,
                    browse: self.browse.clone(),
                };
                self.submit(Operation::Add(draft, false), Word::plain("Adding files…"));
            }
            desktop_clipboard::ResolvedPaste::ExternalPng(png_bytes) => {
                if !self.can_import() {
                    return;
                }
                self.submit(
                    Operation::ImportClipboardImage {
                        catalog: catalog_path,
                        library_kind,
                        png_bytes,
                        browse: self.browse.clone(),
                    },
                    Word::plain("Importing clipboard image…"),
                );
            }
        }
    }

    fn undo_library(&mut self) {
        if !self.idle() {
            return;
        }
        let Some(library) = &self.library else { return };
        let Some(entry) = self.library_undo.pop_undo() else {
            return;
        };
        let steps = entry.undo.clone();
        let label = format!("Undid {}", entry.label);
        let ctx = self.semantic_search_ctx();
        self.submit(
            Operation::ApplyLibrarySteps {
                catalog: library.path.clone(),
                steps,
                browse: self.browse.clone(),
                semantic_ctx: ctx,
                label,
                history_entry: Some(entry),
                is_undo: Some(true),
            },
            Word::plain("Undoing…"),
        );
    }

    fn redo_library(&mut self) {
        if !self.idle() {
            return;
        }
        let Some(library) = &self.library else { return };
        let Some(entry) = self.library_undo.pop_redo() else {
            return;
        };
        let steps = entry.redo.clone();
        let label = format!("Redid {}", entry.label);
        let ctx = self.semantic_search_ctx();
        self.submit(
            Operation::ApplyLibrarySteps {
                catalog: library.path.clone(),
                steps,
                browse: self.browse.clone(),
                semantic_ctx: ctx,
                label,
                history_entry: Some(entry),
                is_undo: Some(false),
            },
            Word::plain("Redoing…"),
        );
    }

    fn trash_selected_library_assets(&mut self) {
        if !self.idle() || self.browse.view == AssetView::Trash {
            return;
        }
        let Some(library) = &self.library else { return };
        let ids: Vec<Uuid> = unique_assets(&self.selection.items)
            .into_iter()
            .filter(|id| {
                self.positions
                    .get(id)
                    .is_some_and(|&at| !self.rows[at].state.trashed)
            })
            .collect();
        if ids.is_empty() {
            return;
        }
        let steps: Vec<_> = ids
            .iter()
            .map(|&id| desktop_undo::LibraryCatalogStep::SetTrashed { id, value: true })
            .collect();
        let undo_steps: Vec<_> = ids
            .iter()
            .map(|&id| desktop_undo::LibraryCatalogStep::SetTrashed { id, value: false })
            .collect();
        let label = if ids.len() == 1 {
            "Move to trash".to_owned()
        } else {
            format!("Move {} assets to trash", ids.len())
        };
        let entry = desktop_undo::LibraryUndoEntry {
            label: label.clone(),
            undo: undo_steps,
            redo: steps.clone(),
        };
        let ctx = self.semantic_search_ctx();
        self.submit(
            Operation::ApplyLibrarySteps {
                catalog: library.path.clone(),
                steps,
                browse: self.browse.clone(),
                semantic_ctx: ctx,
                label,
                history_entry: Some(entry),
                is_undo: None,
            },
            Word::plain("Moving to trash…"),
        );
    }

    fn handle_library_shortcuts(&mut self, ui: &mut Ui) {
        use craft::egui::{Key, Modifiers};
        if !self.idle() || !self.workspace_shortcuts_enabled(ui.ctx()) {
            return;
        }
        if self.shortcuts.consume(ShortcutAction::QuickPreview, ui) {
            let lead = self
                .selection
                .lead
                .and_then(GridEntry::asset)
                .or_else(|| self.selected_library_asset_ids(None).into_iter().next());
            if let Some(id) = lead
                && let Some(&at) = self.positions.get(&id)
            {
                self.open_asset(at, ui.ctx());
            }
        } else if self.shortcuts.consume(ShortcutAction::SelectAll, ui) {
            self.select_all_library_assets();
        } else if self.shortcuts.consume(ShortcutAction::Redo, ui)
            || ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Y))
        {
            if self.library_undo.can_redo() {
                self.redo_library();
            }
        } else if self.shortcuts.consume(ShortcutAction::Undo, ui) {
            if self.library_undo.can_undo() {
                self.undo_library();
            }
        } else if self.shortcuts.consume(ShortcutAction::Copy, ui) {
            let ids = self.selected_library_asset_ids(None);
            if !ids.is_empty() {
                self.copy_library_assets(ids, None);
            }
        } else if self.shortcuts.consume(ShortcutAction::Cut, ui) {
            if let Some(cat_id) = self.browse.category() {
                let ids = self.selected_library_asset_ids(None);
                if !ids.is_empty() {
                    self.copy_library_assets(ids, Some(cat_id));
                }
            }
        } else if self.shortcuts.consume(ShortcutAction::Paste, ui) {
            self.paste_into_library();
        } else if self.shortcuts.consume(ShortcutAction::MoveToTrash, ui) {
            self.trash_selected_library_assets();
        } else if self.shortcuts.consume(ShortcutAction::FocusSearch, ui) {
            self.focus_library_search = true;
        } else if self.shortcuts.consume(ShortcutAction::ToggleNavigation, ui) {
            self.navigation_hidden = !self.navigation_hidden;
        } else if self.shortcuts.consume(ShortcutAction::ToggleInspector, ui) {
            self.inspector_hidden = !self.inspector_hidden;
        } else if self.shortcuts.consume(ShortcutAction::Reshuffle, ui)
            && let Some(library) = &self.library
        {
            let mut next = self.browse.clone();
            next.order = AssetOrder::Random;
            next.shuffle = Uuid::new_v4();
            let path = library.path.clone();
            let ctx = self.semantic_search_ctx();
            self.submit(
                Operation::Find(path, next, ctx, false),
                Word::plain("Shuffling assets…"),
            );
        }
    }

    fn body(&mut self, ui: &mut Ui) {
        self.handle_library_shortcuts(ui);
        if self.browse.view == AssetView::Trash
            && Button::new(Word::plain("Empty Trash…"))
                .icon(IconSpec::svg(IconId::new("trash")))
                .enabled(self.can_empty_trash())
                .show(ui)
                .clicked()
        {
            self.empty_trash_open = true;
        }
        if self.display == DisplayMode::List {
            self.asset_list(ui);
            return;
        }
        let empty = self.empty_message();
        if self.asset_grid.entries.is_empty() && self.asset_grid.groups.is_empty() {
            let response = (!craft::ui::runtime::measure::active(ui.ctx())).then(|| {
                ui.interact(
                    ui.available_rect_before_wrap(),
                    ui.scope_id().with("empty-library-actions"),
                    craft::egui::Sense::click(),
                )
            });
            empty_state(ui, "folder_open", empty, "Add files or drop them here");
            if let Some(response) = response {
                let mut do_paste = false;
                let mut do_undo = false;
                let mut do_redo = false;
                let idle = self.idle();
                let can_paste = idle && (self.can_import() || self.browse.category().is_some());
                let undo_label = self.library_undo.peek_undo().map_or_else(
                    || "Undo".to_owned(),
                    |entry| format!("Undo {}", entry.label),
                );
                let redo_label = self.library_undo.peek_redo().map_or_else(
                    || "Redo".to_owned(),
                    |entry| format!("Redo {}", entry.label),
                );
                let _ =
                    Menu::context(Word::plain("Library actions"), &response).show(ui, |ui, _| {
                        do_paste = MenuItem::new(Word::plain("Paste"))
                            .shortcut(self.shortcuts.hint(ShortcutAction::Paste))
                            .enabled(can_paste)
                            .show(ui)
                            .ran;
                        Divider::horizontal().show(ui);
                        do_undo = MenuItem::new(undo_label.clone())
                            .shortcut(self.shortcuts.hint(ShortcutAction::Undo))
                            .enabled(idle && self.library_undo.can_undo())
                            .show(ui)
                            .ran;
                        do_redo = MenuItem::new(redo_label.clone())
                            .shortcut(self.shortcuts.hint(ShortcutAction::Redo))
                            .enabled(idle && self.library_undo.can_redo())
                            .show(ui)
                            .ran;
                    });
                if do_paste {
                    self.paste_into_library();
                } else if do_undo {
                    self.undo_library();
                } else if do_redo {
                    self.redo_library();
                }
            }
            return;
        }
        let justified = self.display == DisplayMode::Justified && self.zoom < self.zoom_limit;
        let fit_sections = !justified && !self.asset_grid.groups.is_empty();
        let showing_similar = !self.similar_scores.is_empty();
        let show_caption = self.show_details || showing_similar;
        let caption = if show_caption {
            CaptionPlace::Below
        } else {
            CaptionPlace::None
        };
        let pad = panel_padding(ui);
        let env = Env::of(ui);
        let inset = env.tokens.space.gap.inline;
        // Sections already add this inset inside the grid.
        let horizontal_pad = if fit_sections {
            pad.saturating_sub(inset.round() as i8).max(0)
        } else {
            pad
        };
        let content_width =
            (ui.available_width() - 2.0 * (f32::from(horizontal_pad) + inset)).max(1.0);
        let style = StyleCx::of_env(ui.ctx(), &env);
        let surround = Tile::around_picture(&style, caption, show_caption).width();
        let thumb = env.tokens.size.thumb.card;
        let max_justified_aspect =
            justified_max_aspect(content_width, self.zoom as f32 * thumb, surround);
        let source = Assets {
            rows: &self.rows,
            positions: &self.positions,
            grid: &self.asset_grid,
            previews: &self.previews,
            organization: &self.organization,
            max_justified_aspect,
        };
        let scale = if fit_sections {
            let width = content_width;
            let gap = if show_caption {
                env.tokens.space.gap.stack
            } else {
                0.0
            };
            let card = self.zoom as f32 * thumb + surround;
            let columns = ((width + gap) / (card + gap)).floor().max(1.0);
            // The grouped arrangement counts columns again inside its insets.
            // Leave a fraction of a point so rounding cannot drop the last column.
            let side = ((width + gap) / columns - gap - surround - 0.01).max(1.0);
            f64::from(side / thumb) / self.zoom
        } else {
            1.0
        };
        let selected: HashSet<GridEntry> = self.selection.items.iter().copied().collect();
        let zoom = self.zoom_spec(scale);
        let shown_zoom = self.zoom * scale;
        let mut grid_zoom = shown_zoom;
        let space_preview = self
            .shortcuts
            .binding(ShortcutAction::QuickPreview)
            .is_plain_space();
        let mut grid = TileGrid::new(Word::plain("Files"))
            .activate(ActivateOn::DoubleClick)
            .space(if space_preview {
                craft::ui::contract::SpaceAction::Preview
            } else {
                craft::ui::contract::SpaceAction::Activate
            })
            .drag_payload(|drag| Some(DraggedAssets(unique_assets(&drag.keys))))
            .drag_preview(RowPreview::None)
            .takes_drop(DropKind::new::<DraggedFiles>(DropPlace::Between, |_, _| {
                true
            }))
            .empty(Word::plain(empty))
            .groups(&self.asset_grid.groups)
            .collapsible()
            .selection(Bind::bound(&mut self.selection))
            .zoom(GridZoom::Bound(Bind::bound(&mut grid_zoom), zoom))
            .caption(caption);
        if !craft::ui::runtime::measure::active(ui.ctx())
            && std::mem::take(&mut self.restore_grid_focus)
        {
            grid = grid.request_focus(FocusRequest::Take);
        }
        if show_caption {
            grid = grid.detail_line();
        }
        grid = if justified {
            grid.justified()
        } else if fit_sections {
            grid.aspect(4.0 / 3.0)
        } else {
            grid.aspect(4.0 / 3.0)
                .column_rule(craft::ui::tile_grid::ColumnRule::FillRow)
        };
        let (section, opened, dropped, menu, response) = Frame::new()
            .inner_margin(Margin::symmetric(horizontal_pad, pad))
            .show(ui, |ui| {
                let shown = grid.show_items(ui, &source, &mut |key, _| {
                    let Some(row) = source.row(key) else {
                        return Tile::new("");
                    };
                    let path = &row.preview_path;
                    let dims = asset_dimensions(&self.previews, &self.organization, row);
                    let mut tile = Tile::new(row.asset.display_name.clone()).flat_thumbnail();
                    let match_pct = self
                        .similar_scores
                        .get(&row.asset.id)
                        .map(|&s| (s.clamp(0.0, 1.0) * 100.0).round() as u32);
                    match (match_pct, self.show_details.then_some(dims).flatten()) {
                        (Some(pct), Some((width, height))) => {
                            tile = tile.detail(format!("{pct}% match · {width} × {height}"));
                        }
                        (Some(pct), None) => {
                            tile = tile.detail(format!("{pct}% match"));
                        }
                        (None, Some((width, height))) => {
                            tile = tile.detail(format!("{width} × {height} px"));
                        }
                        (None, None) => {}
                    }
                    if !row.available {
                        return tile.status(TileStatus::Offline(Some(
                            Word::plain("Original unavailable").into(),
                        )));
                    }
                    let aspect =
                        dims.map_or(ThumbAspect::SQUARE, |(w, h)| thumb_aspect_from_size(w, h));
                    let is_selected = selected.contains(key);
                    let previews = &self.previews;
                    tile.thumb(aspect, move |cx, rect| {
                        if !previews.paint(cx, rect, path, PreviewSurface::Grid) {
                            paint_file_icon(
                                cx,
                                rect,
                                std::path::Path::new(&row.asset.display_name),
                            );
                        }
                        if is_selected {
                            paint_selection_ring(cx, rect);
                        }
                    })
                });
                let section = shown.events.into_iter().find_map(|event| match event {
                    GridEvent::GroupPicked { group, .. } => {
                        let group = source.grid.groups.get(group)?;
                        Some((group.key, !group.open))
                    }
                    GridEvent::GroupOpen { group, open, .. } => {
                        Some((source.grid.groups.get(group)?.key, open))
                    }
                    _ => None,
                });
                let dropped = shown.response.events.iter().find_map(|event| match event {
                    CollectionEvent::Dropped { payload, .. } => payload
                        .get::<DraggedFiles>()
                        .map(|files| files.paths.clone()),
                    _ => None,
                });
                let opened = shown
                    .response
                    .events
                    .into_iter()
                    .find_map(|event| match event {
                        CollectionEvent::Activate(key) => key.asset().map(|id| (id, false)),
                        CollectionEvent::Preview(key) => key.asset().map(|id| (id, true)),
                        _ => None,
                    });
                let menu = shown.response.menu.and_then(|request| request.key.asset());
                (section, opened, dropped, menu, shown.response.response)
            })
            .inner;
        if self.asset_location_menu(ui, menu, &response) {
            return;
        }
        if grid_zoom != shown_zoom {
            self.zoom = if grid_zoom >= self.zoom_limit * scale {
                self.zoom_limit
            } else {
                (grid_zoom / scale).max(0.6)
            };
        }
        if let Some(paths) = dropped {
            if self.idle() {
                self.import_files(paths);
            }
        } else if let Some((GridEntry::Category(id), open)) = section {
            if open {
                self.collapsed_sections.remove(&id);
            } else {
                self.collapsed_sections.insert(id);
            }
            self.refresh_grid();
            ui.ctx().request_repaint();
        } else if self.idle()
            && let Some((id, from_preview)) = opened
            && let Some(&at) = self.positions.get(&id)
        {
            self.quick_preview_hold_started = from_preview.then(std::time::Instant::now);
            self.open_asset(at, ui.ctx());
        }
    }
    fn asset_location_menu(
        &mut self,
        ui: &mut Ui,
        target: Option<Uuid>,
        response: &craft::egui::Response,
    ) -> bool {
        if let Some(target) = target {
            self.asset_menu_target = Some(target);
        }
        let Some(at) = self
            .asset_menu_target
            .and_then(|id| self.positions.get(&id))
            .copied()
        else {
            return false;
        };
        let target_id = self.rows[at].asset.id;
        let ids = self.selected_library_asset_ids(Some(target_id));
        let count = ids.len();
        let copy_label = if count <= 1 {
            "Copy".to_owned()
        } else {
            format!("Copy {count} assets")
        };
        let cut_cat = self.browse.category();
        let cut_label = if count <= 1 {
            "Cut from category".to_owned()
        } else {
            format!("Cut {count} assets from category")
        };
        let undo_label = self.library_undo.peek_undo().map_or_else(
            || "Undo".to_owned(),
            |entry| format!("Undo {}", entry.label),
        );
        let redo_label = self.library_undo.peek_redo().map_or_else(
            || "Redo".to_owned(),
            |entry| format!("Redo {}", entry.label),
        );

        let mut reveal = false;
        let mut find_similar = false;
        let mut do_copy = false;
        let mut do_cut = false;
        let mut do_paste = false;
        let mut do_select_all = false;
        let mut do_undo = false;
        let mut do_redo = false;
        let mut run_ext_action: Option<(
            assetcraft::InstalledExtension,
            assetcraft::ActionCapability,
        )> = None;
        let selected_formats_and_names: Vec<(Format, &str)> = ids
            .iter()
            .filter_map(|id| self.rows.iter().find(|r| r.asset.id == *id))
            .map(|r| (r.asset.format, r.asset.display_name.as_str()))
            .collect();
        let matching_ext_actions: Vec<(
            assetcraft::InstalledExtension,
            assetcraft::ActionCapability,
        )> = self
            .extensions_registry
            .enabled_actions_for(&selected_formats_and_names)
            .into_iter()
            .map(|(ext, act)| (ext.clone(), act.clone()))
            .collect();
        let trashed = self.rows[at].state.trashed;
        let idle = self.idle();
        let can_paste = idle && (self.can_import() || cut_cat.is_some());
        let shown = Menu::context(Word::plain("Asset actions"), response).show(ui, |ui, _| {
            reveal = MenuItem::new(SHOW_IN_FILE_MANAGER)
                .icon(IconSpec::svg(IconId::new("folder_open")))
                .enabled(self.file_manager_idle() && self.rows[at].asset.path.parent().is_some())
                .show(ui)
                .ran;
            if !trashed {
                if !self.disable_all_ai {
                    find_similar = MenuItem::new(Word::plain("Find visually similar"))
                        .icon(IconSpec::svg(IconId::new("search")))
                        .enabled(idle)
                        .show(ui)
                        .ran;
                }
                if !matching_ext_actions.is_empty() {
                    Menu::submenu_row(ui, Word::plain("Extensions"), |ui, _| {
                        for (ext, act) in &matching_ext_actions {
                            let label = format!("{} — {}", ext.manifest.name, act.label);
                            if MenuItem::new(label).enabled(idle).show(ui).ran {
                                run_ext_action = Some((ext.clone(), act.clone()));
                            }
                        }
                    });
                }
            }
            Divider::horizontal().show(ui);
            do_copy = MenuItem::new(copy_label.clone())
                .shortcut(desktop_clipboard::shortcut_hint("C"))
                .enabled(idle)
                .show(ui)
                .ran;
            if cut_cat.is_some() {
                do_cut = MenuItem::new(cut_label.clone())
                    .shortcut(desktop_clipboard::shortcut_hint("X"))
                    .enabled(idle)
                    .show(ui)
                    .ran;
            }
            do_paste = MenuItem::new(Word::plain("Paste"))
                .shortcut(desktop_clipboard::shortcut_hint("V"))
                .enabled(can_paste)
                .show(ui)
                .ran;
            do_select_all = MenuItem::new(Word::plain("Select all"))
                .shortcut(desktop_clipboard::shortcut_hint("A"))
                .enabled(idle)
                .show(ui)
                .ran;
            Divider::horizontal().show(ui);
            do_undo = MenuItem::new(undo_label.clone())
                .shortcut(desktop_clipboard::shortcut_hint("Z"))
                .enabled(idle && self.library_undo.can_undo())
                .show(ui)
                .ran;
            do_redo = MenuItem::new(redo_label.clone())
                .shortcut(desktop_clipboard::shortcut_shift_hint("Z"))
                .enabled(idle && self.library_undo.can_redo())
                .show(ui)
                .ran;
        });
        let acted = reveal
            || find_similar
            || do_copy
            || do_cut
            || do_paste
            || do_select_all
            || do_undo
            || do_redo
            || run_ext_action.is_some();
        if acted || shown.output.closed.is_some() {
            self.asset_menu_target = None;
        }
        if reveal {
            self.reveal_library_asset(at);
        } else if find_similar {
            let label = self.rows[at].asset.display_name.clone();
            self.request_find_similar_asset(target_id, label);
        } else if do_copy {
            self.copy_library_assets(ids, None);
        } else if do_cut {
            self.copy_library_assets(ids, cut_cat);
        } else if do_paste {
            self.paste_into_library();
        } else if do_select_all {
            self.select_all_library_assets();
        } else if do_undo {
            self.undo_library();
        } else if do_redo {
            self.redo_library();
        } else if let Some((ext, act)) = run_ext_action
            && let Some(library) = self.library.as_ref()
        {
            if act.options.is_empty() {
                self.submit(
                    Operation::RunExtensionAction {
                        catalog: library.path.clone(),
                        extension: ext,
                        action_id: act.id,
                        asset_ids: ids,
                        options: BTreeMap::new(),
                        browse: self.browse.clone(),
                    },
                    Word::plain("Running extension…"),
                );
            } else {
                self.extension_action_dialog =
                    Some(desktop_extensions::ExtensionActionDialog::new(
                        library.path.clone(),
                        ext,
                        act,
                        ids,
                    ));
            }
        }
        acted
    }
}

fn empty_state(ui: &mut Ui, icon: &'static str, title: &'static str, hint: &'static str) {
    ui.centered_and_justified(|ui| {
        ui.vertical_centered(|ui| {
            let gap = Env::of(ui).tokens.space.gap;
            Icon::new(IconSpec::svg(IconId::new(icon)))
                .size(ControlSize::Md)
                .show(ui);
            ui.add_space(gap.tight);
            Text::new(Word::plain(title))
                .role(TypeRole::BodyStrong)
                .show(ui);
            ui.add_space(gap.tight);
            Text::new(Word::plain(hint))
                .role(TypeRole::Caption)
                .shade(Shade::Muted)
                .show(ui);
        });
    });
}

fn property_table(ui: &mut Ui, title: &'static str, properties: &[(&'static str, String)]) {
    const NAME: ColumnKey = ColumnKey::new("property-name");
    const VALUE: ColumnKey = ColumnKey::new("property-value");
    ui.add_space(Env::of(ui).tokens.space.gap.section);
    Text::new(Word::plain(title))
        .role(TypeRole::SectionCaption)
        .shade(Shade::Muted)
        .show(ui);
    let columns = vec![
        ColumnSpec::new(NAME, Word::plain("Property"), ColumnWidth::Content).at_most(0.42),
        ColumnSpec::new(VALUE, Word::plain("Value"), ColumnWidth::fill(1.0)),
    ];
    // A preview can report several details under the same field name.
    let mut occurrences = HashMap::new();
    let rows: Vec<_> = properties
        .iter()
        .map(|(name, value)| {
            let occurrence = occurrences.entry(*name).or_insert(0usize);
            let row = ((*name, *occurrence), value);
            *occurrence += 1;
            row
        })
        .collect();
    let source = keyed(&rows, |(key, _)| *key).with_text(|((name, _), _)| Cow::Borrowed(*name));
    Table::new(Word::plain("File properties"), columns)
        .id_salt(title)
        .header(false)
        .select(SelectMode::None)
        .natural_height(true)
        .row_height(RowHeight::Text)
        .size(ControlSize::Sm)
        .sizing(Sizing::FillWidth)
        .striped(true)
        .show_items(ui, &source, &mut |_, cx| {
            let ((name, _), value) = rows[cx.at];
            ListRow::new(Word::plain(name))
                .cells(cx.cells())
                .striped(cx.row.striped)
                .cell_muted(NAME)
                .tooltip(Word::plain(name))
                .cell_lines(VALUE, value.clone())
                .cell_selectable(VALUE)
        });
}

fn single_column_zoom(content: f32, thumb: f32, surround: f32, gap: f32) -> f64 {
    let thumb = thumb.max(1.0);
    // Two columns fit while `2 * card + gap <= content`, i.e. `card <= (content - gap) / 2`.
    // Place the slider maximum just past that threshold so 100% zoom always lands on 1 column
    // filling the available width, with no dead zone above the 2-to-1 transition.
    let threshold_card = (content - gap) * 0.5;
    let threshold_zoom = f64::from(((threshold_card - surround) / thumb).max(0.6));
    threshold_zoom + 0.02
}

fn tile_zoom_controls(ui: &mut Ui, value: &mut f64, zoom: TileZoom) {
    let range = zoom.range();
    let _ = ControlRow::new().show(ui, |ui, _| {
        if chrome_icon("grid", "Smaller items")
            .size(ControlSize::Sm)
            .enabled(*value > *range.start())
            .show(ui)
            .clicked()
        {
            *value = zoom.step(*value, ZoomStep::Out);
        }
        let _ = Slider::new(
            Bind::bound(value).reset(zoom.default_value()),
            range.clone(),
        )
        .label(Word::plain("Item size"))
        .size(ControlSize::Sm)
        .show(ui);
        if chrome_icon("grid_small", "Larger items")
            .size(ControlSize::Sm)
            .enabled(*value < *range.end())
            .show(ui)
            .clicked()
        {
            *value = zoom.step(*value, ZoomStep::In);
        }
    });
}

fn thumb_size_for_zoom(zoom: f64) -> ThumbSize {
    if zoom < 1.2 {
        ThumbSize::Small
    } else if zoom < 2.0 {
        ThumbSize::Medium
    } else {
        ThumbSize::Large
    }
}

fn file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn format_local_date(date: chrono::DateTime<chrono::Local>) -> String {
    date.format("%Y-%m-%d %H:%M:%S").to_string()
}

fn set_tag_dialog_width(ui: &mut Ui) {
    let width = Env::of(ui).tokens.size.dialog.wrap;
    ui.set_width(width.min(ui.available_width()));
}

fn membership_chip(
    ui: &mut Ui,
    key: impl std::hash::Hash + std::fmt::Debug,
    icon: IconSpec<'_>,
    label: String,
    remove: String,
    max_width: f32,
    enabled: bool,
) -> bool {
    let env = Env::of(ui);
    let height = env.tokens.size.control.sm;
    let icon_side = env.tokens.size.icon.sm;
    let padding = env.tokens.space.pad.control;
    let gap = env.tokens.space.gap.tight;
    let painter = ContentPainterCx::new(ui.painter().clone(), &env, Ink::OnPanel);
    let label_width = painter.with_draw(|draw| {
        draw.layout(
            &TextRun::new(label.as_str()).role(TypeRole::Caption),
            f32::INFINITY,
        )
        .size()
        .x
    });
    let width = (padding + icon_side + 2.0 * gap + label_width.ceil() + height).min(max_width);
    let (rect, _) = ui.allocate_exact_size(
        craft::egui::vec2(width, height),
        craft::egui::Sense::hover(),
    );
    ui.painter().rect_filled(
        rect,
        UiTokens::corner(env.tokens.shape.radius.pill),
        craft::egui::Color32::from(craft::theme::Srgba::from(env.tokens.color.surface.control)),
    );

    let flow = Flow::new(rect, env.direction.is_rtl());
    let (remove_rect, flow) = flow.take_end(height);
    let (_, flow) = flow.take_start(padding);
    let (icon_rect, flow) = flow.take_start(icon_side);
    let (_, flow) = flow.take_start(gap);
    let (_, flow) = flow.take_end(gap);
    Icon::new(icon).size(ControlSize::Sm).show_at(
        ui,
        Rect::from_center_size(icon_rect.center(), craft::egui::Vec2::splat(icon_side)),
    );
    Text::new(label)
        .id_salt((&key, "label"))
        .role(TypeRole::Caption)
        .elide(Elide::Middle)
        .show_at(ui, flow.rect());
    chrome_icon("close", "Remove")
        .id_salt((key, "remove"))
        .label(remove.clone())
        .tooltip(remove)
        .size(ControlSize::Sm)
        .enabled(enabled)
        .show_at(ui, remove_rect)
        .clicked()
}

fn membership_label(name: &str, count: usize, selected: usize) -> String {
    if count == selected {
        name.to_owned()
    } else {
        format!("{name} ({count}/{selected})")
    }
}

fn category_path(categories: &[Category], category: &Category) -> String {
    let mut names = vec![category.name.as_str()];
    let mut parent = category.parent;
    while let Some(above) =
        parent.and_then(|id| categories.iter().find(|category| category.id == id))
    {
        if names.len() == categories.len() {
            break;
        }
        names.push(&above.name);
        parent = above.parent;
    }
    names.reverse();
    names.join(" / ")
}

fn notify_model_result(
    ctx: &Context,
    tone: Tone,
    summary: impl Into<craft::ui::runtime::env::Label>,
    details: Vec<String>,
) {
    toast::post(
        ctx,
        &WindowKey::main(),
        Toast::new(summary).tone(tone).lines(details),
    );
}

fn chrome_icon(icon: &'static str, label: &'static str) -> IconButton<'static> {
    chrome_icon_with(IconSpec::svg(IconId::new(icon)), label)
}

fn chrome_icon_with(icon: IconSpec<'static>, label: &'static str) -> IconButton<'static> {
    IconButton::new(icon)
        .label(Word::plain(label))
        .tooltip(Word::plain(label))
        .size(ControlSize::Md)
        .glyphs(GlyphRole::Tool)
        .variant(Variant::GHOST)
}

fn panel_padding(ui: &Ui) -> i8 {
    Env::of(ui).tokens.space.pad.regular.round() as i8
}

fn sidebar_width(ui: &Ui, hidden: bool) -> f32 {
    if hidden {
        return 0.0;
    }
    let rail = Env::of(ui).tokens.size.rail.width;
    let width = ui.ctx().content_rect().width();
    (width * 0.19)
        .clamp(rail * 3.0, rail * 6.0)
        .min(width * 0.24)
}

impl ShellApp for Desktop {
    fn frame_input(&mut self) -> FrameInput {
        FrameInput::new(self.environment.clone()).host(self.host.clone())
    }

    fn logic(&mut self, ctx: &Context) {
        self.suite_theme.sync_into_env(ctx, &mut self.environment);
        self.receive_work();
        self.receive_catalog_work();
        if self.onboarding_dialog.is_none()
            && self.library.is_none()
            && self.catalog_idle()
            && !self.any_modal_open()
            && let Some(path) = self.startup_auto_open_pending.take()
            && path.is_file()
        {
            self.submit(Operation::Open(path), Word::plain("Opening library…"));
        }
        if self.catalog_idle()
            && !self.any_modal_open()
            && let Some(check) = self.startup_recents_check.try_recv()
        {
            self.missing_recent_catalogs = check
                .result
                .into_iter()
                .filter(|path| self.recents.iter().any(|entry| entry.path() == path))
                .collect();
        }
        let path = self
            .files
            .directory
            .as_ref()
            .filter(|_| self.browsing_files && self.sidebar_selection != SidebarSelection::Trash)
            .map(|directory| directory.path.as_path());
        let wake = ctx.clone();
        self.directory_watch
            .set_path(path, move || wake.request_repaint());
        if self.idle()
            && !self.refreshing_directory
            && self.directory_watch.take_changed()
            && let Some(path) = path
        {
            self.refreshing_directory = true;
            let operation = Operation::RefreshDirectory(path.to_path_buf());
            self.queue
                .submit(Some("Folder refresh"), Priority::VISIBLE, move |_| {
                    block_on(operation.run(None))
                });
            if let Some(library) = &self.library {
                self.last_reconcile_at = Instant::now();
                self.background_jobs.enqueue(
                    library.path.clone(),
                    library.library.name.clone(),
                    IncrementalTask::Reconcile,
                    false,
                );
            }
        }
        if let Some(delay) = self
            .directory_watch
            .next_wake(self.idle() && !self.refreshing_directory)
        {
            ctx.request_repaint_after(delay);
        }
        {
            let wake_watch = ctx.clone();
            let active_catalog = self.library.as_ref().map(|lib| lib.path.as_path());
            let active_watches = self
                .library
                .as_ref()
                .map(|lib| lib.watch_folders.as_slice())
                .unwrap_or(&[]);
            self.watch_runtime
                .sync(active_catalog, active_watches, move || {
                    wake_watch.request_repaint();
                });
            let wake_scan = ctx.clone();
            if let Some(event) = self
                .watch_runtime
                .poll(self.catalog_idle(), move || wake_scan.request_repaint())
            {
                if let Some(library) = self.library.as_mut()
                    && library.path == event.catalog_path
                {
                    // Merge scan timestamps into the live watch list without clobbering
                    // watches added or removed while the background scan was running.
                    for updated in &event.watches {
                        if let Some(existing) = library
                            .watch_folders
                            .iter_mut()
                            .find(|w| w.id == updated.id)
                        {
                            existing.last_scan_unix_ms = updated.last_scan_unix_ms;
                        }
                    }
                    if event.imported > 0 {
                        self.pending_background_refresh = true;
                        self.set_status(
                            Tone::Good,
                            format!(
                                "Auto-imported {} new asset(s) ({} indexed)",
                                event.imported, event.indexed
                            ),
                            event.errors,
                        );
                    }
                }
                if let Some(dialog) = self.watch_folders_dialog.as_mut()
                    && dialog.catalog_path == event.catalog_path
                {
                    for updated in &event.watches {
                        if let Some(existing) =
                            dialog.watches.iter_mut().find(|w| w.id == updated.id)
                        {
                            existing.last_scan_unix_ms = updated.last_scan_unix_ms;
                        }
                    }
                    dialog.loading = false;
                }
            }
            if let Some(delay) = self.watch_runtime.next_wake() {
                ctx.request_repaint_after(delay);
            }
        }
        if let Some(message) = self.viewer.receive() {
            self.announcement = Some(message.english.to_owned());
        }
    }

    fn tick(&mut self, now: Instant) -> Option<Instant> {
        let reconcile_due = self
            .library
            .as_ref()
            .map(|_| self.last_reconcile_at + RECONCILE_INTERVAL);
        if !self.catalog_idle() || self.close_note_dialog {
            return reconcile_due;
        }
        let next_note = self
            .pending_notes
            .iter()
            .filter(|(_, note)| self.closing || note.retries < MAX_NOTE_RETRIES)
            .min_by_key(|(_, note)| note.due)
            .map(|(key, note)| {
                let due = if self.closing { now } else { note.due };
                (key.0.clone(), key.1, note.text.clone(), due)
            });
        let note_due = next_note.and_then(|(path, id, text, due)| {
            if due <= now {
                let operation = Operation::SaveNote(path, id, text);
                self.submit(operation, Word::plain("Saving notes…"));
                None
            } else {
                Some(due)
            }
        });
        match (note_due, reconcile_due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn close_requested(&mut self) -> CloseDecision {
        self.cancel_pending_pick();
        self.background_jobs.stop_all();
        self.watch_runtime.stop_watchers();
        if self.viewer.saving_comment()
            || self.catalog_job.is_some()
            || self.work.is_some()
            || self.file_transfer.is_some()
            || self.watch_runtime.is_scanning()
        {
            self.closing = true;
            return CloseDecision::Hold;
        }
        if self.pending_notes.is_empty() {
            CloseDecision::Close
        } else {
            self.closing = !self.close_note_dialog;
            CloseDecision::Hold
        }
    }

    fn ui(&mut self, ui: &mut Ui) {
        self.ui_with_frame_impl(ui, None);
    }
}

impl desktop_shell::FrameShellApp for Desktop {
    fn raw_input_hook(
        &mut self,
        ctx: &craft::egui::Context,
        raw_input: &mut craft::egui::RawInput,
    ) {
        if self
            .drag_out_staging
            .apply_wayland_self_drag_raw_input(ctx, raw_input)
        {
            drag::cancel(ctx, craft::behavior::CancelReason::HostChanged);
        }
        let opened = !self.browsing_files && self.library.is_some();
        let file_viewing = self.browsing_files && self.files.open_file.is_some();
        let viewing = file_viewing || (opened && self.viewed_position().is_some());
        let quick_binding = self.shortcuts.binding(ShortcutAction::QuickPreview);
        if !self.any_modal_open()
            && let Some(key) = quick_binding.to_egui_key()
            && handle_quick_preview_raw_input(
                raw_input,
                key,
                quick_binding.is_plain_space(),
                self.quick_preview_mode,
                viewing,
                self.viewer.accepts_quick_preview_close(ctx, true),
                &mut self.quick_preview_hold_started,
                std::time::Instant::now(),
            )
        {
            self.pending_quick_preview_close = true;
        }
    }

    fn ui_with_frame(&mut self, ui: &mut Ui, frame: Option<&eframe::Frame>) {
        self.ui_with_frame_impl(ui, frame);
    }
}

const QUICK_PREVIEW_HOLD_THRESHOLD: std::time::Duration = std::time::Duration::from_millis(250);

#[allow(clippy::too_many_arguments)]
fn handle_quick_preview_raw_input(
    raw_input: &mut craft::egui::RawInput,
    quick_key: craft::egui::Key,
    is_plain_space: bool,
    mode: QuickPreviewMode,
    viewing: bool,
    accepts_plain_space_close: bool,
    hold_started: &mut Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    if let Some(started) = *hold_started {
        let has_press = raw_input.events.iter().any(|event| {
            matches!(
                event,
                craft::egui::Event::Key {
                    key,
                    pressed: true,
                    ..
                } if *key == quick_key
            )
        });
        let has_release = raw_input.events.iter().any(|event| {
            matches!(
                event,
                craft::egui::Event::Key {
                    key,
                    pressed: false,
                    ..
                } if *key == quick_key
            )
        });
        // Strip every key-repeat press (even if the backend reports `repeat: false`) while the
        // shortcut key is being held so repeats cannot toggle playback or close/re-open the viewer.
        // If a backend emits a release+press pair in the same frame for auto-repeat, treat it as a
        // repeat rather than a real release.
        let mut stripped_press = false;
        raw_input.events.retain(|event| match event {
            craft::egui::Event::Key {
                key, pressed: true, ..
            } if *key == quick_key => {
                stripped_press = true;
                false
            }
            craft::egui::Event::Key {
                key,
                pressed: false,
                ..
            } if *key == quick_key && has_press => false,
            craft::egui::Event::Text(text) if stripped_press && is_plain_space && text == " " => {
                false
            }
            _ => true,
        });
        if has_release && !has_press {
            *hold_started = None;
            return match mode {
                QuickPreviewMode::Toggle => false,
                QuickPreviewMode::Hold => true,
                QuickPreviewMode::Hybrid => {
                    now.saturating_duration_since(started) >= QUICK_PREVIEW_HOLD_THRESHOLD
                }
            };
        }
        return false;
    }

    if viewing && is_plain_space && accepts_plain_space_close {
        return consume_plain_space_raw_input(raw_input);
    }

    false
}

fn consume_plain_space_raw_input(raw_input: &mut craft::egui::RawInput) -> bool {
    let mut consumed = false;
    raw_input.events.retain(|event| match event {
        craft::egui::Event::Key {
            key: craft::egui::Key::Space,
            pressed: true,
            repeat: false,
            modifiers,
            ..
        } if !modifiers.any() => {
            consumed = true;
            false
        }
        craft::egui::Event::Text(text) if consumed && text == " " => false,
        _ => true,
    });
    consumed
}

impl Desktop {
    fn ui_with_frame_impl(&mut self, ui: &mut Ui, frame: Option<&eframe::Frame>) {
        self.previews.begin_frame(ui.ctx());
        let opened = !self.browsing_files && self.library.is_some();
        let file_viewing = self.browsing_files && self.files.open_file.is_some();
        let mut viewing = file_viewing || (opened && self.viewed_position().is_some());
        // Consume Quick Preview (`Spacebar` by default) before toolbar/sidebar/grid widgets run
        // so focused chrome buttons or collection rows cannot steal Space and shift focus instead
        // of opening the selected asset/file.
        if !viewing && self.workspace_shortcuts_enabled(ui.ctx()) {
            if self.browsing_files {
                if self.file_manager_idle()
                    && !self.files.editing_directory_address
                    && let Some(index) = self
                        .files
                        .file_selection
                        .lead
                        .or_else(|| self.files.file_selection.items.first().copied())
                    && self
                        .files
                        .directory
                        .as_ref()
                        .and_then(|dir| dir.entries.get(index))
                        .is_some_and(|entry| !entry.directory)
                    && self.shortcuts.consume(ShortcutAction::QuickPreview, ui)
                {
                    self.quick_preview_hold_started = Some(std::time::Instant::now());
                    self.open_entry(index);
                    viewing = true;
                    ui.ctx().request_repaint();
                }
            } else if opened
                && self.idle()
                && let Some(id) = self
                    .selection
                    .lead
                    .and_then(GridEntry::asset)
                    .or_else(|| self.selected_library_asset_ids(None).into_iter().next())
                && let Some(&at) = self.positions.get(&id)
                && self.shortcuts.consume(ShortcutAction::QuickPreview, ui)
            {
                self.quick_preview_hold_started = Some(std::time::Instant::now());
                self.open_asset(at, ui.ctx());
                viewing = true;
                ui.ctx().request_repaint();
            }
        }
        let width = ui.ctx().content_rect().width()
            - sidebar_width(ui, self.navigation_hidden)
            - sidebar_width(ui, self.inspector_hidden);
        let env = Env::of(ui);
        let pad = f32::from(panel_padding(ui));
        let inset = env.tokens.space.gap.inline;
        let content = (width - 2.0 * (pad + inset)).max(1.0);
        let caption = if self.browsing_files {
            if self.files.show_file_labels {
                CaptionPlace::Below
            } else {
                CaptionPlace::None
            }
        } else if self.show_details {
            CaptionPlace::Below
        } else {
            CaptionPlace::None
        };
        let detail = !self.browsing_files && self.show_details;
        let style = StyleCx::of_env(ui.ctx(), &env);
        let surround = Tile::around_picture(&style, caption, detail).width();
        let gap = if detail {
            env.tokens.space.gap.stack
        } else {
            0.0
        };
        let next_zoom_limit =
            single_column_zoom(content, env.tokens.size.thumb.card, surround, gap);
        self.zoom = if self.zoom >= self.zoom_limit - 1e-6 {
            next_zoom_limit
        } else {
            self.zoom.clamp(0.6, next_zoom_limit)
        };
        self.zoom_limit = next_zoom_limit;
        let shell = AppShell::new(WindowKey::main()).title_bar(
            |_| None,
            |ui, _, app: &mut Self| {
                let output = TitleBar::new()
                    .show(ui, |ui, _| app.workspace_header(ui))
                    .output;
                if output.close_requested {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                }
            },
        );
        shell
            .status(
                true,
                |_| None,
                move |ui, _, app| app.window_status(ui, viewing, opened),
            )
            .body_label(Word::plain(if viewing {
                "Asset viewer"
            } else if opened {
                "Library"
            } else {
                "File Browser"
            }))
            .body(|ui, _, app| {
                if opened {
                    DropVeil::new(Word::plain("Drop files to import")).show_with_files(
                        ui,
                        |ui, drop| {
                            if let Some(drop) = drop {
                                app.import_window_drop(drop);
                            }
                            app.workspace(ui, false);
                        },
                    );
                } else {
                    app.workspace(ui, true);
                }
            })
            .show(ui, self);
        let modal_open = self.any_modal_open();
        self.previews.end_frame(ui.ctx(), modal_open || viewing);
        if !self.any_modal_open()
            && !ui.ctx().egui_wants_keyboard_input()
            && ui.input_mut(|input| {
                input.consume_key(craft::egui::Modifiers::COMMAND, craft::egui::Key::Comma)
            })
        {
            self.open_preferences(None);
        }
        self.file_name_dialog(ui);
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        self.empty_system_trash_dialog(ui);
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        self.restore_trash_dialog(ui);
        #[cfg(target_os = "macos")]
        self.trash_access_intro(ui);
        self.create_library_dialog(ui);
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        self.move_recovery_dialog(ui);
        self.upgrade_dialog(ui);
        self.alert_dialog(ui);
        self.missing_recent_catalogs_dialog(ui);
        self.category_delete_dialog(ui);
        self.smart_folder_dialog(ui);
        self.smart_folder_delete_dialog(ui);
        self.duplicates_dialog(ui);
        self.watch_folders_dialog(ui);
        self.extensions_manager_dialog(ui);
        self.extension_action_dialog(ui);
        self.extension_sources_dialog(ui);
        if !self.disable_all_ai {
            self.ocr_download_dialog(ui);
        }
        self.preferences_dialog(ui);
        self.onboarding_dialog(ui);
        self.library_delete_dialog(ui);
        self.library_conversion_dialog(ui);
        self.jobs_dialog(ui);
        self.managed_resources_dialog(ui);
        self.import_options_dialog(ui);
        self.empty_trash_dialog(ui);
        self.relink_dialogs(ui);
        self.tag_editor_dialog(ui);
        self.add_tags_dialog(ui);
        self.unsaved_notes_dialog(ui);
        if self.closing
            && self.catalog_job.is_none()
            && self.work.is_none()
            && self.file_transfer.is_none()
            && self.pending_notes.is_empty()
            && !self.viewer.saving_comment()
        {
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        } else if self.closing && self.catalog_idle() {
            ui.ctx().request_repaint();
        }
        self.panels.pump_with(&mut self.dialogs, frame);
        self.drag_out_staging.ensure_platform_ready(frame);
        let drag_errors = self.drag_out_staging.take_async_errors();
        if !drag_errors.is_empty() {
            self.set_status(
                Tone::Warn,
                "Could not export dragged assets".to_owned(),
                drag_errors,
            );
        }
        self.drive_outbound_drag(ui, frame);
        self.paint_drag_preview(ui);
        self.receive_pick(ui.ctx());
        self.dialogs.run(ui);
        if (!viewing && (!self.browsing_files || self.file_manager_idle())) || modal_open {
            self.pending_quick_preview_close = false;
            if modal_open {
                self.quick_preview_hold_started = None;
            }
        }
        if viewing && !modal_open {
            let quick_binding = self.shortcuts.binding(ShortcutAction::QuickPreview);
            let close_preview = std::mem::take(&mut self.pending_quick_preview_close)
                || (self.quick_preview_hold_started.is_none()
                    && self
                        .viewer
                        .accepts_quick_preview_close(ui.ctx(), quick_binding.is_plain_space())
                    && quick_binding.consume(ui));
            if close_preview {
                self.quick_preview_hold_started = None;
                if self.browsing_files {
                    self.file_viewer_action(ViewerAction::Back);
                } else {
                    self.viewer_action(ViewerAction::Back, ui.ctx());
                }
            } else if let Some(action) = self.viewer.keyboard(ui) {
                if matches!(action, ViewerAction::Back) {
                    self.quick_preview_hold_started = None;
                }
                if self.browsing_files {
                    self.file_viewer_action(action);
                } else {
                    self.viewer_action(action, ui.ctx());
                }
            }
        }
        for status in self.pending_toasts.drain(..) {
            toast::post(
                ui.ctx(),
                &WindowKey::main(),
                Toast::new(status.summary)
                    .tone(status.tone)
                    .lines(status.details),
            );
        }
        if let Some(message) = self.announcement.take() {
            announce(ui.ctx(), message, Politeness::Polite);
        }
    }
}

fn startup_path_arg<I>(args: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    args.into_iter()
        .skip(1)
        .find(|arg| !arg.to_str().is_some_and(|s| s.starts_with("-psn_")))
        .map(PathBuf::from)
}

fn main() -> eframe::Result {
    if let Some(code) = craft::dwg::serve_if_asked() {
        std::process::exit(code);
    }
    craft::dwg::use_own_worker();
    let backend = Backend::from_env();
    let mut frame = decide_for(Prefix::new("ASSETCRAFT"), backend, TitleBarPref::Integrated);
    if matches!(frame.frame, WindowFrame::Native) {
        frame = decide(
            Os::current(),
            Runtime::current(),
            backend,
            &frame.desktop,
            WindowKind::Main,
            TitleBarPref::Integrated,
            Some("app"),
        );
    }
    let spec = AppSpec::new(
        APP_ID,
        "AssetCraft",
        Defaults::new([1200.0, 760.0], [420.0, 320.0]),
    )
    .frame(frame);
    let catalog = startup_path_arg(std::env::args_os());
    desktop_shell::run(spec, move |ctx, render_state| {
        let mut desktop = Desktop::new(ctx);
        desktop.viewer.set_scene_gpu(render_state, ctx);
        if let Some(catalog) = catalog {
            desktop.startup_auto_open_pending = None;
            if catalog.is_dir()
                && catalog.extension().is_some_and(|ext| ext == "assetcraft")
                && catalog.join(LIBRARY_CATALOG).is_file()
            {
                desktop.submit(
                    Operation::Open(catalog.join(LIBRARY_CATALOG)),
                    Word::plain("Opening library…"),
                );
            } else if catalog.is_dir() {
                desktop.read_directory(std::path::absolute(&catalog).unwrap_or(catalog), None);
            } else {
                desktop.submit(Operation::Open(catalog), Word::plain("Importing library…"));
            }
        } else {
            desktop.show_file_browser();
        }
        desktop
    })
}

#[cfg(test)]
mod file_workspace_render_tests {
    use super::*;

    #[test]
    fn status_buttons_fit_inside_the_bottom_bar() {
        use craft::egui::{Pos2, RawInput, Rect, vec2};
        use craft::ui::{runtime::InstallSpec, shell::embed};

        let ctx = Context::default();
        let spec = InstallSpec::new(
            Default::default(),
            Arc::new(craft::window::system::NoWindows),
        );
        let fonts = craft::ui::fonts::UiFonts::new(&craft::ui::fonts::I18nScripts);
        embed::install(&ctx, spec, &fonts).expect("install Craft UI");
        ctx.enable_accesskit();
        let mut desktop = Desktop::new(&ctx);
        embed::before_input(&ctx, |_| desktop.frame_input());
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1050.0, 800.0))),
                ..Default::default()
            },
            |ui| ShellApp::ui(&mut desktop, ui),
        );
        output.textures_delta.clear();
        let tree = output.platform_output.accesskit_update.unwrap();
        let bounds = |label: &str| {
            tree.nodes
                .iter()
                .find(|(_, node)| node.label().is_some_and(|name| name.starts_with(label)))
                .and_then(|(_, node)| node.bounds())
                .unwrap_or_else(|| panic!("missing {label}"))
        };
        let bar = bounds("Status");
        for label in [
            "Jobs",
            "AI ·",
            "Hide file labels",
            "Smaller items",
            "Item size",
            "Larger items",
        ] {
            let button = bounds(label);
            assert!(
                button.y0 >= bar.y0 && button.y1 <= bar.y1,
                "{label}: {button:?}, bottom bar: {bar:?}"
            );
            assert!(
                ((button.y0 + button.y1 - bar.y0 - bar.y1) / 2.0).abs() <= 1.0,
                "{label} is off center"
            );
        }
    }

    #[test]
    fn jobs_dialog_copies_selected_details_and_complete_reports() {
        use craft::egui::{
            Event, Key, Modifiers, OutputCommand, PointerButton, Pos2, RawInput, Rect, vec2,
        };
        use craft::ui::{runtime::InstallSpec, shell::embed};

        let ctx = Context::default();
        let spec = InstallSpec::new(
            Default::default(),
            Arc::new(craft::window::system::NoWindows),
        );
        let fonts = craft::ui::fonts::UiFonts::new(&craft::ui::fonts::I18nScripts);
        embed::install(&ctx, spec, &fonts).expect("install Craft UI");
        ctx.enable_accesskit();
        let mut desktop = Desktop::new(&ctx);
        desktop.job_history_open = true;
        desktop.record_job(
            "Importing assets".into(),
            Status {
                tone: Tone::Warn,
                summary: "One file skipped".into(),
                details: vec!["The file is unavailable.".into()],
            },
        );

        let mut render = |events| {
            embed::before_input(&ctx, |_| desktop.frame_input());
            let mut output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1050.0, 800.0))),
                    events,
                    ..Default::default()
                },
                |ui| ShellApp::ui(&mut desktop, ui),
            );
            output.textures_delta.clear();
            output.platform_output
        };
        render(vec![]);
        let tree = render(vec![]).accesskit_update.unwrap();
        let position = |label| {
            let bounds = tree
                .nodes
                .iter()
                .find(|(_, node)| node.label() == Some(label))
                .and_then(|(_, node)| node.bounds())
                .unwrap_or_else(|| panic!("missing {label}"));
            Pos2::new(
                ((bounds.x0 + bounds.x1) / 2.0) as f32,
                ((bounds.y0 + bounds.y1) / 2.0) as f32,
            )
        };
        let click = |pos, pressed| Event::PointerButton {
            pos,
            pressed,
            button: PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        let details = position("Job details");
        render(vec![Event::PointerMoved(details), click(details, true)]);
        render(vec![click(details, false)]);
        render(vec![Event::Key {
            key: Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        }]);
        let selection = render(vec![Event::Copy]);
        assert!(
            selection
                .commands
                .contains(&OutputCommand::CopyText("The file is unavailable.".into(),))
        );

        let copy = position("Copy job report");
        render(vec![Event::PointerMoved(copy), click(copy, true)]);
        let report = render(vec![click(copy, false)]);
        assert!(report.commands.contains(&OutputCommand::CopyText(
            "Importing assets\nOne file skipped\nThe file is unavailable.".into(),
        )));
    }

    fn collect_widget_id_errors(shape: &craft::egui::Shape, errors: &mut Vec<String>) {
        use craft::egui::Shape;
        match shape {
            Shape::Text(text)
                if text.galley.text().contains("use of ")
                    && text.galley.text().contains(" ID ") =>
            {
                errors.push(format!("{} at {:?}", text.galley.text(), text.pos));
            }
            Shape::Vec(shapes) => shapes
                .iter()
                .for_each(|shape| collect_widget_id_errors(shape, errors)),
            _ => {}
        }
    }

    #[test]
    fn inspector_property_rows_have_distinct_ids() {
        use craft::egui::{CentralPanel, Pos2, RawInput, Rect, Shape, vec2};
        use craft::ui::{runtime::InstallSpec, shell::embed};

        fn contains_text(shape: &Shape, text: &str) -> bool {
            match shape {
                Shape::Text(shape) => shape.galley.text() == text,
                Shape::Vec(shapes) => shapes.iter().any(|shape| contains_text(shape, text)),
                _ => false,
            }
        }

        let ctx = Context::default();
        let spec = InstallSpec::new(
            Default::default(),
            Arc::new(craft::window::system::NoWindows),
        );
        let fonts = craft::ui::fonts::UiFonts::new(&craft::ui::fonts::I18nScripts);
        embed::install(&ctx, spec, &fonts).expect("install Craft UI");
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(430.0, 680.0))),
                ..Default::default()
            },
            |ui| {
                CentralPanel::default().show(ui, |ui| {
                    property_table(
                        ui,
                        "Properties",
                        &[
                            ("Preview detail", "Missing layer data".into()),
                            ("Preview detail", "Missing color profile".into()),
                        ],
                    );
                    property_table(
                        ui,
                        "Metadata",
                        &[("Preview detail", "Additional metadata".into())],
                    );
                });
            },
        );
        output.textures_delta.clear();
        let has_text = |text| {
            output
                .shapes
                .iter()
                .any(|shape| contains_text(&shape.shape, text))
        };
        assert!(has_text("Missing layer data"));
        assert!(has_text("Missing color profile"));
        assert!(has_text("Additional metadata"));
        let mut errors = Vec::new();
        for shape in &output.shapes {
            collect_widget_id_errors(&shape.shape, &mut errors);
        }
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn preferences_window_all_pages_have_distinct_widget_ids() {
        use craft::egui::{Pos2, RawInput, Rect, vec2};
        use craft::ui::{runtime::InstallSpec, shell::embed};

        let ctx = Context::default();
        let spec = InstallSpec::new(
            Default::default(),
            Arc::new(craft::window::system::NoWindows),
        );
        let fonts = craft::ui::fonts::UiFonts::new(&craft::ui::fonts::I18nScripts);
        embed::install(&ctx, spec, &fonts).expect("install Craft UI");
        let mut desktop = Desktop::new(&ctx);
        desktop.onboarding_dialog = None;

        for page in ["appearance", "general", "ocr", "semantic"] {
            desktop.preferences_dialog = Some(PreferencesDialog::open(
                desktop.current_global_preferences(),
                Some(page),
            ));
            for size in [vec2(1050.0, 800.0), vec2(760.0, 580.0)] {
                embed::before_input(&ctx, |_| desktop.frame_input());
                let mut output = ctx.run_ui(
                    RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |ui| ShellApp::ui(&mut desktop, ui),
                );
                output.textures_delta.clear();
                let mut errors = Vec::new();
                for shape in &output.shapes {
                    collect_widget_id_errors(&shape.shape, &mut errors);
                }
                assert!(
                    errors.is_empty(),
                    "prefs page {page} at {size:?}: {errors:?}"
                );
            }
        }
    }

    #[test]
    fn onboarding_wizard_all_steps_have_distinct_widget_ids() {
        use craft::egui::{Pos2, RawInput, Rect, vec2};
        use craft::ui::{runtime::InstallSpec, shell::embed};
        use desktop_onboarding::OnboardingStep;

        let ctx = Context::default();
        let spec = InstallSpec::new(
            Default::default(),
            Arc::new(craft::window::system::NoWindows),
        );
        let fonts = craft::ui::fonts::UiFonts::new(&craft::ui::fonts::I18nScripts);
        embed::install(&ctx, spec, &fonts).expect("install Craft UI");
        let mut desktop = Desktop::new(&ctx);

        for step in [
            OnboardingStep::Appearance,
            OnboardingStep::LocalAi,
            OnboardingStep::Ready,
        ] {
            let mut dialog = OnboardingDialog::new(
                desktop.disable_all_ai,
                desktop.auto_ocr,
                desktop.semantic_profile,
                desktop.semantic_perf,
                desktop.semantic_compute,
            );
            dialog.step = step;
            desktop.onboarding_dialog = Some(dialog);
            for size in [vec2(1050.0, 800.0), vec2(760.0, 580.0)] {
                embed::before_input(&ctx, |_| desktop.frame_input());
                let mut output = ctx.run_ui(
                    RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                        ..Default::default()
                    },
                    |ui| ShellApp::ui(&mut desktop, ui),
                );
                output.textures_delta.clear();
                let mut errors = Vec::new();
                for shape in &output.shapes {
                    collect_widget_id_errors(&shape.shape, &mut errors);
                }
                assert!(
                    errors.is_empty(),
                    "onboarding {step:?} at {size:?}: {errors:?}"
                );
            }
        }
    }

    #[test]
    fn disable_all_ai_hides_ai_chrome_and_restores_opt_in_settings_cleanly() {
        use craft::egui::{Pos2, RawInput, Rect, vec2};
        use craft::ui::{runtime::InstallSpec, shell::embed};
        use desktop_onboarding::OnboardingStep;

        let ctx = Context::default();
        let spec = InstallSpec::new(
            Default::default(),
            Arc::new(craft::window::system::NoWindows),
        );
        let fonts = craft::ui::fonts::UiFonts::new(&craft::ui::fonts::I18nScripts);
        embed::install(&ctx, spec, &fonts).expect("install Craft UI");
        ctx.enable_accesskit();

        let mut desktop = Desktop::new(&ctx);
        desktop.onboarding_dialog = None;

        // Configure non-default opt-in AI preferences before disabling AI.
        let mut custom = desktop.current_global_preferences();
        custom.auto_ocr = false;
        custom.semantic_profile = assetcraft::SemanticModelProfile::MaxEmbeddingGemma2;
        custom.semantic_perf = SemanticPerfProfile::Eco;
        custom.semantic_compute = assetcraft::ComputeDevicePreference::CpuOnly;
        custom.semantic_search_mode = assetcraft::SearchMode::Semantic;
        desktop.apply_global_preferences(None, custom.clone());
        assert!(desktop.semantic_search_ctx().is_some());

        let render_tree = |desktop: &mut Desktop| {
            embed::before_input(&ctx, |_| desktop.frame_input());
            let mut output = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1050.0, 800.0))),
                    ..Default::default()
                },
                |ui| ShellApp::ui(desktop, ui),
            );
            output.textures_delta.clear();
            let mut errors = Vec::new();
            for shape in &output.shapes {
                collect_widget_id_errors(&shape.shape, &mut errors);
            }
            assert!(errors.is_empty(), "widget id errors: {errors:?}");
            output.platform_output.accesskit_update.unwrap()
        };
        let has_label_prefix = |tree: &craft::egui::accesskit::TreeUpdate, prefix: &str| {
            tree.nodes
                .iter()
                .any(|(_, node)| node.label().is_some_and(|name| name.starts_with(prefix)))
        };

        // Baseline: AI pill is visible.
        let before = render_tree(&mut desktop);
        assert!(has_label_prefix(&before, "Jobs"));
        assert!(has_label_prefix(&before, "AI ·"));

        // Enable the master "Disable all AI features" toggle.
        let baseline = desktop.current_global_preferences();
        let mut disabled = baseline.clone();
        disabled.disable_all_ai = true;
        desktop.apply_global_preferences(Some(&baseline), disabled);

        assert!(desktop.disable_all_ai);
        assert!(desktop.semantic_search_ctx().is_none());
        assert_eq!(
            desktop.displayed_search_mode,
            assetcraft::SearchMode::Keyword
        );

        let after_disable = render_tree(&mut desktop);
        assert!(has_label_prefix(&after_disable, "Jobs"));
        assert!(
            !has_label_prefix(&after_disable, "AI ·"),
            "AI status pill should be hidden when disable_all_ai is true"
        );

        // Opening Preferences (even targeting "semantic") falls back to General and hides AI pages.
        desktop.preferences_dialog = Some(PreferencesDialog::open(
            desktop.current_global_preferences(),
            Some("semantic"),
        ));
        let prefs_tree = render_tree(&mut desktop);
        assert!(!has_label_prefix(&prefs_tree, "Local OCR"));
        assert!(!has_label_prefix(&prefs_tree, "Semantic AI"));
        assert!(has_label_prefix(&prefs_tree, "Disable all AI features"));
        desktop.preferences_dialog = None;

        // Onboarding skips LocalAi step cleanly when AI is disabled.
        for step in [
            OnboardingStep::Appearance,
            OnboardingStep::LocalAi,
            OnboardingStep::Ready,
        ] {
            let mut dialog = OnboardingDialog::new(
                desktop.disable_all_ai,
                desktop.auto_ocr,
                desktop.semantic_profile,
                desktop.semantic_perf,
                desktop.semantic_compute,
            );
            dialog.step = step;
            desktop.onboarding_dialog = Some(dialog);
            let tree = render_tree(&mut desktop);
            assert!(!has_label_prefix(&tree, "Local AI & OCR"));
        }
        desktop.onboarding_dialog = None;

        // Toggle AI back on and verify previous opt-in settings and UI controls are restored.
        let prev = desktop.current_global_preferences();
        let mut reenabled = prev.clone();
        reenabled.disable_all_ai = false;
        desktop.apply_global_preferences(Some(&prev), reenabled);

        assert!(!desktop.disable_all_ai);
        assert!(!desktop.auto_ocr);
        assert_eq!(
            desktop.semantic_profile,
            assetcraft::SemanticModelProfile::MaxEmbeddingGemma2
        );
        assert_eq!(desktop.semantic_perf, SemanticPerfProfile::Eco);
        assert_eq!(
            desktop.semantic_compute,
            assetcraft::ComputeDevicePreference::CpuOnly
        );
        assert_eq!(
            desktop.semantic_search_mode,
            assetcraft::SearchMode::Semantic
        );
        assert_eq!(
            desktop.displayed_search_mode,
            assetcraft::SearchMode::Semantic
        );
        assert!(desktop.semantic_search_ctx().is_some());

        let restored = render_tree(&mut desktop);
        assert!(has_label_prefix(&restored, "AI ·"));
    }

    #[test]
    fn file_workspace_widgets_have_distinct_ids() {
        use craft::egui::{RawInput, Rect, vec2};

        use craft::ui::runtime::InstallSpec;
        use craft::ui::shell::embed;
        let ctx = Context::default();
        let spec = InstallSpec::new(
            Default::default(),
            Arc::new(craft::window::system::NoWindows),
        );
        let fonts = craft::ui::fonts::UiFonts::new(&craft::ui::fonts::I18nScripts);
        embed::install(&ctx, spec, &fonts).expect("install Craft UI");
        let mut desktop = Desktop::new(&ctx);
        let fixture = tempfile::tempdir().unwrap();
        let nested = fixture.path().join("nested/more/nested/another");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(fixture.path().join("example.txt"), b"fixture").unwrap();
        desktop.catalog_job = Some(CatalogJob {
            title: Word::plain("Converting library…"),
            catalog: fixture.path().join("catalog.sqlite"),
            library_name: "Fixture".to_owned(),
            protected_paths: vec![fixture.path().join("catalog.sqlite")],
        });
        let queued = fixture.path().join("queued.assetcraft");
        desktop.submit(
            Operation::ConvertLibrary(queued, fixture.path().join("managed"), false),
            Word::plain("Converting library…"),
        );
        desktop.job_history_open = true;
        for _ in 0..7 {
            desktop.record_job("Converting library".to_owned(), Desktop::completed_job());
        }
        desktop.record_job(
            "Importing assets".to_owned(),
            Status {
                tone: Tone::Warn,
                summary: "Original kept".to_owned(),
                details: vec![
                    fixture
                        .path()
                        .join("a long path")
                        .join("example.png")
                        .display()
                        .to_string(),
                ],
            },
        );
        desktop.browsing_files = false;
        assert!(desktop.file_manager_idle());
        assert!(!desktop.catalog_idle());
        desktop.files.file_filter = "no match".to_owned();
        desktop.reveal_file(fixture.path().join("example.txt"));
        assert!(desktop.browsing_files);
        assert!(desktop.work.is_some());
        let shown = block_on(
            Operation::ReadDirectory(
                fixture.path().to_path_buf(),
                None,
                Some("example.txt".into()),
            )
            .run(None),
        );
        desktop.apply_work(shown, None, None);
        let directory = desktop.files.directory.as_ref().unwrap();
        let [index] = desktop.files.file_selection.items.as_slice() else {
            panic!("expected the revealed file to be selected");
        };
        assert_eq!(directory.entries[*index].name, "example.txt");
        assert!(desktop.files.file_filter.is_empty());
        for path in [fixture.path(), &nested, fixture.path()] {
            desktop
                .files
                .replace_directory(Directory::read(path.to_path_buf()).unwrap());
            for display in [DisplayMode::List, DisplayMode::Grid, DisplayMode::Justified] {
                desktop.display = display;
                embed::before_input(&ctx, |_| desktop.frame_input());
                let mut output = ctx.run_ui(
                    RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            Default::default(),
                            vec2(1050.0, 800.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        ShellApp::ui(&mut desktop, ctx);
                    },
                );
                output.textures_delta.clear();
                let mut errors = Vec::new();
                output
                    .shapes
                    .iter()
                    .for_each(|shape| collect_widget_id_errors(&shape.shape, &mut errors));
                assert!(
                    errors.is_empty(),
                    "{} {display:?}: {errors:?}",
                    path.display()
                );
            }
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
#[test]
fn single_column_zoom_places_slider_max_at_two_to_one_column_boundary() {
    let content = 868.0_f32;
    let thumb = 128.0_f32;
    let surround = 0.0_f32;
    let gap = 8.0_f32;
    let max_zoom = single_column_zoom(content, thumb, surround, gap);
    let cols_at_max =
        (((content + gap) / (max_zoom as f32 * thumb + surround + gap)).floor() as usize).max(1);
    let cols_just_below = (((content + gap) / ((max_zoom as f32 - 0.05) * thumb + surround + gap))
        .floor() as usize)
        .max(1);
    assert_eq!(cols_at_max, 1);
    assert_eq!(cols_just_below, 2);
}

#[test]
fn managed_publication_preserves_a_standalone_catalog_with_the_package_extension() {
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("Library.assetcraft");
    let existing = fixture.path().join("Library - Managed.assetcraft");
    std::fs::write(&source, b"linked catalog").unwrap();
    std::fs::create_dir(&existing).unwrap();
    std::fs::write(existing.join(LIBRARY_CATALOG), b"existing package").unwrap();
    let stage = tempfile::tempdir_in(fixture.path()).unwrap();
    std::fs::write(stage.path().join(LIBRARY_CATALOG), b"new package").unwrap();

    let destination = publish_converted_library(
        stage.path(),
        fixture.path(),
        std::ffi::OsStr::new("Library"),
    )
    .unwrap();
    assert_eq!(
        destination,
        fixture.path().join("Library - Managed (2).assetcraft")
    );
    assert_eq!(std::fs::read(&source).unwrap(), b"linked catalog");
    assert_eq!(
        std::fs::read(existing.join(LIBRARY_CATALOG)).unwrap(),
        b"existing package"
    );
    assert_eq!(
        std::fs::read(destination.join(LIBRARY_CATALOG)).unwrap(),
        b"new package"
    );
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
#[test]
fn desktop_managed_conversion_reopens_after_the_linked_folder_moves() {
    let fixture = tempfile::tempdir().unwrap();
    let linked_folder = fixture.path().join("Linked.assetcraft");
    let source = linked_folder.join(LIBRARY_CATALOG);
    let managed_folder = fixture.path().join("libraries");
    std::fs::create_dir(&linked_folder).unwrap();
    block_on(async {
        Catalog::create(&source, "Linked")
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
        let (converted, library, _) = convert_library(&source, &managed_folder, false)
            .await
            .unwrap();
        assert_eq!(library.kind, LibraryKind::Managed);
        assert!(converted.starts_with(managed_folder.canonicalize().unwrap()));
        std::fs::rename(
            &linked_folder,
            fixture.path().join("Linked-moved.assetcraft"),
        )
        .unwrap();
        let mut catalog = Catalog::open(&converted).await.unwrap();
        assert_eq!(catalog.library().id, library.id);
        assert_eq!(catalog.library().kind, LibraryKind::Managed);
        assert!(catalog.find("").await.unwrap().is_empty());
    });
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
#[test]
fn catalog_jobs_wait_in_order_and_continue_after_a_failure() {
    use std::sync::mpsc;

    let ctx = Context::default();
    let mut desktop = Desktop::new(&ctx);
    let fixture = tempfile::tempdir().unwrap();
    let active = fixture.path().join("active.assetcraft");
    let missing = fixture.path().join("missing.assetcraft");
    let source = fixture.path().join("next.assetcraft");
    let (release, held) = mpsc::channel();
    desktop.catalog_job = Some(CatalogJob {
        title: Word::plain("Converting library…"),
        catalog: active.clone(),
        library_name: "Active".to_owned(),
        protected_paths: vec![catalog_protected_root(&active)],
    });
    desktop
        .catalog_queue
        .submit((), Priority::VISIBLE, move |_| {
            held.recv().unwrap();
            Ok(Update::FileOpened)
        });

    for path in [&active, &missing, &source, &source] {
        desktop.submit(
            Operation::ConvertLibrary(path.clone(), fixture.path().join("managed"), false),
            Word::plain("Converting library…"),
        );
    }
    assert_eq!(
        desktop
            .queued_catalog_jobs
            .iter()
            .map(|(job, _)| &job.catalog)
            .collect::<Vec<_>>(),
        [&missing, &source]
    );
    assert!(desktop.file_manager_idle());

    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while desktop.catalog_job.is_some() {
        desktop.receive_catalog_work();
        assert!(Instant::now() < deadline, "catalog queue did not drain");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(desktop.queued_catalog_jobs.is_empty());
    assert_eq!(desktop.job_reports.len(), 3);
    assert!(desktop.job_reports[0].0.contains("next.assetcraft"));
    assert!(matches!(desktop.job_reports[1].1.tone, Tone::Bad));
    assert!(desktop.job_reports[2].0.ends_with("Active"));
}

#[test]
fn file_manager_blocks_mutations_overlapping_active_jobs_or_open_library() {
    let ctx = Context::default();
    let mut desktop = Desktop::new(&ctx);
    let fixture = tempfile::tempdir().unwrap();
    let active_pkg = fixture.path().join("Active.assetcraft");
    let active_catalog = active_pkg.join("catalog.sqlite");
    let import_file = fixture.path().join("photo.png");
    let unrelated = fixture.path().join("unrelated.txt");
    let dest = fixture.path().join("dest");

    desktop.catalog_job = Some(CatalogJob {
        title: Word::plain("Importing files…"),
        catalog: active_catalog.clone(),
        library_name: "Active".to_owned(),
        protected_paths: vec![catalog_protected_root(&active_catalog), import_file.clone()],
    });

    // Mutating the active catalog job's package directory is blocked.
    assert!(
        desktop
            .file_mutation_conflict(&Operation::EditDisk(
                fixture.path().to_path_buf(),
                FileEdit::Trash(active_pkg),
            ))
            .is_some()
    );
    // Mutating an active catalog job's input file is blocked.
    assert!(
        desktop
            .file_mutation_conflict(&Operation::MoveInto(
                vec![import_file],
                dest.clone(),
                fixture.path().to_path_buf(),
            ))
            .is_some()
    );
    // Emptying system Trash while a catalog job is active is blocked on Linux/Windows.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    assert!(
        desktop
            .file_mutation_conflict(&Operation::EmptySystemTrash)
            .is_some()
    );
    // Mutating an unrelated path is allowed while a catalog job runs.
    assert!(
        desktop
            .file_mutation_conflict(&Operation::MoveInto(
                vec![unrelated],
                dest,
                fixture.path().to_path_buf(),
            ))
            .is_none()
    );
}

#[test]
fn browse_format_filter_reaches_shared_hybrid_rules() {
    let expected = FileFilter::Video.expand_formats();
    assert!(!expected.is_empty());
    let browse = Browse {
        query: "sunset".to_owned(),
        filters: Filters {
            format: Some(FileFilter::Video),
            ..Filters::default()
        },
        ..Browse::default()
    };
    // Both `refresh_with_mode` and `Operation::Find` route through this helper, so the format
    // restriction cannot be dropped by one call site while the other keeps it.
    let rules = desktop_operations::hybrid_rules(&browse, browse.filters.to_rules());
    assert_eq!(rules.formats, expected);
    assert_eq!(rules.query, "sunset");
}

#[cfg(test)]
mod clipboard_shortcuts_undo_tests {
    use super::*;
    use crate::desktop_operations::create_library_folder;
    use craft::egui::{Context, Event, Key, Modifiers, RawInput, Rect, vec2};
    use std::path::Path;

    const TEST_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x00, 0x00, 0x00, 0x00, 0x3a,
        0x7e, 0x9b, 0x55, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x70,
        0x03, 0x00, 0x00, 0x48, 0x00, 0x47, 0xe6, 0xdf, 0xdc, 0x2f, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    fn create_test_library(root: &Path, kind: LibraryKind) -> PathBuf {
        let draft = LibraryDraft {
            name: match kind {
                LibraryKind::Linked => "LinkedTest".to_owned(),
                LibraryKind::Managed => "ManagedTest".to_owned(),
            },
            kind,
            location: Some(root.to_path_buf()),
            focus_name: false,
            appearance: Appearance::default(),
        };
        let (path, catalog) = block_on(create_library_folder(&draft)).unwrap();
        block_on(catalog.close()).unwrap();
        path.canonicalize().unwrap_or(path)
    }

    fn new_test_desktop(ctx: &Context) -> Desktop {
        let mut desktop = Desktop::new(ctx);
        // Dismiss any first-run / startup prompts so tests are deterministic on
        // clean CI runners without a pre-existing user config or OCR models.
        desktop.ocr_download_dialog = None;
        desktop.semantic_download_dialog = None;
        desktop.onboarding_dialog = None;
        desktop.preferences_dialog = None;
        desktop.startup_auto_open_pending = None;
        desktop.alert = None;
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            desktop.recovery_notice = None;
        }
        #[cfg(target_os = "macos")]
        {
            desktop.files.trash_access_intro_open = false;
        }
        desktop
    }

    #[test]
    fn shortcuts_suppressed_when_modal_or_text_input_focused() {
        let ctx = Context::default();
        let mut desktop = new_test_desktop(&ctx);

        // Baseline: no modal, no text focus -> shortcuts enabled.
        assert!(desktop.workspace_shortcuts_enabled(&ctx));

        // Modal open -> shortcuts suppressed.
        desktop.empty_trash_open = true;
        assert!(desktop.any_modal_open());
        assert!(!desktop.workspace_shortcuts_enabled(&ctx));
        desktop.empty_trash_open = false;
        assert!(desktop.workspace_shortcuts_enabled(&ctx));

        // Text input focused -> shortcuts suppressed.
        let mut text = String::from("hello");
        let mut suppressed_while_editing = false;
        let mut out1 = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Default::default(), vec2(400.0, 200.0))),
                ..Default::default()
            },
            |ui| {
                let resp = ui.text_edit_singleline(&mut text);
                resp.request_focus();
            },
        );
        out1.textures_delta.clear();
        let mut out2 = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Default::default(), vec2(400.0, 200.0))),
                ..Default::default()
            },
            |ui| {
                let _ = ui.text_edit_singleline(&mut text);
                suppressed_while_editing = !desktop.workspace_shortcuts_enabled(ui.ctx());
            },
        );
        out2.textures_delta.clear();
        assert!(suppressed_while_editing);
    }

    #[test]
    fn select_all_works_in_file_manager_and_library_all_display_modes() {
        let fixture = tempfile::tempdir().unwrap();
        let f1 = fixture.path().join("one.png");
        let f2 = fixture.path().join("two.png");
        std::fs::write(&f1, TEST_PNG).unwrap();
        std::fs::write(&f2, TEST_PNG).unwrap();

        let ctx = Context::default();
        let mut desktop = new_test_desktop(&ctx);

        // File Manager Ctrl/Cmd+A
        desktop
            .files
            .replace_directory(Directory::read(fixture.path().to_path_buf()).unwrap());
        desktop.browsing_files = true;
        let key_a = Event::Key {
            key: Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        };
        let mut out = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Default::default(), vec2(900.0, 600.0))),
                events: vec![key_a],
                ..Default::default()
            },
            |ui| {
                desktop.file_browser_contents(ui);
            },
        );
        out.textures_delta.clear();
        assert_eq!(desktop.files.file_selection.items.len(), 2);

        // Library Ctrl/Cmd+A across Grid, Justified, and List
        let lib_dir = tempfile::tempdir().unwrap();
        let catalog_path = create_test_library(lib_dir.path(), LibraryKind::Linked);
        let opened = block_on(Operation::Open(catalog_path.clone()).run(None));
        desktop.apply_work(opened, None, None);
        let added = block_on(
            Operation::Add(
                ImportDraft {
                    catalog: catalog_path,
                    paths: vec![f1, f2],
                    browse: desktop.browse.clone(),
                },
                false,
            )
            .run(None),
        );
        desktop.apply_work(added, None, None);
        assert_eq!(desktop.rows.len(), 2);

        for mode in [DisplayMode::Grid, DisplayMode::Justified, DisplayMode::List] {
            desktop.display = mode;
            desktop.selection = Selection::default();
            desktop.select_all_library_assets();
            assert_eq!(
                unique_assets(&desktop.selection.items).len(),
                2,
                "select_all failed in {mode:?}"
            );
        }
    }

    #[test]
    fn clipboard_cross_workspace_flows_work_for_linked_and_managed() {
        for kind in [LibraryKind::Linked, LibraryKind::Managed] {
            let root = tempfile::tempdir().unwrap();
            let src_dir = root.path().join("src");
            let dst_dir = root.path().join("dst");
            let lib_root = root.path().join("libs");
            std::fs::create_dir_all(&src_dir).unwrap();
            std::fs::create_dir_all(&dst_dir).unwrap();
            std::fs::create_dir_all(&lib_root).unwrap();

            let sample = src_dir.join("sample.png");
            std::fs::write(&sample, TEST_PNG).unwrap();

            let catalog_path = create_test_library(&lib_root, kind);
            let ctx = Context::default();
            let mut desktop = new_test_desktop(&ctx);
            let opened = block_on(Operation::Open(catalog_path.clone()).run(None));
            desktop.apply_work(opened, None, None);

            // Create a category and navigate into it so paste imports into active category.
            let cat = Category {
                id: Uuid::new_v4(),
                name: "Inbox".to_owned(),
                parent: None,
                appearance: Appearance::default(),
                sort_order: 0,
            };
            let created = block_on(Operation::CreateCategory(catalog_path.clone(), cat).run(None));
            desktop.apply_work(created, None, None);
            let created_cat_id = desktop.browse.category().expect("active category");
            assert_eq!(desktop.categories.len(), 1);
            assert_eq!(desktop.categories[0].id, created_cat_id);

            // 1. File Manager -> Library (into active category)
            let imported = block_on(
                Operation::Add(
                    ImportDraft {
                        catalog: catalog_path.clone(),
                        paths: vec![sample.clone()],
                        browse: desktop.browse.clone(),
                    },
                    false,
                )
                .run(None),
            );
            desktop.apply_work(imported, None, None);
            assert_eq!(desktop.rows.len(), 1, "{kind:?}: file import into category");
            let imported_id = desktop.rows[0].asset.id;

            // 2. External PNG -> Library
            let png_imported = block_on(
                Operation::ImportClipboardImage {
                    catalog: catalog_path.clone(),
                    library_kind: kind,
                    png_bytes: TEST_PNG.to_vec(),
                    browse: desktop.browse.clone(),
                }
                .run(None),
            );
            desktop.apply_work(png_imported, None, None);
            assert_eq!(desktop.rows.len(), 2, "{kind:?}: PNG paste into library");
            if kind == LibraryKind::Linked {
                let clip_dir = desktop_clipboard::linked_clipboard_dir(&catalog_path);
                assert!(clip_dir.is_dir(), "Linked library should create Clipboard/");
            }

            // 3. Library -> OS clipboard materialization
            let copied_assets = vec![desktop_clipboard::CopiedLibraryAsset {
                id: imported_id,
                display_name: desktop.rows[0].asset.display_name.clone(),
                path: desktop.rows[0].asset.path.clone(),
            }];
            let copied_update = block_on(
                Operation::CopyLibraryAssetsToClipboard {
                    catalog: catalog_path.clone(),
                    library_kind: kind,
                    assets: copied_assets.clone(),
                    cut_from_category: None,
                }
                .run(None),
            )
            .unwrap();
            match copied_update {
                Update::LibraryAssetsCopiedToClipboard {
                    os_paths,
                    staged_managed,
                    ..
                } => {
                    assert_eq!(os_paths.len(), 1);
                    assert!(os_paths[0].is_file());
                    assert_eq!(staged_managed.is_some(), kind == LibraryKind::Managed);
                }
                _ => panic!("unexpected update"),
            }

            // 4. Library -> File Manager export
            let exported = block_on(
                Operation::ExportLibraryAssetsToFolder {
                    catalog: catalog_path.clone(),
                    assets: copied_assets,
                    destination: dst_dir.clone(),
                    current_dir: dst_dir.clone(),
                }
                .run(None),
            );
            desktop.apply_work(exported, None, None);
            let exported_files: Vec<_> = std::fs::read_dir(&dst_dir)
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            assert_eq!(
                exported_files.len(),
                1,
                "{kind:?}: exported to File Manager"
            );
            assert_eq!(std::fs::read(exported_files[0].path()).unwrap(), TEST_PNG);

            // 5. External PNG -> File Manager
            let saved_png = block_on(
                Operation::SaveClipboardImageToFolder {
                    folder: dst_dir.clone(),
                    current_dir: dst_dir.clone(),
                    png_bytes: TEST_PNG.to_vec(),
                }
                .run(None),
            );
            desktop.apply_work(saved_png, None, None);
            let after_png_files: Vec<_> = std::fs::read_dir(&dst_dir)
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            assert_eq!(after_png_files.len(), 2);
        }
    }

    #[test]
    fn library_undo_redo_works_for_linked_and_managed_and_clears_on_reset() {
        for kind in [LibraryKind::Linked, LibraryKind::Managed] {
            let root = tempfile::tempdir().unwrap();
            let sample = root.path().join("asset.png");
            std::fs::write(&sample, TEST_PNG).unwrap();
            let lib_root = root.path().join("lib");
            std::fs::create_dir_all(&lib_root).unwrap();
            let catalog_path = create_test_library(&lib_root, kind);

            let ctx = Context::default();
            let mut desktop = new_test_desktop(&ctx);
            let opened = block_on(Operation::Open(catalog_path.clone()).run(None));
            desktop.apply_work(opened, None, None);
            let added = block_on(
                Operation::Add(
                    ImportDraft {
                        catalog: catalog_path.clone(),
                        paths: vec![sample],
                        browse: desktop.browse.clone(),
                    },
                    false,
                )
                .run(None),
            );
            desktop.apply_work(added, None, None);
            let asset_id = desktop.rows[0].asset.id;

            // Create a category for category assign/undo test.
            let cat = Category {
                id: Uuid::new_v4(),
                name: "Favs".to_owned(),
                parent: None,
                appearance: Appearance::default(),
                sort_order: 0,
            };
            let created = block_on(Operation::CreateCategory(catalog_path.clone(), cat).run(None));
            desktop.apply_work(created, None, None);
            let cat_id = desktop.browse.category().expect("created category id");
            desktop.browse.view = AssetView::All;
            let found = block_on(
                Operation::Find(catalog_path.clone(), desktop.browse.clone(), None, false)
                    .run(None),
            );
            desktop.apply_work(found, None, None);

            // Rating change -> Undo -> Redo
            let rating_edit = MetadataEdit::Rating(4);
            let entry = desktop
                .build_metadata_undo_entry(&[asset_id], &rating_edit)
                .unwrap();
            let applied = block_on(
                Operation::Metadata(
                    catalog_path.clone(),
                    vec![asset_id],
                    rating_edit,
                    desktop.browse.clone(),
                    None,
                )
                .run(None),
            );
            desktop.apply_work(applied, None, None);
            desktop.library_undo.push(entry);
            assert_eq!(desktop.organization.assets[&asset_id].rating, 4);

            // Undo rating
            let popped = desktop.library_undo.pop_undo().unwrap();
            let undone = block_on(
                Operation::ApplyLibrarySteps {
                    catalog: catalog_path.clone(),
                    steps: popped.undo.clone(),
                    browse: desktop.browse.clone(),
                    semantic_ctx: None,
                    label: "Undid Change rating".to_owned(),
                    history_entry: Some(popped),
                    is_undo: Some(true),
                }
                .run(None),
            );
            desktop.apply_work(undone, None, None);
            assert_eq!(desktop.organization.assets[&asset_id].rating, 0);
            assert!(desktop.library_undo.can_redo());

            // Redo rating
            let popped = desktop.library_undo.pop_redo().unwrap();
            let redone = block_on(
                Operation::ApplyLibrarySteps {
                    catalog: catalog_path.clone(),
                    steps: popped.redo.clone(),
                    browse: desktop.browse.clone(),
                    semantic_ctx: None,
                    label: "Redid Change rating".to_owned(),
                    history_entry: Some(popped),
                    is_undo: Some(false),
                }
                .run(None),
            );
            desktop.apply_work(redone, None, None);
            assert_eq!(desktop.organization.assets[&asset_id].rating, 4);

            // Create a tag first (catalog requires library_tag to exist before assigning).
            let tag_created = block_on(
                Operation::CreateTag(catalog_path.clone(), "hero".to_owned(), None, None, vec![])
                    .run(None),
            );
            desktop.apply_work(tag_created, None, None);

            // Tags + Category + Favorite + Trash + Notes via LibraryCatalogStep
            let steps = vec![
                desktop_undo::LibraryCatalogStep::EditMetadata {
                    assets: vec![asset_id],
                    edit: MetadataEdit::Tags {
                        add: vec!["hero".to_owned()],
                        remove: vec![],
                    },
                },
                desktop_undo::LibraryCatalogStep::EditMetadata {
                    assets: vec![asset_id],
                    edit: MetadataEdit::Category {
                        id: cat_id,
                        linked: true,
                    },
                },
                desktop_undo::LibraryCatalogStep::SetFavorite {
                    id: asset_id,
                    value: true,
                },
                desktop_undo::LibraryCatalogStep::EditMetadata {
                    assets: vec![asset_id],
                    edit: MetadataEdit::Notes("draft note".to_owned()),
                },
            ];
            let res = block_on(
                Operation::ApplyLibrarySteps {
                    catalog: catalog_path.clone(),
                    steps,
                    browse: desktop.browse.clone(),
                    semantic_ctx: None,
                    label: "Batch".to_owned(),
                    history_entry: None,
                    is_undo: None,
                }
                .run(None),
            );
            desktop.apply_work(res, None, None);
            let details = &desktop.organization.assets[&asset_id];
            assert!(details.tags.contains(&"hero".to_owned()));
            assert!(details.categories.contains(&cat_id));
            assert_eq!(details.notes, "draft note");
            assert!(desktop.rows[0].state.favorite);

            // Trash & restore
            let trash_res = block_on(
                Operation::ApplyLibrarySteps {
                    catalog: catalog_path.clone(),
                    steps: vec![desktop_undo::LibraryCatalogStep::SetTrashed {
                        id: asset_id,
                        value: true,
                    }],
                    browse: desktop.browse.clone(),
                    semantic_ctx: None,
                    label: "Trash".to_owned(),
                    history_entry: None,
                    is_undo: None,
                }
                .run(None),
            );
            desktop.apply_work(trash_res, None, None);
            assert!(desktop.rows.is_empty());

            let restore_res = block_on(
                Operation::ApplyLibrarySteps {
                    catalog: catalog_path.clone(),
                    steps: vec![desktop_undo::LibraryCatalogStep::SetTrashed {
                        id: asset_id,
                        value: false,
                    }],
                    browse: desktop.browse.clone(),
                    semantic_ctx: None,
                    label: "Restore".to_owned(),
                    history_entry: None,
                    is_undo: None,
                }
                .run(None),
            );
            desktop.apply_work(restore_res, None, None);
            assert_eq!(desktop.rows.len(), 1);

            // Reset library state clears library_undo stack
            assert!(desktop.library_undo.can_undo());
            desktop.reset_library_state();
            assert!(!desktop.library_undo.can_undo());
            assert!(!desktop.library_undo.can_redo());
        }
    }

    #[test]
    fn file_manager_disk_edit_records_and_applies_undo_redo() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("alpha.txt");
        let sub = dir.path().join("sub");
        std::fs::write(&file, b"payload").unwrap();
        std::fs::create_dir(&sub).unwrap();

        let ctx = Context::default();
        let mut desktop = new_test_desktop(&ctx);
        desktop
            .files
            .replace_directory(Directory::read(dir.path().to_path_buf()).unwrap());

        // Rename alpha.txt -> beta.txt
        let renamed = block_on(
            Operation::EditDisk(
                dir.path().to_path_buf(),
                FileEdit::Rename(file.clone(), "beta.txt".to_owned()),
            )
            .run(None),
        );
        desktop.apply_work(renamed, None, None);
        let beta = dir.path().join("beta.txt");
        assert!(beta.is_file());
        assert!(!file.exists());
        assert!(desktop.file_undo.can_undo());

        // Move beta.txt -> sub/beta.txt
        let moved =
            block_on(Operation::EditDisk(sub.clone(), FileEdit::Move(beta.clone())).run(None));
        desktop.apply_work(moved, None, None);
        let moved_path = sub.join("beta.txt");
        assert!(moved_path.is_file());
        assert!(!beta.exists());

        // Undo move
        let entry = desktop.file_undo.pop_undo().unwrap();
        let undo_move = block_on(
            Operation::RunFileHistory {
                entry,
                is_undo: true,
                current_dir: dir.path().to_path_buf(),
            }
            .run(None),
        );
        desktop.apply_work(undo_move, None, None);
        assert!(beta.is_file());
        assert!(!moved_path.exists());

        // Undo rename
        let entry = desktop.file_undo.pop_undo().unwrap();
        let undo_rename = block_on(
            Operation::RunFileHistory {
                entry,
                is_undo: true,
                current_dir: dir.path().to_path_buf(),
            }
            .run(None),
        );
        desktop.apply_work(undo_rename, None, None);
        assert!(file.is_file());
        assert!(!beta.exists());

        // Redo rename
        let entry = desktop.file_undo.pop_redo().unwrap();
        let redo_rename = block_on(
            Operation::RunFileHistory {
                entry,
                is_undo: false,
                current_dir: dir.path().to_path_buf(),
            }
            .run(None),
        );
        desktop.apply_work(redo_rename, None, None);
        assert!(beta.is_file());
        assert!(!file.exists());
    }

    #[test]
    fn startup_path_arg_skips_macos_launch_services_psn() {
        let only_psn = [
            std::ffi::OsString::from("assetcraft-desktop"),
            std::ffi::OsString::from("-psn_0_123456"),
        ];
        assert_eq!(startup_path_arg(only_psn), None);

        let psn_then_path = [
            std::ffi::OsString::from("assetcraft-desktop"),
            std::ffi::OsString::from("-psn_0_123456"),
            std::ffi::OsString::from("/tmp/Studio.assetcraft"),
        ];
        assert_eq!(
            startup_path_arg(psn_then_path),
            Some(PathBuf::from("/tmp/Studio.assetcraft"))
        );
    }

    #[test]
    fn new_folder_operation_creates_directory_and_pushes_undo() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        let mut desktop = new_test_desktop(&ctx);

        let created = block_on(
            Operation::EditDisk(
                dir.path().to_path_buf(),
                FileEdit::NewFolder("New Folder".to_owned()),
            )
            .run(None),
        );
        desktop.apply_work(created, None, None);
        let folder = dir.path().join("New Folder");
        assert!(folder.is_dir());
        assert!(desktop.file_undo.can_undo());
        assert!(desktop.file_manager_idle());
    }

    #[test]
    fn cancel_pending_pick_restores_idle_state() {
        let ctx = Context::default();
        let mut desktop = new_test_desktop(&ctx);

        assert!(desktop.file_manager_idle());
        desktop.pick(
            Pick::CreateLocation,
            PickRequest::folder("test-folder").title("Choose folder"),
        );
        assert!(desktop.pending_pick.is_some());
        assert!(!desktop.file_manager_idle());

        desktop.cancel_pending_pick();
        assert!(desktop.pending_pick.is_none());
        assert!(desktop.file_manager_idle());
    }

    #[test]
    fn justified_aspect_helpers_clamp_extremes_and_handle_large_dimensions() {
        // Ultra-wide panorama on a narrow viewport must not overflow content width.
        let max_a = justified_max_aspect(400.0, 200.0, 16.0);
        assert!((max_a - 1.92).abs() < 0.01);
        let wide = clamped_justified_aspect(10000, 500, max_a);
        assert!((wide - max_a).abs() < 1e-4);

        // Ultra-tall sprite strip is clamped to MIN_JUSTIFIED_ASPECT so row height stays bounded.
        let tall = clamped_justified_aspect(100, 5000, MAX_JUSTIFIED_ASPECT);
        assert!((tall - MIN_JUSTIFIED_ASPECT).abs() < 1e-4);

        // Zero dimensions fall back safely to square.
        assert_eq!(clamped_justified_aspect(0, 100, MAX_JUSTIFIED_ASPECT), 1.0);
        assert_eq!(thumb_aspect_from_size(0, 100), ThumbAspect::SQUARE);

        // Huge dimensions > u16::MAX scale down proportionally without u16 wraparound.
        let big = thumb_aspect_from_size(80_000, 40_000);
        assert_eq!(big, ThumbAspect::new(4096, 2048));
    }

    #[test]
    fn resolve_category_drop_reorders_reparents_and_blocks_cycles() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let c = Uuid::new_v4();
        let categories = vec![
            Category {
                id: a,
                parent: None,
                name: "A".to_owned(),
                appearance: Appearance::default(),
                sort_order: 0,
            },
            Category {
                id: b,
                parent: Some(a),
                name: "B".to_owned(),
                appearance: Appearance::default(),
                sort_order: 0,
            },
            Category {
                id: c,
                parent: None,
                name: "C".to_owned(),
                appearance: Appearance::default(),
                sort_order: 1,
            },
        ];
        let tree_rows = vec![(a, None), (b, Some(a)), (c, None)];
        let mut open = OpenSet::default();
        open.set(&a, true);

        // Dropping A onto its child B is rejected (cycle).
        assert_eq!(
            resolve_category_reorder(&categories, &tree_rows, &open, a, Some(b), 1),
            None
        );
        // Dropping C into open A places C under A at index 1 (after B).
        assert_eq!(
            resolve_category_reorder(&categories, &tree_rows, &open, c, Some(a), 2),
            Some((Some(a), 1))
        );
        // Dropping C into leaf subcategory B nests C as a subcategory of subcategory!
        assert_eq!(
            resolve_category_reorder(&categories, &tree_rows, &open, c, Some(b), 2),
            Some((Some(b), 0))
        );
        // Dropping C before A reorders C to root index 0.
        assert_eq!(
            resolve_category_reorder(&categories, &tree_rows, &open, c, None, 0),
            Some((None, 0))
        );
        // Dropping nested B to top-level after C promotes B to root index 2.
        assert_eq!(
            resolve_category_reorder(&categories, &tree_rows, &open, b, None, 2),
            Some((None, 2))
        );
    }

    #[test]
    fn consume_plain_space_raw_input_strips_plain_space_and_preserves_modified_or_other_keys() {
        let mut raw = craft::egui::RawInput {
            events: vec![
                craft::egui::Event::Key {
                    key: craft::egui::Key::Space,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: craft::egui::Modifiers::NONE,
                },
                craft::egui::Event::Text(" ".to_owned()),
                craft::egui::Event::Key {
                    key: craft::egui::Key::A,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: craft::egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        assert!(consume_plain_space_raw_input(&mut raw));
        assert_eq!(raw.events.len(), 1);
        assert!(matches!(
            raw.events[0],
            craft::egui::Event::Key {
                key: craft::egui::Key::A,
                ..
            }
        ));

        let mut modified = craft::egui::RawInput {
            events: vec![craft::egui::Event::Key {
                key: craft::egui::Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: craft::egui::Modifiers::CTRL,
            }],
            ..Default::default()
        };
        assert!(!consume_plain_space_raw_input(&mut modified));
        assert_eq!(modified.events.len(), 1);
    }

    #[test]
    fn quick_preview_modes_support_hybrid_toggle_and_hold() {
        let t0 = std::time::Instant::now();
        let make_release = || craft::egui::RawInput {
            events: vec![craft::egui::Event::Key {
                key: craft::egui::Key::Space,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: craft::egui::Modifiers::NONE,
            }],
            ..Default::default()
        };

        // Hybrid: quick tap release (< 250ms) stays open and clears hold tracking.
        let mut hold = Some(t0);
        assert!(!handle_quick_preview_raw_input(
            &mut make_release(),
            craft::egui::Key::Space,
            true,
            QuickPreviewMode::Hybrid,
            true,
            true,
            &mut hold,
            t0 + std::time::Duration::from_millis(120),
        ));
        assert!(hold.is_none());

        // Subsequent tap when hold is None closes preview if accepts_plain_space_close is true.
        let mut tap_close = craft::egui::RawInput {
            events: vec![craft::egui::Event::Key {
                key: craft::egui::Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: craft::egui::Modifiers::NONE,
            }],
            ..Default::default()
        };
        assert!(handle_quick_preview_raw_input(
            &mut tap_close,
            craft::egui::Key::Space,
            true,
            QuickPreviewMode::Hybrid,
            true,
            true,
            &mut hold,
            t0 + std::time::Duration::from_millis(500),
        ));

        // Hybrid hold (>= 250ms): auto-repeat is stripped while held (even if repeat=false or
        // emitted as a release+press pair), and standalone release closes even on video.
        let mut hold = Some(t0);
        let mut repeat_while_held = craft::egui::RawInput {
            events: vec![
                craft::egui::Event::Key {
                    key: craft::egui::Key::Space,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: craft::egui::Modifiers::NONE,
                },
                craft::egui::Event::Text(" ".to_owned()),
            ],
            ..Default::default()
        };
        assert!(!handle_quick_preview_raw_input(
            &mut repeat_while_held,
            craft::egui::Key::Space,
            true,
            QuickPreviewMode::Hybrid,
            true,
            false,
            &mut hold,
            t0 + std::time::Duration::from_millis(300),
        ));
        assert!(repeat_while_held.events.is_empty());
        assert!(hold.is_some());

        let mut release_press_pair = craft::egui::RawInput {
            events: vec![
                craft::egui::Event::Key {
                    key: craft::egui::Key::Space,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: craft::egui::Modifiers::NONE,
                },
                craft::egui::Event::Key {
                    key: craft::egui::Key::Space,
                    physical_key: None,
                    pressed: true,
                    repeat: true,
                    modifiers: craft::egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        assert!(!handle_quick_preview_raw_input(
            &mut release_press_pair,
            craft::egui::Key::Space,
            true,
            QuickPreviewMode::Hybrid,
            true,
            true,
            &mut hold,
            t0 + std::time::Duration::from_millis(320),
        ));
        assert!(release_press_pair.events.is_empty());
        assert!(hold.is_some());

        assert!(handle_quick_preview_raw_input(
            &mut make_release(),
            craft::egui::Key::Space,
            true,
            QuickPreviewMode::Hybrid,
            true,
            false,
            &mut hold,
            t0 + std::time::Duration::from_millis(350),
        ));
        assert!(hold.is_none());

        // Toggle mode: never closes on release even after a long hold.
        let mut hold = Some(t0);
        assert!(!handle_quick_preview_raw_input(
            &mut make_release(),
            craft::egui::Key::Space,
            true,
            QuickPreviewMode::Toggle,
            true,
            true,
            &mut hold,
            t0 + std::time::Duration::from_millis(600),
        ));
        assert!(hold.is_none());

        // Hold mode: closes immediately on release even for a short tap.
        let mut hold = Some(t0);
        assert!(handle_quick_preview_raw_input(
            &mut make_release(),
            craft::egui::Key::Space,
            true,
            QuickPreviewMode::Hold,
            true,
            false,
            &mut hold,
            t0 + std::time::Duration::from_millis(80),
        ));
        assert!(hold.is_none());
    }
}
