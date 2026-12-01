#![deny(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod desktop_audio;
mod desktop_command;
mod desktop_comments;
mod desktop_documents;
mod desktop_extra;
mod desktop_file_browser;
mod desktop_files;
mod desktop_models;
mod desktop_movie_audio;
mod desktop_player;
mod desktop_recents;
mod desktop_scene_render;
mod desktop_scene_viewer;
mod desktop_sound;
mod desktop_textures;
mod desktop_thumbnails;
mod desktop_transport;
mod desktop_trash;
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod desktop_trash_windows;
mod desktop_video;
mod desktop_viewer;

use assetcraft::{
    Added, Appearance, Asset, AssetState, AssetView, Catalog, Category, EmptyTrash, Error, Format,
    Library, LibraryKind, MetadataEdit, Organization, RelinkPlan,
};
use craft::behavior::{
    ColumnKey, ColumnWidth, DisplayOrder, EditPolicy, Flow, IconId, ItemSource, SizeHint, keyed,
    placement::Defaults,
    selection::{Selection, SelectionChange},
};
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
use craft::ui::notices::Notice;
use craft::ui::popover::DropVeil;
use craft::ui::primitives::{ContentPainterCx, IconSpec, TextRun};
use craft::ui::runtime::access::{Politeness, PopupKind, announce};
use craft::ui::runtime::drag::{self, OsFiles};
use craft::ui::runtime::env::{Env, RootEnv, WindowKey};
use craft::ui::runtime::focus::FocusRequest;
use craft::ui::runtime::frame::FrameInput;
use craft::ui::sections::{DialogRole, FooterButton, Section};
use craft::ui::shell::app::{AppSpec, ShellApp, run};
use craft::ui::shell::embed::CloseDecision;
use craft::ui::shell::{AppShell, ShellRegion, TitleBar};
use craft::ui::style::{DataColor, GlyphRole, Ink, StyleCx, UiTokens};
use craft::ui::table::Table;
use craft::ui::text::TextField;
use craft::ui::tile_grid::{
    CaptionPlace, GridEvent, GridZoom, Tile, TileGrid, TileGroup, TileStatus, TileZoom, ZoomStep,
};
use craft::ui::value_drag::Slider;
use craft::window::Prefix;
use craft::window::policy::{
    Backend, Frame as WindowFrame, Os, Runtime, TitleBarPref, WindowKind, decide, decide_for,
};
use desktop_comments::{CommentChange, CommentEdit};
use desktop_file_browser::FileBrowser;
use desktop_files::{Directory, Edit as FileEdit};
use desktop_recents::RecentLibrary;
use desktop_thumbnails::{PreviewSurface, Previews, paint_file_icon, paint_selection_ring};
use desktop_viewer::{Viewer, ViewerAction};
use futures_executor::block_on;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

const APP_ID: &str = "assetcraft";
const LIBRARY_CATALOG: &str = "catalog.sqlite";

enum Pick {
    Open,
    OpenLibraryFolder,
    CreateLocation,
    Add,
    RelinkFolder(PathBuf),
}

enum Operation {
    ReadDirectory(PathBuf, Option<usize>),
    ReadTrash,
    EmptySystemTrash,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    RestoreTrash(desktop_trash::RestoreItem),
    MoveInto(Vec<PathBuf>, PathBuf, PathBuf),
    OpenFile(PathBuf),
    InspectFile(PathBuf, usize),
    EditDisk(PathBuf, FileEdit),
    Open(PathBuf),
    Create(LibraryDraft),
    ShowLibraryFolder(PathBuf),
    Add(PathBuf, Vec<PathBuf>, Browse),
    CheckRelink(PathBuf, PathBuf, PathBuf),
    ApplyRelink(PathBuf, RelinkPlan, Browse),
    Find(PathBuf, Browse),
    CreateCategory(PathBuf, Category),
    SetCategoryAppearance(PathBuf, Uuid, Appearance),
    SetLibraryAppearance(PathBuf, Appearance),
    ForgetLibrary(PathBuf),
    DeleteLibrary(PathBuf),
    ConvertLibrary(PathBuf),
    EmptyTrash(PathBuf, LibraryKind, Browse),
    Edit(PathBuf, Uuid, AssetEdit, Browse),
    Metadata(PathBuf, Vec<Uuid>, MetadataEdit, Browse),
    DeleteCategory(PathBuf, Uuid, Browse),
    CreateTag(PathBuf, String),
    SaveNote(PathBuf, Uuid, String),
    EditComment(PathBuf, Uuid, CommentEdit),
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
    fn matches(self, format: Format) -> bool {
        match self {
            Self::Video => format.is_video(),
            Self::Audio => format.is_audio(),
            Self::Model => format.is_model(),
            Self::Cad => format.is_cad(),
            Self::Exact(expected) => expected == format,
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Filters {
    format: Option<FileFilter>,
    available: Option<bool>,
    tag: Option<String>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum AssetOrder {
    #[default]
    ViewDefault,
    Name,
    NameDescending,
    Newest,
    Oldest,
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

struct DraggedAssets(Vec<Uuid>);

struct DraggedFiles(Vec<PathBuf>);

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

fn library_dropdown(
    ui: &mut Ui,
    appearance: Option<&Appearance>,
    idle: bool,
    show_appearance: bool,
) -> Option<LibraryMenuAction> {
    let icon = match appearance {
        Some(appearance) if show_appearance => appearance_icon(appearance),
        _ => IconSpec::svg(IconId::new("bookmark")),
    };
    let label = if appearance.is_some() {
        "Library actions"
    } else {
        "Import or create a library"
    };
    let opener = chrome_icon_with(icon, label)
        .enabled(idle)
        .popup(PopupKind::Menu)
        .popup_mark(PopupMark::Menu)
        .show(ui);
    let mut action = None;
    let _ = Menu::new(Word::plain("Library"))
        .opened_by(&opener, Trigger::Click)
        .show(ui, |ui, _| {
            if MenuItem::new(Word::plain("Create library…"))
                .icon(IconSpec::svg(IconId::new("plus")))
                .show(ui)
                .ran
            {
                action = Some(LibraryMenuAction::Create);
            }
            Menu::submenu_row(ui, Word::plain("Import…"), |ui, _| {
                if MenuItem::new(Word::plain("Library folder…")).show(ui).ran {
                    action = Some(LibraryMenuAction::OpenFolder);
                }
                if MenuItem::new(Word::plain("Catalog file…")).show(ui).ran {
                    action = Some(LibraryMenuAction::Open);
                }
            });
            let Some(appearance) = appearance else {
                return;
            };
            Menu::submenu_row(ui, Word::plain("Edit"), |ui, _| {
                if let Some(appearance) = appearance_menu(ui, appearance) {
                    action = Some(LibraryMenuAction::SetAppearance(appearance));
                }
            });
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

struct CategoryTree<'a> {
    rows: Vec<(&'a Category, usize)>,
    children: HashMap<Option<Uuid>, Vec<&'a Category>>,
    open: &'a OpenSet<Uuid>,
}

impl<'a> CategoryTree<'a> {
    fn new(
        categories: &'a [Category],
        draft: Option<&'a Category>,
        open: &'a OpenSet<Uuid>,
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
        }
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
        self.children.contains_key(&Some(self.key(at)))
    }
    fn open(&self, at: usize) -> bool {
        self.open.is_open(&self.key(at))
    }
}

impl ItemSource<Uuid> for CategoryTree<'_> {}

struct Row {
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
    depths: Vec<usize>,
    index: HashMap<GridEntry, usize>,
    rows: &'a [Row],
    positions: &'a HashMap<Uuid, usize>,
    categories: &'a [Category],
    category_positions: HashMap<Uuid, usize>,
    parents: HashSet<Uuid>,
    organization: &'a Organization,
    collapsed: &'a HashSet<Uuid>,
}

impl<'a> LibraryList<'a> {
    fn new(
        grid: &AssetGrid,
        rows: &'a [Row],
        positions: &'a HashMap<Uuid, usize>,
        categories: &'a [Category],
        organization: &'a Organization,
        collapsed: &'a HashSet<Uuid>,
    ) -> Self {
        let first = grid
            .groups
            .first()
            .map_or(grid.entries.len(), |group| group.start);
        let capacity = grid.entries.len() + grid.groups.len();
        let mut entries = Vec::with_capacity(capacity);
        let mut depths = Vec::with_capacity(capacity);
        for entry in grid.entries.iter().take(first) {
            entries.push(*entry);
            depths.push(0);
        }
        let mut covered = first;
        for group in &grid.groups {
            entries.push(group.key);
            depths.push(group.depth);
            let start = group.start.max(covered);
            let end = (group.start + group.count).min(grid.entries.len());
            for entry in grid.entries.iter().take(end).skip(start) {
                entries.push(*entry);
                depths.push(group.depth + 1);
            }
            covered = covered.max(end);
        }
        for entry in grid.entries.iter().skip(covered) {
            entries.push(*entry);
            depths.push(0);
        }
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
        let parents = categories
            .iter()
            .filter_map(|category| category.parent)
            .collect();
        Self {
            entries,
            depths,
            index,
            rows,
            positions,
            categories,
            category_positions,
            parents,
            organization,
            collapsed,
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

    fn depth(&self, at: usize) -> usize {
        self.depths[at]
    }

    fn has_children(&self, at: usize) -> bool {
        match self.key(at) {
            GridEntry::Category(id) => self.parents.contains(&id),
            GridEntry::Asset { .. } => false,
        }
    }

    fn open(&self, at: usize) -> bool {
        match self.key(at) {
            GridEntry::Category(id) => !self.collapsed.contains(&id),
            GridEntry::Asset { .. } => true,
        }
    }
}

impl ItemSource<GridEntry> for LibraryList<'_> {}

#[derive(Default)]
struct AssetGrid {
    entries: Vec<GridEntry>,
    positions: HashMap<GridEntry, usize>,
    groups: Vec<TileGroup<GridEntry>>,
    visible_assets: Vec<Uuid>,
    visible_positions: HashMap<Uuid, usize>,
}

impl AssetGrid {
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

struct Assets<'a> {
    rows: &'a [Row],
    positions: &'a HashMap<Uuid, usize>,
    grid: &'a AssetGrid,
    previews: &'a Previews,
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
            .and_then(|row| self.previews.dimensions(&row.asset.path))
            .map_or(SizeHint::Auto, |size| {
                SizeHint::Aspect(size.width as f32 / size.height.max(1) as f32)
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
    Library(PathBuf),
}

enum LibraryMenuAction {
    Create,
    Open,
    OpenFolder,
    SetAppearance(Appearance),
}

struct OpenLibrary {
    path: PathBuf,
    library: Library,
}

struct RelinkReview {
    catalog: PathBuf,
    source: PathBuf,
    plan: RelinkPlan,
}

enum Update {
    DirectoryRead(Directory, Option<usize>),
    TrashRead(std::io::Result<desktop_trash::TrashListing>),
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
    FileInspected(usize, Option<Format>),
    DiskEdited(bool, std::io::Result<Directory>),
    FilesMoved(u64, std::io::Result<Directory>, Option<String>),
    Opened(
        OpenLibrary,
        Vec<Row>,
        Vec<Category>,
        Organization,
        Vec<String>,
        bool,
        Result<Vec<RecentLibrary>, craft::settings::SettingsError>,
    ),
    Found(Browse, Vec<Row>, Vec<Category>, Organization),
    CategoryCreated(Uuid, Option<Uuid>, Vec<Category>),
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
    Edited(&'static str, Result<(Vec<Row>, Organization), Error>),
    Added(Vec<Added>, Result<(Vec<Row>, Organization), Error>),
    TrashEmptied(EmptyTrash, Result<(Vec<Row>, Organization), Error>),
    RelinkReview(RelinkReview),
    Relinked(usize, Result<(Vec<Row>, Organization), Error>),
    CategoryDeleted(Vec<Category>, Browse, Vec<Row>, Organization),
    TagCreated(Organization),
    NoteSaved(PathBuf, Uuid, String, Result<(), Error>),
    CommentChanged(Uuid, Option<i64>, Result<CommentChange, Error>),
}

impl Operation {
    fn error_alert(&self) -> Option<&'static str> {
        match self {
            Self::Open(_) => Some("Could not import library"),
            Self::Create(..) => Some("Could not create library"),
            Self::ConvertLibrary(_) => Some("Could not convert library"),
            Self::EmptyTrash(..) => Some("Could not empty trash"),
            Self::CheckRelink(..) | Self::ApplyRelink(..) => Some("Could not relink folder"),
            _ => None,
        }
    }

    async fn run(self) -> Result<Update, Error> {
        match self {
            Self::ReadTrash => Ok(Update::TrashRead(desktop_trash::read())),
            Self::EmptySystemTrash => Ok(Update::SystemTrashEmptied(
                desktop_trash::empty(),
                desktop_trash::read(),
            )),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            Self::RestoreTrash(item) => Ok(Update::TrashRestored(
                desktop_trash::restore(&item),
                desktop_trash::read(),
            )),
            Self::ReadDirectory(path, history) => {
                Ok(Update::DirectoryRead(Directory::read(path)?, history))
            }
            Self::MoveInto(sources, target, current) => {
                let mut moved = 0;
                let mut failure = None;
                for source in sources {
                    if let Err(error) = FileEdit::Move(source.clone()).apply(&target) {
                        failure = Some(format!("{}: {error}", source.display()));
                        break;
                    }
                    moved += 1;
                }
                Ok(Update::FilesMoved(moved, Directory::read(current), failure))
            }
            Self::EditDisk(category, edit) => {
                let moved = edit.apply(&category)?;
                Ok(Update::DiskEdited(moved, Directory::read(category)))
            }
            Self::InspectFile(path, index) => Ok(Update::FileInspected(
                index,
                desktop_files::preview_format(&path)?,
            )),
            Self::ShowLibraryFolder(path) => {
                desktop_files::open_folder(&path)?;
                Ok(Update::FileOpened)
            }
            Self::OpenFile(path) => {
                desktop_files::open_file(&path)?;
                Ok(Update::FileOpened)
            }
            Self::Open(path) => {
                let path = path.canonicalize().unwrap_or(path);
                let mut catalog = Catalog::open(&path).await?;
                let library = catalog.library().clone();
                let rows = lookup(&mut catalog, &Browse::default()).await?;
                let categories = catalog.categories().await?;
                let organization = catalog.organization().await?;
                catalog.close().await?;
                let recents = desktop_recents::remember(&path, &library);
                Ok(Update::Opened(
                    OpenLibrary { path, library },
                    rows,
                    categories,
                    organization,
                    Vec::new(),
                    false,
                    recents,
                ))
            }
            Self::EmptyTrash(path, kind, browse) => {
                let mut catalog = Catalog::open(&path).await?;
                if catalog.library().kind != kind {
                    return Err(std::io::Error::other(
                        "The library type changed. Reopen it and try again",
                    )
                    .into());
                }
                let outcome = catalog
                    .empty_trash(desktop_files::move_to_system_trash)
                    .await?;
                let rows = refresh(&mut catalog, &browse).await;
                Ok(Update::TrashEmptied(outcome, rows))
            }
            Self::ConvertLibrary(source) => {
                let (path, library, mut warnings) = convert_library(&source).await?;
                let refreshed = async {
                    let mut catalog = Catalog::open(&path).await?;
                    let browse = Browse::default();
                    let (assets, categories, organization) = catalog
                        .browse_snapshot(browse.view.clone(), "", None, true)
                        .await?;
                    Ok::<_, Error>((browse_rows(assets, &browse), categories, organization))
                }
                .await;
                let needs_reload = refreshed.is_err();
                let (rows, categories, organization) = refreshed.unwrap_or_else(|error| {
                    warnings.push(format!(
                        "Could not refresh the library. Reopen it from Libraries: {error}"
                    ));
                    Default::default()
                });
                let recents = desktop_recents::replace(&source, &path, &library);
                Ok(Update::Opened(
                    OpenLibrary { path, library },
                    rows,
                    categories,
                    organization,
                    warnings,
                    needs_reload,
                    recents,
                ))
            }
            Self::Create(draft) => {
                let (path, catalog) = create_library_folder(&draft).await?;
                let path = path.canonicalize().unwrap_or(path);
                let library = catalog.library().clone();
                catalog.close().await?;
                let recents = desktop_recents::remember(&path, &library);
                Ok(Update::Opened(
                    OpenLibrary { path, library },
                    Vec::new(),
                    Vec::new(),
                    Organization::default(),
                    Vec::new(),
                    false,
                    recents,
                ))
            }
            Self::Add(path, paths, browse) => {
                let mut catalog = Catalog::open(&path).await?;
                let outcomes = catalog.add_to_category(&paths, browse.category()).await?;
                let rows = refresh(&mut catalog, &browse).await;
                catalog.close().await?;
                Ok(Update::Added(outcomes, rows))
            }
            Self::CheckRelink(path, source, destination) => {
                let mut catalog = Catalog::open(&path).await?;
                let plan = catalog.plan_relink(&source, &destination).await?;
                Ok(Update::RelinkReview(RelinkReview {
                    catalog: path,
                    source,
                    plan,
                }))
            }
            Self::ApplyRelink(path, plan, browse) => {
                let mut catalog = Catalog::open(&path).await?;
                finish_relink(&mut catalog, plan, &browse).await
            }
            Self::Find(path, browse) => {
                let mut catalog = Catalog::open(&path).await?;
                let (assets, categories, organization) = catalog
                    .browse_snapshot(
                        browse.view.clone(),
                        &browse.query,
                        browse.filters.tag.as_deref(),
                        !browse.hide_subcategories,
                    )
                    .await?;
                catalog.close().await?;
                let rows = browse_rows(assets, &browse);
                Ok(Update::Found(browse, rows, categories, organization))
            }
            Self::CreateCategory(path, category) => {
                let mut catalog = Catalog::open(&path).await?;
                let id = catalog
                    .create_category_with_appearance(
                        category.parent,
                        &category.name,
                        &category.appearance,
                    )
                    .await?;
                let categories = catalog.categories().await?;
                catalog.close().await?;
                Ok(Update::CategoryCreated(id, category.parent, categories))
            }
            Self::SetCategoryAppearance(path, id, appearance) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog.set_category_appearance(id, &appearance).await?;
                catalog.close().await?;
                Ok(Update::CategoryAppearanceChanged(id, appearance))
            }
            Self::SetLibraryAppearance(path, appearance) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog.set_library_appearance(appearance).await?;
                let library = catalog.library().clone();
                catalog.close().await?;
                let recents = desktop_recents::remember(&path, &library);
                Ok(Update::LibraryAppearanceChanged(path, library, recents))
            }
            Self::ForgetLibrary(path) => {
                let recents = desktop_recents::forget(&path);
                Ok(Update::LibraryForgotten(path, false, recents))
            }
            Self::DeleteLibrary(path) => {
                Catalog::validate_for_trash(&path).await?;
                let target = library_package_folder(&path).unwrap_or(&path);
                desktop_files::move_to_system_trash(target)?;
                let recents = desktop_recents::forget(&path);
                Ok(Update::LibraryForgotten(path, true, recents))
            }
            Self::CreateTag(path, name) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog.create_tag(&name).await?;
                let organization = catalog.organization().await?;
                catalog.close().await?;
                Ok(Update::TagCreated(organization))
            }
            Self::SaveNote(path, id, text) => {
                let result = async {
                    let mut catalog = Catalog::open(&path).await?;
                    catalog
                        .edit_metadata(&[id], &MetadataEdit::Notes(text.clone()))
                        .await?;
                    catalog.close().await
                }
                .await;
                Ok(Update::NoteSaved(path, id, text, result))
            }
            Self::EditComment(path, asset, edit) => {
                let retry = match &edit {
                    CommentEdit::Move(id, _) => Some(*id),
                    _ => None,
                };
                let result = async {
                    let mut catalog = Catalog::open(&path).await?;
                    let change = match edit {
                        CommentEdit::Add(point, body) => CommentChange::Upsert(
                            catalog.add_point_comment(asset, point, &body).await?,
                        ),
                        CommentEdit::Text(id, body) => CommentChange::Upsert(
                            catalog.edit_point_comment(asset, id, &body).await?,
                        ),
                        CommentEdit::Move(id, point) => CommentChange::Upsert(
                            catalog.move_point_comment(asset, id, point).await?,
                        ),
                        CommentEdit::Delete(id) => {
                            catalog.delete_point_comment(asset, id).await?;
                            CommentChange::Deleted(id)
                        }
                    };
                    Ok(change)
                }
                .await;
                Ok(Update::CommentChanged(asset, retry, result))
            }
            Self::Metadata(path, assets, edit, browse) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog.edit_metadata(&assets, &edit).await?;
                let result = refresh(&mut catalog, &browse).await;
                catalog.close().await?;
                Ok(Update::Edited("Asset details saved", result))
            }
            Self::DeleteCategory(path, id, mut browse) => {
                let mut catalog = Catalog::open(&path).await?;
                catalog.delete_category(id).await?;
                let categories = catalog.categories().await?;
                if let Some(id) = browse.category()
                    && !categories.iter().any(|category| category.id == id)
                {
                    browse.view = AssetView::All;
                    browse.query.clear();
                }
                let (rows, organization) = refresh(&mut catalog, &browse).await?;
                catalog.close().await?;
                Ok(Update::CategoryDeleted(
                    categories,
                    browse,
                    rows,
                    organization,
                ))
            }
            Self::Edit(path, id, edit, browse) => {
                let mut catalog = Catalog::open(&path).await?;
                let message = match edit {
                    AssetEdit::Favorite(value) => {
                        catalog.set_favorite(id, value).await?;
                        if value {
                            "Added to favorites"
                        } else {
                            "Removed from favorites"
                        }
                    }
                    AssetEdit::Trash(value) => {
                        catalog.set_trashed(id, value).await?;
                        if value {
                            "Moved to trash"
                        } else {
                            "Restored from trash"
                        }
                    }
                };
                let rows = refresh(&mut catalog, &browse).await;
                catalog.close().await?;
                Ok(Update::Edited(message, rows))
            }
        }
    }
}

fn library_package_folder(path: &std::path::Path) -> Option<&std::path::Path> {
    if path.file_name()? != LIBRARY_CATALOG {
        return None;
    }
    path.parent()
        .filter(|folder| folder.extension().is_some_and(|ext| ext == "assetcraft"))
}

async fn convert_library(
    source: &std::path::Path,
) -> Result<(PathBuf, Library, Vec<String>), Error> {
    use craft::atomic::{AtomicFs, RealFs};

    let mut catalog = Catalog::open(source).await?;
    if library_package_folder(source).is_some() {
        catalog.convert_to_managed().await?;
        return Ok((source.to_path_buf(), catalog.library().clone(), Vec::new()));
    }
    let parent = source
        .parent()
        .ok_or(Error::InvalidRecord("library path"))?;
    let stem = source
        .file_stem()
        .ok_or(Error::InvalidRecord("library file name"))?;
    let mut name = stem.to_os_string();
    name.push(".assetcraft");
    let destination = parent.join(name);
    if destination.symlink_metadata().is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "A library package already exists at {}",
                destination.display()
            ),
        )
        .into());
    }
    let stage = tempfile::Builder::new()
        .prefix(".conversion-")
        .suffix(".assetcraft")
        .tempdir_in(parent)?;
    let staged_catalog = stage.path().join(LIBRARY_CATALOG);
    catalog.stage_managed_copy(&staged_catalog).await?;
    catalog.close().await?;
    let staged = Catalog::open(&staged_catalog).await?;
    let library = staged.library().clone();
    staged.close().await?;
    RealFs.sync_dir(stage.path())?;
    desktop_files::publish_library_folder(stage.path(), &destination)?;
    let mut warnings = Vec::new();
    if let Err(error) = RealFs.sync_dir(parent) {
        warnings.push(format!(
            "The library was published at {}, but the parent directory could not be synced: {error}",
            destination.display()
        ));
    }
    Ok((destination.join(LIBRARY_CATALOG), library, warnings))
}

fn default_library_location() -> Option<PathBuf> {
    craft::settings::paths::data_dir(APP_ID).map(|path| path.join("libraries"))
}

async fn create_library_folder(draft: &LibraryDraft) -> Result<(PathBuf, Catalog), Error> {
    let name = draft.name.trim();
    if name.is_empty() {
        return Err(Error::EmptyName);
    }
    let location = draft
        .location
        .clone()
        .or_else(default_library_location)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Choose a location for the library",
            )
        })?;
    // Validate the name before appending the suffix so "." and ".." are rejected too.
    desktop_files::child(&location, name)?;
    let folder = desktop_files::child(&location, &format!("{name}.assetcraft"))?;
    if draft.location.is_none() {
        std::fs::create_dir_all(&location)?;
    }
    std::fs::create_dir(&folder).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("Could not create {}: {error}", folder.display()),
        )
    })?;
    let path = folder.join(LIBRARY_CATALOG);
    match Catalog::create_with_kind(&path, name, &draft.appearance, draft.kind).await {
        Ok(catalog) => Ok((path, catalog)),
        Err(error) => {
            // Only an empty folder created by this operation may be removed.
            let _ = std::fs::remove_dir(&folder);
            Err(error)
        }
    }
}

async fn finish_relink(
    catalog: &mut Catalog,
    plan: RelinkPlan,
    browse: &Browse,
) -> Result<Update, Error> {
    let count = catalog.apply_relink(plan).await?;
    Ok(Update::Relinked(count, refresh(catalog, browse).await))
}

async fn refresh(
    catalog: &mut Catalog,
    browse: &Browse,
) -> Result<(Vec<Row>, Organization), Error> {
    Ok((
        lookup(catalog, browse).await?,
        catalog.organization().await?,
    ))
}

async fn lookup(catalog: &mut Catalog, browse: &Browse) -> Result<Vec<Row>, Error> {
    let assets = catalog
        .find_filtered(
            browse.view.clone(),
            &browse.query,
            browse.filters.tag.as_deref(),
            !browse.hide_subcategories,
        )
        .await?;
    Ok(browse_rows(assets, browse))
}

fn browse_rows(assets: Vec<(Asset, AssetState)>, browse: &Browse) -> Vec<Row> {
    let mut rows: Vec<_> = assets
        .into_iter()
        .filter(|(asset, _)| {
            browse
                .filters
                .format
                .is_none_or(|filter| filter.matches(asset.format))
        })
        .map(|(asset, state)| {
            let file = std::fs::metadata(&asset.path)
                .ok()
                .filter(|file| file.is_file())
                .map(|file| FileInfo {
                    bytes: file.len(),
                    created: file.created().ok(),
                    modified: file.modified().ok(),
                });
            Row {
                available: file.is_some(),
                file,
                state,
                asset,
            }
        })
        .filter(|row| {
            browse
                .filters
                .available
                .is_none_or(|available| available == row.available)
        })
        .collect();
    match browse.order {
        AssetOrder::ViewDefault if browse.view == AssetView::Random => {
            rows.sort_by_cached_key(|row| {
                let mut hash = std::collections::hash_map::DefaultHasher::new();
                (browse.shuffle, row.asset.id).hash(&mut hash);
                (hash.finish(), row.asset.id)
            });
        }
        AssetOrder::ViewDefault => {}
        AssetOrder::Name => rows.sort_by(|a, b| a.asset.display_name.cmp(&b.asset.display_name)),
        AssetOrder::NameDescending => {
            rows.sort_by(|a, b| b.asset.display_name.cmp(&a.asset.display_name))
        }
        AssetOrder::Newest => {
            rows.sort_by_key(|row| std::cmp::Reverse(row.asset.imported_at_unix_ms))
        }
        AssetOrder::Oldest => rows.sort_by_key(|row| row.asset.imported_at_unix_ms),
    }
    rows
}

fn filter_menu(ui: &mut Ui, filters: &mut Filters, tags: &BTreeMap<String, u64>) {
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
    if *filters != Filters::default() {
        Divider::horizontal().show(ui);
        if MenuItem::new(Word::plain("Clear filters")).show(ui).ran {
            *filters = Filters::default();
        }
    }
}

fn order_menu(ui: &mut Ui, order: &mut AssetOrder) {
    for (value, name) in [
        (AssetOrder::ViewDefault, "Default order"),
        (AssetOrder::Name, "Name A–Z"),
        (AssetOrder::NameDescending, "Name Z–A"),
        (AssetOrder::Newest, "Newest added"),
        (AssetOrder::Oldest, "Oldest added"),
    ] {
        if MenuItem::new(Word::plain(name))
            .check(*order == value)
            .show(ui)
            .ran
        {
            *order = value;
        }
    }
}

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
}

struct AddTagsDraft {
    assets: Vec<Uuid>,
    available: Vec<String>,
    selected: BTreeSet<String>,
}

const NOTE_DELAY: Duration = Duration::from_millis(400);

struct Desktop {
    host: Arc<Host>,
    environment: RootEnv,
    panels: FilePanels,
    dialogs: DialogHost,
    queue: JobQueue<Option<&'static str>, Result<Update, Error>>,
    pending_pick: Option<(PickId, Pick)>,
    relink_original: Option<PathBuf>,
    relink_review: Option<RelinkReview>,
    work: Option<Word>,
    library_lifecycle: Option<PathBuf>,
    library: Option<OpenLibrary>,
    library_needs_reload: bool,
    library_draft: Option<LibraryDraft>,
    library_list_open: bool,
    recents: Vec<RecentLibrary>,
    browsing_files: bool,
    files: FileBrowser,
    query: String,
    browse: Browse,
    categories: Vec<Category>,
    organization: Organization,
    notes_draft: Option<(Uuid, String)>,
    pending_notes: HashMap<(PathBuf, Uuid), PendingNote>,
    closing: bool,
    close_note_dialog: bool,
    tag_draft: Option<String>,
    add_tags_draft: Option<AddTagsDraft>,
    delete_category: Option<Uuid>,
    delete_library: Option<PathBuf>,
    convert_library: Option<PathBuf>,
    empty_trash_open: bool,
    open_categories: OpenSet<Uuid>,
    collapsed_sections: HashSet<Uuid>,
    category_draft: Option<CategoryDraft>,
    rows: Vec<Row>,
    positions: HashMap<Uuid, usize>,
    asset_grid: AssetGrid,
    status: Option<Status>,
    alert: Option<Alert>,
    announcement: Option<String>,
    previews: Previews,
    viewer: Viewer,
    restore_grid_focus: bool,
    selection: Selection<GridEntry>,
    display: DisplayMode,
    zoom: f64,
    zoom_limit: f64,
    show_details: bool,
    navigation_hidden: bool,
    inspector_hidden: bool,
    sidebar_focus: Option<Sidebar>,
    sidebar_selection: SidebarSelection,
}

impl Desktop {
    fn new(ctx: &Context) -> Self {
        let previews = Previews::new(ctx);
        let ctx = ctx.clone();
        let wake = Wake::new(move || ctx.request_repaint());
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
        let options = QueueOptions {
            lanes: 1,
            ..QueueOptions::default()
        };
        let queue = JobQueue::new(host.jobs_shared().clone(), wake.clone(), options);
        let viewer = Viewer::new(&host, wake);
        Self {
            host,
            environment: RootEnv::default().mode(ModeChoice::System).theme(
                ThemeId::parse("craft.graphite").unwrap_or_else(|_| ThemeId::suite_default()),
            ),
            panels,
            dialogs: DialogHost::new(),
            queue,
            pending_pick: None,
            relink_original: None,
            relink_review: None,
            work: None,
            library_lifecycle: None,
            library: None,
            library_needs_reload: false,
            library_draft: None,
            library_list_open: true,
            recents: desktop_recents::load(),
            browsing_files: true,
            files: FileBrowser::new(),
            query: String::new(),
            browse: Browse::default(),
            categories: Vec::new(),
            organization: Organization::default(),
            notes_draft: None,
            pending_notes: HashMap::new(),
            closing: false,
            close_note_dialog: false,
            tag_draft: None,
            add_tags_draft: None,
            delete_category: None,
            delete_library: None,
            convert_library: None,
            empty_trash_open: false,
            open_categories: OpenSet::new(),
            collapsed_sections: HashSet::new(),
            category_draft: None,
            rows: Vec::new(),
            positions: HashMap::new(),
            asset_grid: AssetGrid::default(),
            status: None,
            alert: None,
            announcement: None,
            previews,
            viewer,
            restore_grid_focus: false,
            selection: Selection::default(),
            display: DisplayMode::default(),
            zoom: TileZoom::Ladder.default_value(),
            zoom_limit: 5.0,
            show_details: false,
            navigation_hidden: false,
            inspector_hidden: false,
            sidebar_focus: None,
            sidebar_selection: SidebarSelection::default(),
        }
    }

    fn idle(&self) -> bool {
        self.pending_pick.is_none() && self.work.is_none()
    }

    fn pick(&mut self, kind: Pick, request: PickRequest) {
        if self.idle() {
            self.pending_pick = Some((self.host.files().pick(request), kind));
        }
    }

    fn submit(&mut self, operation: Operation, text: Word) {
        self.status = None;
        self.announcement = Some(text.english.to_owned());
        self.work = Some(text);
        self.library_lifecycle = match &operation {
            Operation::ConvertLibrary(path) | Operation::DeleteLibrary(path) => Some(path.clone()),
            _ => None,
        };
        let alert = operation.error_alert();
        self.queue
            .submit(alert, Priority::VISIBLE, move |_| block_on(operation.run()));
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
                Pick::Add => {
                    let paths = picked.paths();
                    if let Some(library) = &self.library
                        && !paths.is_empty()
                    {
                        self.submit(
                            Operation::Add(library.path.clone(), paths, self.browse.clone()),
                            Word::plain("Adding files…"),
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
            },
        }
    }

    fn receive_work(&mut self) {
        let Some(finished) = self.queue.try_recv() else {
            return;
        };
        self.work = None;
        self.library_lifecycle = None;
        match finished.result {
            Ok(Update::DirectoryRead(directory, position)) => {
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
                self.files.file_selection = Selection::default();
            }
            Ok(Update::FileOpened) => {}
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
            Ok(Update::FilesMoved(moved, directory, failure)) => {
                self.files.file_selection = Selection::default();
                let mut details = failure.into_iter().collect::<Vec<_>>();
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
            Ok(Update::DiskEdited(moved, directory)) => {
                if moved {
                    self.files.file_clipboard = None;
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
                        self.announcement =
                            Some(Word::plain("Category updated").english.to_owned());
                    }
                    Err(error) => self.set_status(
                        Tone::Warn,
                        "Change saved, but the category could not be refreshed".to_owned(),
                        vec![error.to_string()],
                    ),
                }
            }
            Ok(Update::FileInspected(index, format)) => {
                if let Some(entry) = self
                    .files
                    .directory
                    .as_ref()
                    .and_then(|directory| directory.entries.get(index))
                {
                    self.files.file_selection = Selection::single(index);
                    self.files.open_file = Some(index);
                    self.viewer.open(entry.path.clone(), format, None);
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
                self.browsing_files = false;
                self.library_list_open = false;
                self.sidebar_selection = SidebarSelection::View(AssetView::All);
                self.files.open_file = None;
                self.files.context_menu = None;
                self.library = Some(library);
                self.library_needs_reload = needs_reload;
                self.previews.clear();
                self.viewer.close();
                self.restore_grid_focus = false;
                self.selection = Selection::default();
                self.library_draft = None;
                self.query.clear();
                self.browse = Browse::default();
                self.categories = categories;
                self.organization = organization;
                self.notes_draft = None;
                self.tag_draft = None;
                self.add_tags_draft = None;
                self.delete_category = None;
                self.open_categories = OpenSet::new();
                self.collapsed_sections.clear();
                self.category_draft = None;
                self.replace_rows(rows);
                self.announcement = Some(Word::plain("Library imported").english.to_owned());
                if !warnings.is_empty() {
                    self.set_status(
                        Tone::Warn,
                        "Library opened with warnings".to_owned(),
                        warnings,
                    );
                }
            }
            Ok(Update::Found(browse, rows, categories, organization)) => {
                self.browsing_files = false;
                self.sidebar_selection = SidebarSelection::View(browse.view.clone());
                self.categories = categories;
                self.organization = organization;
                if self.browse.view != browse.view {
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
                self.announcement = Some(format!("{} results", self.rows.len()));
            }
            Ok(Update::CategoryCreated(id, parent, categories)) => {
                self.categories = categories;
                self.category_draft = None;
                if let Some(parent) = parent {
                    self.open_categories.set(&parent, true);
                }
                self.browse = Browse {
                    view: AssetView::Category(id),
                    query: String::new(),
                    hide_subcategories: false,
                    ..self.browse.clone()
                };
                self.query.clear();
                self.replace_rows(Vec::new());
                self.announcement = Some("Category created".to_owned());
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
                if self.library.as_ref().is_some_and(|open| open.path == path) {
                    self.library = None;
                    self.rows.clear();
                    self.positions.clear();
                    self.asset_grid = AssetGrid::default();
                    self.categories.clear();
                    self.organization = Organization::default();
                    self.selection = Selection::default();
                    self.browse = Browse::default();
                    self.query.clear();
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
                    self.library_draft = None;
                    self.tag_draft = None;
                    self.add_tags_draft = None;
                    self.delete_category = None;
                    self.open_categories = OpenSet::new();
                    self.collapsed_sections.clear();
                    self.category_draft = None;
                    self.notes_draft = None;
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
            Ok(Update::TagCreated(organization)) => {
                self.organization = organization;
                if let Some(draft) = &mut self.tag_draft {
                    draft.clear();
                }
                self.announcement = Some("Tag created".to_owned());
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
                            self.organization.assets.entry(id).or_default().notes = text;
                        }
                    }
                    Err(error) => {
                        if let Some(note) = self.pending_notes.get_mut(&key) {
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
                self.browse = browse;
                self.organization = organization;
                self.replace_rows(rows);
                self.announcement = Some("Category deleted".to_owned());
            }
            Ok(Update::Edited(message, rows)) => match rows {
                Ok((rows, organization)) => {
                    self.organization = organization;
                    self.replace_rows(rows);
                    self.announcement = Some(message.to_owned());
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
            Ok(Update::Added(outcomes, rows)) => self.report_import(outcomes, rows),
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
                if finished.key == Some("Could not create library") && self.library_draft.is_some()
                {
                    self.set_status(
                        Tone::Warn,
                        "Could not create library".into(),
                        vec![error.to_string()],
                    );
                } else if let Some(title) = finished.key {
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
        self.status = Some(Status {
            tone,
            summary,
            details,
        });
    }

    fn failure(&mut self, message: String) {
        self.set_status(Tone::Bad, message, Vec::new());
    }

    fn report_import(
        &mut self,
        outcomes: Vec<Added>,
        rows: Result<(Vec<Row>, Organization), Error>,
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
        match rows {
            Ok((rows, organization)) => {
                self.organization = organization;
                self.replace_rows(rows);
            }
            Err(error) => details.push(format!("Could not refresh the list: {error}")),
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

    fn replace_rows(&mut self, rows: Vec<Row>) {
        for row in &rows {
            self.previews.observe(
                &row.asset.path,
                row.file
                    .as_ref()
                    .map(|file| craft::browse::thumbs::FileStat {
                        len: file.bytes,
                        modified: file.modified,
                    }),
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
        self.asset_grid = asset_grid;
    }

    fn open_picker(&mut self) {
        self.pick(
            Pick::Open,
            PickRequest::open("import-library").title("Import library"),
        );
    }

    fn sidebar_button(&mut self, ui: &mut Ui, sidebar: Sidebar) {
        let compact = match sidebar {
            Sidebar::Navigation => &mut self.navigation_hidden,
            Sidebar::Inspector => &mut self.inspector_hidden,
        };
        let label = match (sidebar, *compact) {
            (Sidebar::Navigation, false) => "Hide navigation",
            (Sidebar::Navigation, true) => "Show navigation",
            (Sidebar::Inspector, false) => "Hide inspector",
            (Sidebar::Inspector, true) => "Show inspector",
        };
        let icon = match sidebar {
            Sidebar::Navigation => "panel_left",
            Sidebar::Inspector => "panel_right",
        };
        let mut button = chrome_icon(icon, label);
        if self.sidebar_focus == Some(sidebar) {
            button = button.request_focus(FocusRequest::Take);
            self.sidebar_focus = None;
        }
        if button.show(ui).clicked() {
            *compact = !*compact;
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

    fn can_import(&self) -> bool {
        self.idle() && self.library.is_some() && self.browse.view != AssetView::Trash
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
                        .enabled(self.idle())
                }
            });
        for event in out.events {
            if let CollectionEvent::Activate(view) = event {
                if let Some(view) = view {
                    self.navigate_to(view, ui.ctx());
                } else if self.idle() {
                    self.open_tag_manager();
                }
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
        if !self.idle() {
            return;
        }
        if self.browse.view == view && !self.browsing_files {
            self.viewer_action(ViewerAction::Back, ctx);
        } else if let Some(library) = &self.library {
            let path = library.path.clone();
            self.sidebar_selection = SidebarSelection::View(view.clone());
            self.close_file_viewer();
            self.browsing_files = false;
            self.category_draft = None;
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
        let tree = CategoryTree::new(
            &self.categories,
            draft.map(|draft| &draft.category),
            &self.open_categories,
        );
        let edited = RefCell::new(None);
        let create = Cell::new(false);
        let cancel = Cell::new(false);
        let draft_icon = Cell::new(None);
        let can_drop = idle && self.browse.view != AssetView::Trash;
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
                if tree.has_children(cx.at) {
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
        if let Some(id) = out.menu.as_ref().map(|request| request.key)
            && id != DRAFT_CATEGORY
            && let Some(at) = tree.index_of(&id)
        {
            let appearance = &tree.rows[at].0.appearance;
            let _ = Menu::context(Word::plain("Category appearance"), &out.response).show(
                ui,
                |ui, _| {
                    change = appearance_menu(ui, appearance).map(|look| (id, look));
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
        for event in out.events {
            match event {
                CollectionEvent::Dropped {
                    at: DropAt::Onto(id),
                    payload,
                    ..
                } if can_drop && id != DRAFT_CATEGORY => {
                    if let Some(assets) = payload.get::<DraggedAssets>() {
                        self.edit_metadata(
                            assets.0.clone(),
                            MetadataEdit::Category { id, linked: true },
                        );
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
    }

    fn edit_metadata(&mut self, assets: Vec<Uuid>, edit: MetadataEdit) {
        if self.idle()
            && !assets.is_empty()
            && let Some(library) = &self.library
        {
            self.submit(
                Operation::Metadata(library.path.clone(), assets, edit, self.browse.clone()),
                Word::plain("Saving asset details…"),
            );
        }
    }

    fn category_delete_dialog(&mut self, ui: &mut Ui) {
        let category = self
            .delete_category
            .and_then(|id| self.categories.iter().find(|category| category.id == id));
        let mut open = category.is_some();
        let buttons = [
            FooterButton::new(Word::plain("Delete category"), DialogRole::Accept),
            FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
        ];
        let shown = Dialog::prompt(Word::plain("Delete category"))
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                if let Some(category) = category {
                    Text::new(format!("Delete “{}”?", category.name)).show(ui);
                    if self
                        .categories
                        .iter()
                        .any(|child| child.parent == Some(category.id))
                    {
                        Text::new(Word::plain("Its subcategories will also be deleted.")).show(ui);
                    }
                    Text::new(Word::plain("The assets will stay in the library.")).show(ui);
                }
            });
        if shown.output.closed.is_some() {
            if shown.output.picked == Some(0)
                && self.idle()
                && let (Some(id), Some(library)) = (self.delete_category, &self.library)
            {
                self.submit(
                    Operation::DeleteCategory(library.path.clone(), id, self.browse.clone()),
                    Word::plain("Deleting category…"),
                );
            }
            self.delete_category = None;
        }
    }

    fn inspector(&mut self, ui: &mut Ui) {
        ui.add_enabled_ui(!self.viewer.editing_comment(), |ui| {
            self.inspector_content(ui)
        });
    }

    fn preview_paths(&self, assets: &[Uuid]) -> [Option<&std::path::Path>; 3] {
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
                .map(|row| row.asset.path.as_path())
        })
    }

    fn inspector_preview(&self, ui: &mut Ui, assets: &[Uuid]) {
        let count = assets.len();
        let paths = self.preview_paths(assets);
        let label: craft::ui::runtime::env::Label = if count > 1 {
            let label = Env::of(ui)
                .view()
                .resolve(&Word::plain("Selected images preview").into());
            format!("{} · {count}", label.as_str()).into()
        } else {
            Word::plain("Selected image").into()
        };
        let width = ui.available_width();
        let sizes = &Env::of(ui).tokens.size.thumb;
        let height = if count == 1 {
            paths[0]
                .and_then(|path| self.previews.dimensions(path))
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

    fn paint_drag_preview(&self, ui: &Ui) {
        let ctx = ui.ctx();
        let Some(assets) = drag::active::<DraggedAssets>(ctx) else {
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
        self.previews.paint_selection(
            &cx,
            rect,
            self.preview_paths(&assets.0),
            assets.0.len(),
            PreviewSurface::Drag,
        );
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
            && Button::new(Word::plain("Show library folder"))
                .size(ControlSize::Sm)
                .sizing(Sizing::FillWidth)
                .enabled(self.idle())
                .show(ui)
                .clicked()
        {
            self.submit(
                Operation::ShowLibraryFolder(folder.to_path_buf()),
                Word::plain("Opening library folder…"),
            );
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
                self.inspector_preview(ui, &assets);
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
            self.inspector_preview(ui, &assets);
        }
        let gap = Env::of(ui).tokens.space.gap;
        ui.add_space(gap.row);
        Text::new(row.asset.display_name.clone())
            .role(TypeRole::BodyStrong)
            .elide(Elide::Middle)
            .show(ui);
        if row.available && self.viewer.asset().is_none() {
            let label = if row.asset.format.is_model() {
                "Open 3D preview"
            } else if row.asset.format.is_video() || row.asset.format.is_audio() {
                "Open player"
            } else if row.asset.format.is_font() {
                "Open font specimen"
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

        let state = row.state;
        self.asset_metadata(ui, &assets);
        self.file_properties(ui, &self.rows[at]);
        ui.add_space(gap.section);
        let idle = self.idle();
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
            self.submit(
                Operation::Edit(
                    library.path.clone(),
                    selected,
                    AssetEdit::Trash(!state.trashed),
                    self.browse.clone(),
                ),
                Word::plain("Updating asset…"),
            );
        }
    }

    fn file_properties(&self, ui: &mut Ui, row: &Row) {
        let format = row.asset.format.name();
        let mut properties = vec![("Format", format.to_owned())];
        if row.available
            && let Some(size) = self.previews.dimensions(&row.asset.path)
        {
            properties.push(("Dimensions", format!("{} × {} px", size.width, size.height)));
        }
        properties.extend(self.previews.properties(&row.asset.path));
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
                        IconSpec::svg(IconId::new("bookmark")),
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
            .enabled(enabled && available.clone().next().is_some())
            .show(ui)
            .clicked()
        {
            self.add_tags_draft = Some(AddTagsDraft {
                assets: ids.to_vec(),
                available: available.cloned().collect(),
                selected: BTreeSet::new(),
            });
        }

        ui.add_space(gap);
        Text::new(Word::plain("Categorys"))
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
        }
        if let Some(edit) = edit {
            self.edit_metadata(ids.to_vec(), edit);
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
            self.submit(
                Operation::Edit(
                    library.path.clone(),
                    id,
                    AssetEdit::Favorite(favorite),
                    self.browse.clone(),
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
            && self.library_lifecycle.as_ref() != Some(&library.path);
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
                },
            );
            ui.ctx().request_repaint_after(NOTE_DELAY);
        }
    }

    fn open_tag_manager(&mut self) {
        self.status = None;
        self.tag_draft = Some(String::new());
    }

    fn add_tags_dialog(&mut self, ui: &mut Ui) {
        let idle = self.idle();
        let Some(draft) = &mut self.add_tags_draft else {
            return;
        };
        let mut open = true;
        let has_selection = Cell::new(!draft.selected.is_empty());
        let buttons = [
            FooterButton::new(Word::plain("Add selected tags"), DialogRole::Accept)
                .enabled(idle && has_selection.get()),
            FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
        ];
        let shown = Dialog::prompt(Word::plain("Add tags"))
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .settle_buttons(|_, buttons| buttons[0].set_enabled(idle && has_selection.get()))
            .show(ui, |ui, _| {
                set_tag_dialog_width(ui);
                let height = Env::of(ui).tokens.size.control.sm;
                let gap = ui.spacing().item_spacing.y;
                let visible = draft.available.len().min(8);
                let list_height = height * visible as f32 + gap * visible.saturating_sub(1) as f32;
                let (list_rect, _) = ui.allocate_exact_size(
                    craft::egui::vec2(ui.available_width(), list_height),
                    craft::egui::Sense::hover(),
                );
                Stack::new()
                    .id_salt("add-tags-list")
                    .scroll(Scroll::vertical())
                    .show_at(ui, list_rect, |ui, _| {
                        for tag in &draft.available {
                            let previous = draft.selected.contains(tag);
                            let mut selected = previous;
                            let uses = self.organization.tags.get(tag).copied().unwrap_or_default();
                            ui.allocate_ui_with_layout(
                                craft::egui::vec2(ui.available_width(), height),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    Checkbox::new(Bind::bound(&mut selected))
                                        .id_salt(tag)
                                        .label(tag.clone())
                                        .size(ControlSize::Sm)
                                        .enabled(idle)
                                        .show(ui);
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        Text::new(uses.to_string()).shade(Shade::Muted).show(ui);
                                    });
                                },
                            );
                            if selected != previous {
                                if selected {
                                    draft.selected.insert(tag.clone());
                                } else {
                                    draft.selected.remove(tag);
                                }
                            }
                        }
                    });
                has_selection.set(!draft.selected.is_empty());
            });
        if shown.output.closed.is_some()
            && let Some(draft) = self.add_tags_draft.take()
            && shown.output.picked == Some(0)
            && !draft.selected.is_empty()
        {
            self.edit_metadata(
                draft.assets,
                MetadataEdit::Tags {
                    add: draft.selected.into_iter().collect(),
                    remove: Vec::new(),
                },
            );
        }
    }

    fn manage_tags_dialog(&mut self, ui: &mut Ui) {
        const TAG_NAME: ColumnKey = ColumnKey::new("tag-name");
        const TAG_USES: ColumnKey = ColumnKey::new("tag-uses");
        let visible = self.tag_draft.is_some() && self.library.is_some();
        let mut open = visible;
        let idle = self.idle();
        let mut empty = String::new();
        let draft = self.tag_draft.as_mut().unwrap_or(&mut empty);
        let buttons = [
            FooterButton::new(Word::plain("Create tag"), DialogRole::Accept)
                .enabled(idle && !draft.trim().is_empty())
                .stays_open(true),
            FooterButton::new(Word::plain("Close"), DialogRole::Cancel),
        ];
        let shown = Dialog::prompt(Word::plain("Manage tags"))
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                set_tag_dialog_width(ui);
                if let Some(status) = &self.status {
                    Notice::new(status.tone, status.summary.clone()).show(ui);
                }
                let entered = TextField::new(Word::plain("Tag name"), Bind::bound(&mut *draft))
                    .placeholder(Word::plain("New tag name"))
                    .submits()
                    .enabled(idle)
                    .sizing(Sizing::FillWidth)
                    .show(ui)
                    .submitted;
                let entries: Vec<_> = self.organization.tags.iter().collect();
                let source = keyed(&entries, |(tag, _)| (*tag).clone())
                    .with_text(|(tag, _)| Cow::Borrowed(tag.as_str()));
                let columns = vec![
                    ColumnSpec::new(TAG_NAME, Word::plain("Tag"), ColumnWidth::fill(1.0)),
                    ColumnSpec::new(TAG_USES, Word::plain("Uses"), ColumnWidth::Content),
                ];
                List::new(Word::plain("Library tags"))
                    .columns(columns)
                    .header(false)
                    .natural_height(true)
                    .max_rows(8)
                    .empty(Word::plain("No tags in this library"))
                    .sizing(Sizing::FillWidth)
                    .show_items(ui, &source, &mut |tag, cx| {
                        ListRow::new(tag.clone())
                            .cells(cx.cells())
                            .cell(TAG_USES, self.organization.tags[tag].to_string())
                            .cell_muted(TAG_USES)
                            .tooltip(tag.clone())
                    });
                entered
            });
        if visible && shown.output.closed.is_some() {
            self.tag_draft = None;
        } else if visible
            && idle
            && (shown.output.picked == Some(0) || shown.inner.unwrap_or(false))
            && !draft.trim().is_empty()
            && let Some(library) = &self.library
        {
            let tag = draft.trim().to_owned();
            self.submit(
                Operation::CreateTag(library.path.clone(), tag),
                Word::plain("Creating tag…"),
            );
        }
    }

    fn workspace_header(&mut self, ui: &mut Ui) {
        let available = ui.available_rect_before_wrap();
        let viewport = ui.ctx().content_rect();
        let left = (viewport.left() + sidebar_width(ui, self.navigation_hidden))
            .clamp(available.left(), available.right());
        let viewed = if self.browsing_files {
            None
        } else {
            self.viewed_position()
        };
        let file_viewing = self.browsing_files && self.files.open_file.is_some();
        let right = (viewport.right() - sidebar_width(ui, self.inspector_hidden))
            .clamp(left, available.right());
        let inspector_button_left =
            right.min((available.right() - Env::of(ui).tokens.size.control.md).max(left));
        let toolbar_right = (inspector_button_left - ui.spacing().item_spacing.x).max(left);

        if !self.navigation_hidden {
            let rect =
                Rect::from_min_max(available.min, craft::egui::pos2(left, available.bottom()));
            ui.scope_builder(
                UiBuilder::new()
                    .id_salt("nav-header")
                    .max_rect(rect)
                    .layout(Layout::right_to_left(Align::Center)),
                |ui| {
                    self.sidebar_button(ui, Sidebar::Navigation);
                },
            );
        }
        let rect = Rect::from_min_max(
            craft::egui::pos2(left, available.top()),
            craft::egui::pos2(toolbar_right, available.bottom()),
        );
        if let Some(at) = viewed {
            let writable = self.can_write_comment();
            ui.scope_builder(
                UiBuilder::new().id_salt("viewer-toolbar").max_rect(rect),
                |ui| {
                    ui.set_clip_rect(ui.clip_rect().intersect(rect));
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        if self.navigation_hidden {
                            self.sidebar_button(ui, Sidebar::Navigation);
                        }
                        if let Some(action) = self.viewer.header(
                            ui,
                            &self.rows[at].asset.display_name,
                            self.asset_grid.visible_positions[&self.rows[at].asset.id],
                            self.asset_grid.visible_assets.len(),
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
                        if self.navigation_hidden {
                            self.sidebar_button(ui, Sidebar::Navigation);
                        }
                        if let Some(action) = self.file_viewer_header(ui) {
                            self.file_viewer_action(action);
                        }
                    });
                },
            );
        } else if self.browsing_files && self.sidebar_selection == SidebarSelection::Trash {
            ui.scope_builder(
                UiBuilder::new().id_salt("trash-toolbar").max_rect(rect),
                |ui| {
                    ui.horizontal(|ui| self.trash_toolbar(ui));
                },
            );
        } else if self.browsing_files {
            self.file_workspace_toolbar(ui, rect);
        } else {
            self.workspace_toolbar(ui, rect);
        }
        let rect = Rect::from_min_max(
            craft::egui::pos2(inspector_button_left, available.top()),
            available.max,
        );
        ui.scope_builder(
            UiBuilder::new()
                .id_salt("inspector-header")
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| self.sidebar_button(ui, Sidebar::Inspector),
        );
    }

    fn viewed_position(&self) -> Option<usize> {
        self.positions.get(&self.viewer.asset()?).copied()
    }

    fn can_write_comment(&self) -> bool {
        self.idle() && self.browse.view != AssetView::Trash && !self.closing
    }

    fn open_asset(&mut self, at: usize, ctx: &Context) {
        let Some(library) = &self.library else { return };
        let row = &self.rows[at];
        let Some(&position) = self.asset_grid.visible_positions.get(&row.asset.id) else {
            return;
        };
        self.viewer.open(
            row.asset.path.clone(),
            Some(row.asset.format),
            Some((row.asset.id, library.path.clone())),
        );
        self.announcement = Some(format!(
            "{} · {} / {}",
            row.asset.display_name,
            position + 1,
            self.asset_grid.visible_assets.len()
        ));
        ctx.request_repaint();
    }

    fn viewer_action(&mut self, action: ViewerAction, ctx: &Context) {
        let Some(at) = self.viewed_position() else {
            return;
        };
        let position = self.asset_grid.visible_positions[&self.rows[at].asset.id];
        let next = match action {
            ViewerAction::ToggleCommentTool => {
                if self.can_write_comment() {
                    self.viewer.toggle_comment_tool();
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
                    self.submit(
                        Operation::OpenFile(path.to_path_buf()),
                        Word::plain("Opening file…"),
                    );
                }
                return;
            }
            ViewerAction::Previous => position.checked_sub(1),
            ViewerAction::Next => Some(position + 1),
        };
        if let Some(next) = next.and_then(|index| self.asset_grid.visible_assets.get(index))
            && let Some(&at) = self.positions.get(next)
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

    fn library_section(&mut self, ui: &mut Ui) {
        let appearance = self
            .library
            .as_ref()
            .map(|library| library.library.appearance.clone());
        let idle = self.idle();
        let list_visible = self.library.is_none() || self.library_list_open;
        let can_show_list = self.library.is_some() && !self.library_list_open;
        let mut action = None;
        let mut show_list = false;
        let shown = Section::new(Word::plain("Library"))
            .id_salt("sidebar-library")
            .controls(|ui, _| {
                action = library_dropdown(ui, appearance.as_ref(), idle, !list_visible);
                if can_show_list && chrome_icon("list", "All libraries").show(ui).clicked() {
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
            if hovered
                && ui.ctx().input(|input| input.pointer.any_released())
                && let Some(library) = &self.library
            {
                let path = library.path.clone();
                self.submit(
                    Operation::Add(path, files.0.clone(), self.browse.clone()),
                    Word::plain("Adding dropped files…"),
                );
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
        let idle = self.idle();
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
                add = chrome_icon("plus", label).enabled(idle).show(ui).clicked();
            })
            .show(ui, |ui, _| self.category_tree(ui));
        if add {
            self.start_category(parent);
        }
    }

    fn apply_library_menu(&mut self, action: LibraryMenuAction, ctx: &Context) {
        match action {
            LibraryMenuAction::Create => self.open_create_library(ctx),
            LibraryMenuAction::Open => self.open_picker(),
            LibraryMenuAction::OpenFolder => self.pick(
                Pick::OpenLibraryFolder,
                PickRequest::folder("import-library-folder").title("Import library folder"),
            ),
            LibraryMenuAction::SetAppearance(appearance) => {
                if let Some(library) = &self.library {
                    let path = library.path.clone();
                    self.submit(
                        Operation::SetLibraryAppearance(path, appearance),
                        Word::plain("Saving library appearance…"),
                    );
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
            let rows = ui
                .add_enabled_ui(self.idle(), |ui| {
                    List::new(Word::plain("Libraries"))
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
                        })
                })
                .inner;
            (rows.events, rows.menu, rows.response)
        };
        let mut open = None;
        let mut remove = None;
        let mut delete = None;
        let mut convert = None;
        if let Some(request) = menu {
            let path = request.key;
            let _ = Menu::context(Word::plain("Library"), &response).show(ui, |ui, _| {
                if MenuItem::new(Word::plain("Show library"))
                    .icon(IconSpec::svg(IconId::new("folder_open")))
                    .show(ui)
                    .ran
                {
                    open = Some(path.clone());
                }
                if self
                    .recents
                    .iter()
                    .any(|entry| entry.path() == path && entry.kind == LibraryKind::Linked)
                    && MenuItem::new(Word::plain("Convert to Managed…"))
                        .enabled(
                            self.idle()
                                && !self
                                    .pending_notes
                                    .keys()
                                    .any(|(catalog, _)| catalog == &path),
                        )
                        .show(ui)
                        .ran
                {
                    convert = Some(path.clone());
                }
                if MenuItem::new(Word::plain("Remove library from list"))
                    .icon(IconSpec::svg(IconId::new("trash")))
                    .show(ui)
                    .ran
                {
                    remove = Some(path.clone());
                }
                if MenuItem::new(Word::plain("Delete"))
                    .icon(IconSpec::svg(IconId::new("trash")))
                    .enabled(
                        cfg!(any(target_os = "linux", target_os = "macos", windows))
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
        if let Some(path) = convert {
            self.convert_library = Some(path);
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

    fn library_conversion_dialog(&mut self, ui: &mut Ui) {
        let Some(path) = &self.convert_library else {
            return;
        };
        let idle = self.idle()
            && !self
                .pending_notes
                .keys()
                .any(|(catalog, _)| catalog == path);
        let mut open = true;
        let shown = Dialog::prompt(Word::plain("Convert to Managed library?"))
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain("Convert"), DialogRole::Accept).enabled(idle),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(Word::plain("AssetCraft will copy and verify the assets. The original files will stay where they are.")).show(ui);
                if library_package_folder(path).is_none() {
                    Text::new(Word::plain("A new library folder will be created beside this catalog.")).show(ui);
                }
            });
        if shown.output.closed.is_some()
            && let Some(path) = self.convert_library.take()
            && shown.output.picked == Some(0)
            && idle
        {
            self.submit(
                Operation::ConvertLibrary(path),
                Word::plain("Copying and verifying library assets…"),
            );
        }
    }

    fn library_delete_dialog(&mut self, ui: &mut Ui) {
        let Some(path) = &self.delete_library else {
            return;
        };
        let folder = library_package_folder(path);
        let target = folder.unwrap_or(path);
        let message = if folder.is_some() {
            "The entire library folder and its contents will be moved to the system trash."
        } else {
            "The library catalog file will be moved to the system trash."
        };
        let idle = self.idle()
            && !self
                .pending_notes
                .keys()
                .any(|(catalog, _)| catalog == path);
        let mut open = true;
        let shown = Dialog::prompt(Word::plain("Delete library?"))
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain("Move to Trash"), DialogRole::Destructive)
                    .enabled(idle),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(Word::plain(message)).show(ui);
                Text::new(target.display().to_string())
                    .elide(Elide::Path)
                    .show(ui);
            });
        if shown.output.closed.is_some()
            && let Some(path) = self.delete_library.take()
            && shown.output.picked == Some(0)
            && idle
        {
            self.submit(
                Operation::DeleteLibrary(path),
                Word::plain("Moving library to system trash…"),
            );
        }
    }

    fn choose_library(&mut self, path: PathBuf) {
        if !self.idle() {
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
            view => NAVIGATION_ITEMS
                .iter()
                .find(|(candidate, _, _)| candidate.as_ref() == Some(view))
                .map_or_else(|| "Library".to_owned(), |(_, name, _)| (*name).to_owned()),
        }
    }

    fn display_control(&mut self, ui: &mut Ui) {
        let entries = [
            Entry::new(DisplayMode::Justified, Word::plain("Justified"))
                .icon(IconSpec::svg(IconId::new("layout_grid"))),
            Entry::new(DisplayMode::Grid, Word::plain("Grid"))
                .icon(IconSpec::svg(IconId::new("grid"))),
            Entry::new(DisplayMode::List, Word::plain("List"))
                .icon(IconSpec::svg(IconId::new("list"))),
        ];
        let _ = Segmented::new(
            Word::plain("View"),
            Bind::bound(&mut self.display),
            &entries,
        )
        .sizing(Sizing::Content)
        .size(ControlSize::Md)
        .show(ui);
    }

    fn workspace_toolbar(&mut self, ui: &mut Ui, room: Rect) {
        let env = Env::of(ui);
        let gap = env.tokens.space.gap.item;
        let rail = env.tokens.size.rail.width;
        let side_width = (room.width() - rail * 3.5).max(0.0) / 2.0;
        let modes = Rect::from_min_max(
            craft::egui::pos2(room.left() + side_width, room.top()),
            craft::egui::pos2(room.right() - side_width, room.bottom()),
        );
        let left = Rect::from_min_max(room.min, craft::egui::pos2(modes.left(), room.bottom()));
        let right = Rect::from_min_max(craft::egui::pos2(modes.right(), room.top()), room.max);

        ui.scope_builder(
            UiBuilder::new()
                .id_salt("view-title")
                .max_rect(left)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.add_space(f32::from(panel_padding(ui)));
                if self.navigation_hidden {
                    self.sidebar_button(ui, Sidebar::Navigation);
                }
                Text::new(self.view_title())
                    .role(TypeRole::BodyStrong)
                    .elide(Elide::Middle)
                    .show(ui);
                self.add_button(ui);
            },
        );

        ui.scope_builder(
            UiBuilder::new()
                .id_salt("view-mode")
                .max_rect(modes)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.set_width(modes.width());
                self.display_control(ui);
            },
        );

        let search_pad = if right.width() >= rail * 2.0 {
            gap
        } else {
            0.0
        };
        let search_room = right.shrink2(craft::egui::vec2(search_pad, 0.0));
        ui.scope_builder(
            UiBuilder::new()
                .id_salt("search")
                .max_rect(search_room)
                .layout(Layout::right_to_left(Align::Center)),
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(search_room));
                self.browse_controls(ui);
            },
        );
    }

    fn browse_controls(&mut self, ui: &mut Ui) {
        let idle = self.idle();
        let rail = Env::of(ui).tokens.size.rail.width;
        let has_children = self.browse.category().is_some_and(|parent| {
            self.categories
                .iter()
                .any(|category| category.parent == Some(parent))
        });
        let toolbar_toggle = has_children && ui.available_width() >= rail * 2.0;
        let width = ui.available_width() - if toolbar_toggle { rail } else { 0.0 };
        let combined = width < rail * 4.0;
        let search_width = width - if combined { rail } else { rail * 2.0 };
        let inline = search_width >= rail;
        let mut next = self.browse.clone();
        let subcategories_label = if next.hide_subcategories {
            "Show subcategories"
        } else {
            "Hide subcategories"
        };
        let mut submitted = inline && self.search_field(ui, search_width, idle);
        if toolbar_toggle
            && chrome_icon("folder_open", subcategories_label)
                .selected(!next.hide_subcategories)
                .enabled(idle)
                .show(ui)
                .clicked()
        {
            next.hide_subcategories = !next.hide_subcategories;
        }
        if !combined {
            let sort = chrome_icon("sort_ascending", "Sort")
                .selected(next.order != AssetOrder::ViewDefault)
                .enabled(idle)
                .show(ui);
            let _ = Menu::new(Word::plain("Sort"))
                .opened_by(&sort, Trigger::Click)
                .show(ui, |ui, _| order_menu(ui, &mut next.order));
        }
        let filters = chrome_icon("funnel", "Filters")
            .selected(
                next.filters != Filters::default()
                    || (combined && next.order != AssetOrder::ViewDefault),
            )
            .enabled(idle)
            .show(ui);
        let _ = Menu::new(Word::plain("Filters"))
            .opened_by(&filters, Trigger::Click)
            .show(ui, |ui, _| {
                if !inline {
                    submitted |= self.search_field(ui, rail * 4.0, idle);
                    Divider::horizontal().show(ui);
                }
                if has_children && !toolbar_toggle {
                    if MenuItem::new(Word::plain(subcategories_label)).show(ui).ran {
                        next.hide_subcategories = !next.hide_subcategories;
                    }
                    Divider::horizontal().show(ui);
                }
                filter_menu(ui, &mut next.filters, &self.organization.tags);
                if combined {
                    Menu::submenu_row(ui, Word::plain("Sort"), |ui, _| {
                        order_menu(ui, &mut next.order)
                    });
                }
            });
        if submitted {
            next.query.clone_from(&self.query);
        }
        if idle
            && (submitted || next != self.browse)
            && let Some(library) = &self.library
        {
            self.submit(
                Operation::Find(library.path.clone(), next),
                Word::plain("Searching…"),
            );
        }
    }

    fn search_field(&mut self, ui: &mut Ui, width: f32, enabled: bool) -> bool {
        let sizes = Env::of(ui).tokens.size;
        let rail = sizes.rail.width;
        let width = width.min(rail * 3.0);
        let compact = width < rail * 2.0;
        ui.allocate_ui_with_layout(
            craft::egui::vec2(width, sizes.control.md),
            Layout::left_to_right(Align::Center),
            |ui| {
                TextField::search(
                    Word::plain("Search by name or tag"),
                    Bind::bound(&mut self.query),
                )
                .placeholder(Word::plain(if compact { "" } else { "Search" }))
                .sizing(Sizing::FillWidth)
                .clear_button(!compact)
                .size(ControlSize::Md)
                .submits()
                .enabled(enabled)
                .show(ui)
                .submitted
            },
        )
        .inner
    }

    fn zoom_spec(&self, scale: f64) -> TileZoom {
        TileZoom::bounded(0.6 * scale, self.zoom_limit * scale, 0.25 * scale, scale)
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
                ui.horizontal(|ui| {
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
                                .selected(self.show_details)
                                .show(ui)
                                .clicked()
                            {
                                self.show_details = !self.show_details;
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
                ui.horizontal(|ui| {
                    Text::new(format!("{items} items · {selected} selected"))
                        .role(TypeRole::Caption)
                        .shade(Shade::Muted)
                        .show(ui);
                    ui.with_layout(Layout::right_to_left(craft::egui::Align::Center), |ui| {
                        self.zoom_controls(ui);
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
            && let Some(library) = &self.library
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
            self.submit(
                Operation::Add(library.path.clone(), paths, self.browse.clone()),
                Word::plain("Adding dropped files…"),
            );
        } else {
            self.failure(
                "Open a library and finish the current action before dropping files".to_owned(),
            );
        }
    }

    fn unsaved_notes_dialog(&mut self, ui: &mut Ui) {
        if !self.close_note_dialog {
            return;
        }
        let mut open = true;
        let shown = Dialog::prompt(Word::plain("Notes could not be saved"))
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain("Retry saving"), DialogRole::Accept),
                FooterButton::new(Word::plain("Discard and close"), DialogRole::Destructive),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(Word::plain(
                    "Retry saving, or copy the unsaved notes before closing.",
                ))
                .show(ui);
                if Button::new(Word::plain("Copy unsaved notes"))
                    .show(ui)
                    .clicked()
                {
                    let mut notes: Vec<_> = self.pending_notes.iter().collect();
                    notes.sort_by_key(|(key, _)| *key);
                    let text = notes
                        .into_iter()
                        .map(|((path, id), note)| {
                            format!("{} · {id}\n{}", path.display(), note.text)
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    ui.ctx().copy_text(text);
                }
            });
        if shown.output.closed.is_some() {
            self.close_note_dialog = false;
            match shown.output.picked {
                Some(0) => self.closing = true,
                Some(1) => {
                    self.pending_notes.clear();
                    self.closing = true;
                }
                _ => {}
            }
            ui.ctx().request_repaint();
        }
    }

    fn pick_relink_folder(&mut self, source: PathBuf) {
        self.pick(
            Pick::RelinkFolder(source),
            PickRequest::folder("relink-folder").title("Choose the new folder location"),
        );
    }

    fn relink_dialogs(&mut self, ui: &mut Ui) {
        if let Some(original) = &self.relink_original {
            let mut open = true;
            let idle = self.idle();
            let shown = Dialog::prompt(Word::plain("Relink folder"))
                .opened(Bind::bound(&mut open))
                .buttons([FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel)])
                .show(ui, |ui, _| {
                    Text::new(Word::plain("Which folder did you move?")).show(ui);
                    craft::egui::ScrollArea::vertical()
                        .max_height(ui.spacing().interact_size.y * 8.0)
                        .show(ui, |ui| {
                            let mut selected = None;
                            for folder in original
                                .ancestors()
                                .skip(1)
                                .filter(|path| path.is_absolute())
                            {
                                if Button::new(folder.display().to_string())
                                    .enabled(idle)
                                    .show(ui)
                                    .clicked()
                                {
                                    selected = Some(folder.to_path_buf());
                                }
                            }
                            selected
                        })
                        .inner
                });
            if let Some(source) = shown.inner.flatten() {
                self.relink_original = None;
                self.pick_relink_folder(source);
            } else if shown.output.closed.is_some() {
                self.relink_original = None;
            }
        }
        let Some(review) = &self.relink_review else {
            return;
        };
        let mut open = true;
        let idle = self.idle();
        let verified = review.plan.verified_count();
        let issues = review.plan.issues();
        let shown = Dialog::prompt(Word::plain("Review folder matches"))
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain("Choose another folder…"), DialogRole::Accept)
                    .enabled(idle),
                FooterButton::new(Word::plain("Relink verified files"), DialogRole::Alternate)
                    .enabled(idle && verified > 0),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(format!(
                    "{verified} files verified. {} need attention.",
                    issues.len()
                ))
                .show(ui);
                craft::egui::ScrollArea::vertical()
                    .max_height(ui.spacing().interact_size.y * 8.0)
                    .show(ui, |ui| {
                        for issue in issues {
                            Text::new(format!(
                                "{}: {}",
                                issue.relative_path.display(),
                                issue.reason
                            ))
                            .show(ui);
                        }
                    });
            });
        if shown.output.closed.is_some()
            && let Some(review) = self.relink_review.take()
        {
            match shown.output.picked {
                Some(0) => self.pick_relink_folder(review.source),
                Some(1) if verified > 0 => self.submit(
                    Operation::ApplyRelink(review.catalog, review.plan, self.browse.clone()),
                    Word::plain("Relinking originals…"),
                ),
                _ => {}
            }
        }
    }

    fn alert_dialog(&mut self, ui: &mut Ui) {
        let Some(title) = self.alert.as_ref().map(|alert| alert.title) else {
            return;
        };
        let message = self
            .alert
            .as_ref()
            .map(|alert| alert.message.clone())
            .unwrap_or_default();
        let mut open = true;
        let shown = Dialog::prompt(Word::plain(title))
            .opened(Bind::bound(&mut open))
            .buttons([FooterButton::new(Word::plain("OK"), DialogRole::Accept)])
            .show(ui, |ui, _| {
                Text::new(message.clone()).show(ui);
            });
        if shown.output.closed.is_some() || shown.output.picked.is_some() {
            self.alert = None;
        }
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
                    "file-workspace"
                } else if viewed.is_some() {
                    "asset-viewer"
                } else {
                    "asset-grid"
                })
                .max_rect(at(left, right)),
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(at(left, right)));
                if files {
                    self.operation_status(ui);
                    if self.sidebar_selection == SidebarSelection::Trash {
                        Frame::new()
                            .inner_margin(Margin::same(panel_padding(ui)))
                            .show(ui, |ui| self.trash_contents(ui));
                    } else if self.files.open_file.is_some() {
                        self.file_viewer_body(ui);
                    } else {
                        Frame::new()
                            .inner_margin(Margin::same(panel_padding(ui)))
                            .show(ui, |ui| self.file_browser_contents(ui));
                    }
                    return;
                }
                self.operation_status(ui);
                if let Some(at) = viewed {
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

    fn create_library_dialog(&mut self, ui: &mut Ui) {
        let visible = self.idle() && self.library_draft.is_some();
        let mut open = visible;
        let mut empty = LibraryDraft::default();
        let draft = self.library_draft.as_mut().unwrap_or(&mut empty);
        let buttons = [
            FooterButton::new(Word::plain("Create"), DialogRole::Accept)
                .enabled(!draft.name.trim().is_empty())
                .stays_open(true),
            FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
        ];
        let shown = Dialog::prompt(Word::plain("Create library"))
            .opened(Bind::bound(&mut open))
            .buttons(buttons)
            .show(ui, |ui, _| {
                let tokens = &Env::of(ui).tokens;
                let dialog_width = tokens.size.dialog.wrap.min(
                    (ui.ctx().content_rect().width() - 4.0 * tokens.space.gap.section).max(0.0),
                );
                ui.set_width(dialog_width);
                if let Some(status) = &self.status {
                    Notice::new(status.tone, status.summary.clone())
                        .lines(status.details.iter().cloned())
                        .show(ui);
                }
                Text::new(Word::plain("Library name"))
                    .role(TypeRole::BodyStrong)
                    .show(ui);
                let focus_name = !craft::ui::runtime::measure::active(ui.ctx())
                    && std::mem::take(&mut draft.focus_name);
                let entered = ui
                    .horizontal(|ui| {
                        let opener = chrome_icon_with(
                            appearance_icon(&draft.appearance),
                            "Library appearance",
                        )
                        .show(ui);
                        let mut field = TextField::new(
                            Word::plain("Library name"),
                            Bind::bound(&mut draft.name),
                        )
                        .placeholder(Word::plain("Library name"))
                        .sizing(Sizing::FillWidth)
                        .submits();
                        if focus_name {
                            field = field.request_focus(FocusRequest::Take);
                        }
                        let entered = field.show(ui).submitted;
                        let mut appearance = None;
                        let _ = Menu::new(Word::plain("Library appearance"))
                            .opened_by(&opener, Trigger::Click)
                            .show(ui, |ui, _| {
                                appearance = appearance_menu(ui, &draft.appearance)
                            });
                        if let Some(appearance) = appearance {
                            draft.appearance = appearance;
                        }
                        entered
                    })
                    .inner;
                ui.add_space(Env::of(ui).tokens.space.gap.section);
                Text::new(Word::plain("Location"))
                    .role(TypeRole::BodyStrong)
                    .show(ui);
                let change = ui
                    .horizontal(|ui| {
                        let location = match &draft.location {
                            Some(path) => Text::new(path.display().to_string()),
                            None => Text::new(Word::plain("AssetCraft libraries")),
                        };
                        let button_width = tokens.size.dialog.button;
                        let text_width =
                            (dialog_width - button_width - ui.spacing().item_spacing.x).max(0.0);
                        ui.allocate_ui_with_layout(
                            craft::egui::vec2(text_width, ui.spacing().interact_size.y),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.set_width(text_width);
                                location.elide(Elide::Middle).show(ui);
                            },
                        );
                        Button::new(Word::plain("Change…"))
                            .sizing(Sizing::FillWidth)
                            .show(ui)
                            .clicked()
                    })
                    .inner;
                ui.add_space(tokens.space.gap.section);
                Text::new(Word::plain("Library type"))
                    .role(TypeRole::BodyStrong)
                    .show(ui);
                let choices = [
                    Entry::new(LibraryKind::Linked, Word::plain("Linked")),
                    Entry::new(LibraryKind::Managed, Word::plain("Managed")),
                ];
                let _ = Segmented::new(
                    Word::plain("Library type"),
                    Bind::bound(&mut draft.kind),
                    &choices,
                )
                .sizing(Sizing::Content)
                .show(ui);
                let description = match draft.kind {
                    LibraryKind::Linked => "Keep files in their current locations.",
                    LibraryKind::Managed => "Copy files into this library.",
                };
                Text::new(Word::plain(description))
                    .shade(Shade::Muted)
                    .show(ui);
                (entered, change)
            });
        if !visible {
            return;
        }
        let (entered, change) = shown.inner.unwrap_or_default();
        if shown.output.closed.is_some() {
            self.library_draft = None;
            self.status = None;
        } else if (shown.output.picked == Some(0) || entered) && !draft.name.trim().is_empty() {
            let draft = draft.clone();
            self.submit(Operation::Create(draft), Word::plain("Creating library…"));
        } else if change {
            self.pick(
                Pick::CreateLocation,
                PickRequest::folder("create-library-location")
                    .title("Choose where to create the library"),
            );
        }
    }

    fn operation_status(&self, ui: &mut Ui) {
        if let Some(work) = self.work {
            Text::new(work).show(ui);
        }
        if self.library_draft.is_none()
            && let Some(status) = &self.status
        {
            Notice::new(status.tone, status.summary.clone())
                .lines(status.details.iter().cloned())
                .show(ui);
        }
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
            &self.collapsed_sections,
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
        let mut table = Table::new(Word::plain("Library assets"), columns)
            .tree(true)
            .select(SelectMode::Multi)
            .activate(ActivateOn::DoubleClick)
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
                                let open = source.has_children(cx.at).then(|| source.open(cx.at));
                                let row = ListRow::new(category.name.clone())
                                    .cells(cx.cells())
                                    .tooltip(category.name.clone())
                                    .icon(appearance_icon(&category.appearance))
                                    .trailing(source.count(*id).to_string());
                                return match open {
                                    Some(open) => row.group(open),
                                    None => row,
                                };
                            };
                            let Some(&at) = self.positions.get(id) else {
                                return ListRow::new("");
                            };
                            let row = &self.rows[at];
                            let name = row.asset.display_name.clone();
                            let mut item = ListRow::new(name.clone())
                                .cells(cx.cells())
                                .tooltip(name)
                                .cell(ASSET_FORMAT, row.asset.format.name().to_owned())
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
                                let path = &row.asset.path;
                                item = item.thumb(thumb_size_for_zoom(self.zoom), |cx, rect| {
                                    if !self.previews.paint(cx, rect, path, PreviewSurface::Grid) {
                                        paint_file_icon(cx, rect, path);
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
        let mut toggled = None;
        for event in shown.events {
            match event {
                CollectionEvent::Dropped { payload, .. } => {
                    dropped = payload.get::<DraggedFiles>().map(|files| files.0.clone());
                }
                CollectionEvent::Activate(entry) => activated = Some(entry),
                CollectionEvent::Open(change) => {
                    if let GridEntry::Category(id) = change.key {
                        toggled = Some((id, change.open));
                    }
                }
                _ => {}
            }
        }
        if let Some((id, open)) = toggled {
            if open {
                self.collapsed_sections.remove(&id);
            } else {
                self.collapsed_sections.insert(id);
            }
            self.refresh_grid();
            ui.ctx().request_repaint();
        } else if let Some(paths) = dropped {
            if idle && let Some(library) = &self.library {
                let path = library.path.clone();
                self.submit(
                    Operation::Add(path, paths, self.browse.clone()),
                    Word::plain("Adding dropped files…"),
                );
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

    fn empty_trash_dialog(&mut self, ui: &mut Ui) {
        if !self.empty_trash_open {
            return;
        }
        let Some(library) = &self.library else {
            self.empty_trash_open = false;
            return;
        };
        let enabled = self.can_empty_trash();
        let kind = library.library.kind;
        let message = match kind {
            LibraryKind::Linked => {
                "All asset references in Trash will be permanently removed from this library. The original files will stay where they are."
            }
            LibraryKind::Managed => {
                "The managed files in Trash will be moved to the system trash. Their entries will be removed from this library."
            }
        };
        let shown = Dialog::prompt(Word::plain("Empty Trash?"))
            .opened(Bind::bound(&mut self.empty_trash_open))
            .buttons([
                FooterButton::new(Word::plain("Empty Trash"), DialogRole::Destructive)
                    .enabled(enabled),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(Word::plain(message)).show(ui);
            });
        if shown.output.closed.is_some() && shown.output.picked == Some(0) && enabled {
            self.submit(
                Operation::EmptyTrash(library.path.clone(), kind, self.browse.clone()),
                Word::plain("Emptying trash…"),
            );
        }
    }

    fn body(&mut self, ui: &mut Ui) {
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
            empty_state(ui, "folder_open", empty, "Add files or drop them here");
            return;
        }
        let source = Assets {
            rows: &self.rows,
            positions: &self.positions,
            grid: &self.asset_grid,
            previews: &self.previews,
        };
        let justified = self.display == DisplayMode::Justified && self.zoom < self.zoom_limit;
        let fit_sections = !justified && !source.grid.groups.is_empty();
        let caption = if self.show_details {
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
        let scale = if fit_sections {
            let width = (ui.available_width() - 2.0 * (f32::from(horizontal_pad) + inset)).max(1.0);
            let style = StyleCx::of_env(ui.ctx(), &env);
            let surround = Tile::around_picture(&style, caption, self.show_details).width();
            let gap = if self.show_details {
                env.tokens.space.gap.stack
            } else {
                0.0
            };
            let thumb = env.tokens.size.thumb.card;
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
        let mut grid = TileGrid::new(Word::plain("Files"))
            .activate(ActivateOn::DoubleClick)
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
        if self.show_details {
            grid = grid.detail_line();
        }
        grid = if justified {
            grid.justified()
        } else if fit_sections {
            grid.aspect(4.0 / 3.0)
        } else {
            grid.aspect(4.0 / 3.0).fill_row()
        };
        let (section, opened, dropped) = Frame::new()
            .inner_margin(Margin::symmetric(horizontal_pad, pad))
            .show(ui, |ui| {
                let shown = grid.show_items(ui, &source, &mut |key, _| {
                    let Some(row) = source.row(key) else {
                        return Tile::new("");
                    };
                    let path = &row.asset.path;
                    let size = self.previews.dimensions(path);
                    let mut tile = Tile::new(row.asset.display_name.clone()).flat_thumbnail();
                    if self.show_details
                        && let Some(size) = size
                    {
                        tile = tile.detail(format!("{} × {} px", size.width, size.height));
                    }
                    if !row.available {
                        return tile.status(TileStatus::Offline(Some(
                            Word::plain("Original unavailable").into(),
                        )));
                    }
                    let aspect = size.map_or(ThumbAspect::SQUARE, |size| {
                        ThumbAspect::new(size.width as u16, size.height as u16)
                    });
                    let is_selected = selected.contains(key);
                    let previews = &self.previews;
                    tile.thumb(aspect, move |cx, rect| {
                        if !previews.paint(cx, rect, path, PreviewSurface::Grid) {
                            paint_file_icon(cx, rect, path);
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
                    CollectionEvent::Dropped { payload, .. } => {
                        payload.get::<DraggedFiles>().map(|files| files.0.clone())
                    }
                    _ => None,
                });
                let opened = shown
                    .response
                    .events
                    .into_iter()
                    .find_map(|event| match event {
                        CollectionEvent::Activate(key) => key.asset(),
                        _ => None,
                    });
                (section, opened, dropped)
            })
            .inner;
        if grid_zoom != shown_zoom {
            self.zoom = if grid_zoom >= self.zoom_limit * scale {
                self.zoom_limit
            } else {
                (grid_zoom / scale).max(0.6)
            };
        }
        if let Some(paths) = dropped {
            if self.idle()
                && let Some(library) = &self.library
            {
                let path = library.path.clone();
                self.submit(
                    Operation::Add(path, paths, self.browse.clone()),
                    Word::plain("Adding dropped files…"),
                );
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
            && let Some(at) = opened.and_then(|id| self.positions.get(&id).copied())
        {
            self.open_asset(at, ui.ctx());
        }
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
    let source = keyed(properties, |(name, _)| *name).with_text(|(name, _)| Cow::Borrowed(*name));
    Table::new(Word::plain("File properties"), columns)
        .header(false)
        .select(SelectMode::None)
        .natural_height(true)
        .row_height(RowHeight::Text)
        .size(ControlSize::Sm)
        .sizing(Sizing::FillWidth)
        .striped(true)
        .show_items(ui, &source, &mut |_, cx| {
            let (name, value) = &properties[cx.at];
            ListRow::new(Word::plain(name))
                .cells(cx.cells())
                .striped(cx.row.striped)
                .cell_muted(NAME)
                .tooltip(Word::plain(name))
                .cell_lines(VALUE, value.clone())
                .cell_selectable(VALUE)
        });
}

fn tile_zoom_controls(ui: &mut Ui, value: &mut f64, zoom: TileZoom) {
    let range = zoom.range();
    let _ = ControlRow::new().show(ui, |ui, _| {
        if chrome_icon("grid", "Smaller items")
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
        .size(ControlSize::Md)
        .show(ui);
        if chrome_icon("grid_small", "Larger items")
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

    fn logic(&mut self, _ctx: &Context) {
        self.receive_work();
        if let Some(message) = self.viewer.receive() {
            self.announcement = Some(message.english.to_owned());
        }
    }

    fn tick(&mut self, now: Instant) -> Option<Instant> {
        if !self.idle() || self.close_note_dialog {
            return None;
        }
        let (key, note) = self.pending_notes.iter().min_by_key(|(_, note)| note.due)?;
        let due = if self.closing { now } else { note.due };
        if due <= now {
            let operation = Operation::SaveNote(key.0.clone(), key.1, note.text.clone());
            self.submit(operation, Word::plain("Saving notes…"));
            None
        } else {
            Some(due)
        }
    }

    fn close_requested(&mut self) -> CloseDecision {
        if self.viewer.saving_comment() {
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
        let opened = !self.browsing_files && self.library.is_some();
        let file_viewing = self.browsing_files && self.files.open_file.is_some();
        let viewing = file_viewing || (opened && self.viewed_position().is_some());
        let width = ui.ctx().content_rect().width()
            - sidebar_width(ui, self.navigation_hidden)
            - sidebar_width(ui, self.inspector_hidden);
        let next_zoom_limit = f64::from(width / Env::of(ui).tokens.size.thumb.card).max(5.0);
        self.zoom = if self.zoom >= self.zoom_limit {
            next_zoom_limit
        } else {
            self.zoom.min(next_zoom_limit)
        };
        self.zoom_limit = next_zoom_limit;
        let mut shell = AppShell::new(WindowKey::main()).title_bar(|ui, _, app: &mut Self| {
            let output = TitleBar::new()
                .show(ui, |ui, _| app.workspace_header(ui))
                .output;
            if output.close_requested {
                ui.ctx().send_viewport_cmd(ViewportCommand::Close);
            }
        });
        if viewing {
            shell = shell.status(true, |ui, _, app| app.viewer_status(ui));
        } else if opened {
            shell = shell.status(true, |ui, _, app| app.status_strip(ui));
        } else if self.browsing_files && self.sidebar_selection != SidebarSelection::Trash {
            shell = shell.status(true, |ui, _, app| app.file_status_strip(ui));
        }
        shell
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
        self.file_name_dialog(ui);
        self.empty_system_trash_dialog(ui);
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        self.restore_trash_dialog(ui);
        #[cfg(target_os = "macos")]
        self.trash_access_intro(ui);
        self.create_library_dialog(ui);
        self.alert_dialog(ui);
        self.category_delete_dialog(ui);
        self.library_delete_dialog(ui);
        self.library_conversion_dialog(ui);
        self.empty_trash_dialog(ui);
        let relink_open = self.relink_original.is_some() || self.relink_review.is_some();
        self.relink_dialogs(ui);
        let tag_manager_open = self.tag_draft.is_some();
        self.manage_tags_dialog(ui);
        self.add_tags_dialog(ui);
        self.unsaved_notes_dialog(ui);
        if self.closing && self.pending_notes.is_empty() && !self.viewer.saving_comment() {
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        } else if self.closing && self.idle() {
            ui.ctx().request_repaint();
        }
        self.panels
            .pump_with(&mut self.dialogs, None::<&eframe::Frame>);
        self.paint_drag_preview(ui);
        self.receive_pick(ui.ctx());
        self.dialogs.run(ui);
        if viewing
            && !tag_manager_open
            && !relink_open
            && !self.close_note_dialog
            && let Some(action) = self.viewer.keyboard(ui)
        {
            if self.browsing_files {
                self.file_viewer_action(action);
            } else {
                self.viewer_action(action, ui.ctx());
            }
        }
        if let Some(message) = self.announcement.take() {
            announce(ui.ctx(), message, Politeness::Polite);
        }
    }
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
    let catalog = std::env::args_os().nth(1).map(PathBuf::from);
    run(spec, move |ctx| {
        let mut desktop = Desktop::new(ctx);
        if let Some(catalog) = catalog {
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
