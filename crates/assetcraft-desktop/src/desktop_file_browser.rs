use super::{
    Desktop, DisplayMode, DraggedAssets, DraggedFiles, Operation, SidebarSelection, chrome_icon,
    file_size, format_local_date, panel_padding, property_table,
};
use crate::desktop_files::{self, Directory, Edit as FileEdit, FileEntry};
use crate::desktop_recents;
use crate::desktop_thumbnails::{
    PreviewSurface, SelectionPreview, paint_file_icon, paint_folder_tile, paint_selection_ring,
};
use crate::desktop_trash::TrashListing;
use crate::desktop_viewer::ViewerAction;
use craft::behavior::{ColumnKey, ColumnWidth, IconId, keyed, selection::Selection};
use craft::egui::{Align, Key, Layout, Modifiers, Rect, Sense, Ui, UiBuilder, Vec2};
use craft::i18n::Word;
use craft::theme::variant::Tone;
use craft::theme::{ControlSize, TypeRole};
use craft::ui::buttons::{Button, PopupMark};
use craft::ui::contract::{
    ActivateOn, Bind, CollectionEvent, ColumnEvent, ColumnLayout, ColumnSort, ColumnSpec, DropAt,
    DropKind, DropPlace, Props, SelectMode, Show, ShowCollection, ShowContainer, Sizing, Trigger,
};
use craft::ui::dialog::Dialog;
use craft::ui::display::{Divider, Elide, Shade, Text};
use craft::ui::list::{List, ListRow, ThumbAspect};
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::notices::Notice;
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::access::PopupKind;
use craft::ui::runtime::env::Env;
use craft::ui::runtime::focus::FocusRequest;
use craft::ui::sections::{DialogRole, FooterButton, Section};
use craft::ui::table::Table;
use craft::ui::text::TextField;
use craft::ui::tile_grid::{CaptionPlace, GridZoom, Tile, TileGrid};
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::{cell::RefCell, rc::Rc};

const NAME: ColumnKey = ColumnKey::new("file-name");
const SIZE: ColumnKey = ColumnKey::new("file-size");
const MODIFIED: ColumnKey = ColumnKey::new("file-modified");

enum FileMenuAction {
    NewFolder,
    Open(usize),
    PinFolder(PathBuf),
    Extract(PathBuf),
    OpenExternal(PathBuf),
    Rename(PathBuf, String),
    SelectAll,
    Clipboard(Vec<PathBuf>, bool),
    PasteInto(PathBuf),
    Undo,
    Redo,
    Trash(Vec<PathBuf>),
    ToggleHidden,
    AddToLibrary(Vec<PathBuf>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FileMenuTarget {
    Entry(usize),
    Background,
}

struct VisibleOrder {
    filter: String,
    hidden: bool,
    sort: Option<ColumnSort>,
    entries: Rc<[usize]>,
    files: Rc<[usize]>,
}

pub(super) struct FileBrowser {
    pub(super) trash_listing: Option<std::io::Result<TrashListing>>,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    empty_trash_open: bool,
    trash_selection: Selection<usize>,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    trash_restore_draft: Option<crate::desktop_trash::RestoreItem>,
    #[cfg(target_os = "macos")]
    pub(super) trash_access_intro_open: bool,
    pub(super) directory: Option<Directory>,
    pub(super) directory_address: String,
    pub(super) editing_directory_address: bool,
    pub(super) focus_directory_address: bool,
    pub(super) file_filter_open: bool,
    pub(super) focus_file_filter: bool,
    pub(super) directory_history: Vec<PathBuf>,
    pub(super) directory_position: usize,
    pub(super) file_selection: Selection<usize>,
    show_hidden_files: bool,
    pub(super) show_file_labels: bool,
    file_places: Vec<(&'static str, &'static str, PathBuf)>,
    file_volumes: Vec<(&'static str, &'static str, PathBuf)>,
    pinned_folders: Vec<PathBuf>,
    pub(super) file_filter: String,
    file_sort: Option<ColumnSort>,
    visible_order: RefCell<Option<VisibleOrder>>,
    file_columns: ColumnLayout,
    pub(super) open_file: Option<usize>,
    file_name_draft: Option<(Option<PathBuf>, String)>,
    context_menu: Option<FileMenuTarget>,
}

impl FileBrowser {
    pub(super) fn new() -> Self {
        Self {
            trash_listing: None,
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            empty_trash_open: false,
            trash_selection: Selection::default(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            trash_restore_draft: None,
            #[cfg(target_os = "macos")]
            trash_access_intro_open: !desktop_recents::trash_access_intro_seen(),
            directory: None,
            directory_address: String::new(),
            editing_directory_address: false,
            focus_directory_address: false,
            file_filter_open: false,
            focus_file_filter: false,
            directory_history: Vec::new(),
            directory_position: 0,
            file_selection: Selection::default(),
            show_hidden_files: false,
            show_file_labels: true,
            file_places: desktop_files::places(),
            file_volumes: desktop_files::volumes(),
            pinned_folders: desktop_recents::pinned_folders(),
            file_filter: String::new(),
            file_sort: Some(ColumnSort::ascending(NAME)),
            visible_order: RefCell::new(None),
            file_columns: ColumnLayout::default(),
            open_file: None,
            file_name_draft: None,
            context_menu: None,
        }
    }
    pub(super) fn clear_context_menu(&mut self) {
        self.context_menu = None;
    }

    pub(super) fn modal_open(&self) -> bool {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        if self.empty_trash_open || self.trash_restore_draft.is_some() {
            return true;
        }
        #[cfg(target_os = "macos")]
        if self.trash_access_intro_open {
            return true;
        }
        self.file_name_draft.is_some()
    }

    pub(super) fn replace_directory(&mut self, directory: Directory) {
        let open_path = self.open_file.and_then(|index| {
            self.directory
                .as_ref()?
                .entries
                .get(index)
                .map(|entry| entry.path.clone())
        });
        self.open_file = open_path.and_then(|path| {
            directory
                .entries
                .iter()
                .position(|entry| !entry.directory && entry.path == path)
        });
        self.directory = Some(directory);
        self.visible_order.get_mut().take();
    }

    pub(super) fn select_revealed_file(&mut self, name: Option<&std::ffi::OsStr>) {
        self.file_selection = Selection::default();
        if let Some(name) = name {
            self.file_filter.clear();
            if let Some(directory) = &self.directory
                && let Some(index) = directory
                    .entries
                    .iter()
                    .position(|entry| entry.path.file_name() == Some(name))
            {
                if !Desktop::visible_file(&directory.entries[index], self.show_hidden_files, "") {
                    self.show_hidden_files = true;
                }
                self.file_selection = Selection::single(index);
            }
        }
    }

    pub(super) fn replace_trash_listing(&mut self, listing: std::io::Result<TrashListing>) {
        self.trash_listing = Some(listing);
        self.trash_selection = Selection::default();
    }
}

impl Desktop {
    pub(super) fn read_directory(&mut self, path: PathBuf, history: Option<usize>) {
        self.files.context_menu = None;
        self.submit(
            Operation::ReadDirectory(path, history, None),
            Word::plain("Reading folder…"),
        );
    }

    pub(super) fn show_file_browser(&mut self) {
        self.viewer.close();
        self.browsing_files = true;
        self.files.context_menu = None;
        self.status = None;
        self.sidebar_selection = self
            .files
            .directory
            .as_ref()
            .map_or(SidebarSelection::None, |dir| {
                SidebarSelection::Location(dir.path.clone())
            });
        if self.files.directory.is_none() {
            self.read_directory(desktop_files::home(), None);
        }
    }

    pub(super) fn browse_directory(&mut self, path: PathBuf) {
        if self.browsing_files
            && self.sidebar_selection == SidebarSelection::Location(path.clone())
            && self
                .files
                .directory
                .as_ref()
                .is_some_and(|directory| directory.path == path)
        {
            self.close_file_viewer();
            return;
        }
        self.browse_directory_with_selection(path, None);
    }

    pub(super) fn reveal_file(&mut self, path: PathBuf) {
        if let (Some(folder), Some(name)) = (path.parent(), path.file_name()) {
            self.browse_directory_with_selection(folder.to_path_buf(), Some(name.to_os_string()));
        }
    }

    fn browse_directory_with_selection(&mut self, path: PathBuf, name: Option<std::ffi::OsString>) {
        self.viewer.close();
        self.browsing_files = true;
        self.files.context_menu = None;
        self.status = None;
        self.sidebar_selection = SidebarSelection::Location(path.clone());
        self.submit(
            Operation::ReadDirectory(path, None, name),
            Word::plain("Reading folder…"),
        );
    }

    pub(super) fn close_file_viewer(&mut self) {
        if self.files.open_file.take().is_some() {
            self.viewer.close();
            self.quick_preview_hold_started = None;
            self.restore_grid_focus = true;
            self.announcement = Some(Word::plain("Files").english.to_owned());
        }
    }

    fn open_browser_file(&mut self, index: usize) {
        if let Some(entry) = self
            .files
            .directory
            .as_ref()
            .and_then(|directory| directory.entries.get(index))
            && entry.stat.is_some()
        {
            self.submit(
                Operation::InspectFile(entry.path.clone(), index),
                Word::plain("Opening preview…"),
            );
        }
    }

    pub(super) fn file_viewer_action(&mut self, action: ViewerAction) {
        let Some(index) = self.files.open_file else {
            return;
        };
        let visible = self.visible_indices(true);
        let Some(position) = visible.iter().position(|&at| at == index) else {
            return;
        };
        let target = match action {
            ViewerAction::Back => {
                self.close_file_viewer();
                return;
            }
            ViewerAction::OpenExternal => {
                if self.file_manager_idle()
                    && let Some(path) = self.viewer.path()
                {
                    self.submit(
                        Operation::OpenFile(path.to_path_buf()),
                        Word::plain("Opening file…"),
                    );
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
                crate::desktop_recents::set_subtitle_preferences(prefs);
                self.viewer.set_subtitle_preferences(prefs);
                return;
            }
            ViewerAction::Previous => position
                .checked_sub(1)
                .and_then(|at| visible.get(at))
                .copied(),
            ViewerAction::Next => visible.get(position + 1).copied(),
            _ => None,
        };
        if self.file_manager_idle()
            && let Some(target) = target
        {
            self.open_browser_file(target);
        }
    }

    pub(super) fn file_viewer_header(&mut self, ui: &mut Ui) -> Option<ViewerAction> {
        let (name, position, count) = self.file_viewer_position()?;
        self.viewer.header(ui, &name, position, count, false)
    }

    pub(super) fn file_viewer_body(&mut self, ui: &mut Ui) {
        let Some((name, _, _)) = self.file_viewer_position() else {
            return;
        };
        if let Some(action) = self.viewer.body(ui, &name, false) {
            self.file_viewer_action(action);
        }
    }

    fn file_viewer_position(&self) -> Option<(String, usize, usize)> {
        let index = self.files.open_file?;
        let entry = self.files.directory.as_ref()?.entries.get(index)?;
        let visible = self.visible_indices(true);
        let position = visible.iter().position(|&at| at == index)?;
        Some((entry.name.clone(), position, visible.len()))
    }

    fn visible_indices(&self, files_only: bool) -> Rc<[usize]> {
        let Some(directory) = &self.files.directory else {
            return Rc::from([]);
        };
        let mut cache = self.files.visible_order.borrow_mut();
        if let Some(order) = cache.as_ref().filter(|order| {
            order.filter == self.files.file_filter
                && order.hidden == self.files.show_hidden_files
                && order.sort == self.files.file_sort
        }) {
            return if files_only {
                order.files.clone()
            } else {
                order.entries.clone()
            };
        }
        let filter = self.files.file_filter.to_lowercase();
        let mut visible: Vec<usize> = directory
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| Self::visible_file(entry, self.files.show_hidden_files, &filter))
            .map(|(index, _)| index)
            .collect();
        sort_files(
            &mut visible,
            &directory.entries,
            self.files.file_sort.as_ref(),
        );
        let files: Rc<[usize]> = visible
            .iter()
            .copied()
            .filter(|&index| directory.entries[index].stat.is_some())
            .collect();
        let entries: Rc<[usize]> = visible.into();
        let shown = if files_only {
            files.clone()
        } else {
            entries.clone()
        };
        *cache = Some(VisibleOrder {
            filter: self.files.file_filter.clone(),
            hidden: self.files.show_hidden_files,
            sort: self.files.file_sort.clone(),
            entries,
            files,
        });
        shown
    }

    fn visible_file(entry: &FileEntry, show_hidden: bool, filter: &str) -> bool {
        (show_hidden || !entry.name.starts_with('.'))
            && (filter.is_empty() || entry.name.to_lowercase().contains(filter))
    }

    pub(super) fn resource_list(&mut self, ui: &mut Ui) {
        let mut places: Vec<_> = self
            .files
            .file_places
            .iter()
            .map(|(name, icon, path)| (Cow::Borrowed(*name), *icon, path.clone()))
            .collect();
        places.extend(
            self.files
                .pinned_folders
                .iter()
                .filter(|path| {
                    !self
                        .files
                        .file_places
                        .iter()
                        .any(|(_, _, place)| place == *path)
                })
                .map(|path| {
                    let name = path
                        .file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy();
                    (name, "pin", path.clone())
                }),
        );
        let volumes: Vec<_> = self
            .files
            .file_volumes
            .iter()
            .map(|(name, icon, path)| (Cow::Borrowed(*name), *icon, path.clone()))
            .collect();
        let mut destination = None;
        let mut unpin = None;
        let mut exported_drop = None;
        let _ = Section::new(Word::plain("Places"))
            .id_salt("sidebar-places")
            .quiet_header()
            .show(ui, |ui, _| {
                let outcome = self.location_rows(ui, "Places", &places);
                destination = outcome.destination;
                unpin = outcome.unpin;
                exported_drop = outcome.exported_drop;
            });
        let _ = Section::new(Word::plain("File system"))
            .id_salt("sidebar-file-system")
            .show(ui, |ui, _| {
                let outcome = self.location_rows(ui, "File system", &volumes);
                destination = destination.take().or(outcome.destination);
                exported_drop = exported_drop.take().or(outcome.exported_drop);
                let source = keyed(&[()], |()| ());
                let selected = if self.sidebar_selection == SidebarSelection::Trash {
                    Selection::single(())
                } else {
                    Selection::default()
                };
                let trash = List::new(Word::plain("System Trash"))
                    .select(SelectMode::Single)
                    .activate(ActivateOn::Click)
                    .selection(Bind::given(selected))
                    .sizing(Sizing::FillWidth)
                    .natural_height(true)
                    .show_items(ui, &source, &mut |_, _| {
                        ListRow::new(Word::plain("System Trash"))
                            .icon(IconSpec::svg(IconId::new("trash")))
                    });
                if trash
                    .events
                    .into_iter()
                    .any(|event| matches!(event, CollectionEvent::Activate(())))
                {
                    self.open_system_trash();
                }
            });
        if self.file_manager_idle() {
            if let Some((target_dir, asset_ids)) = exported_drop
                && let Some(library) = &self.library
            {
                self.submit(
                    Operation::ExportAssetsToFolder(
                        library.path.clone(),
                        library.library.kind,
                        asset_ids,
                        target_dir,
                    ),
                    Word::plain("Copying assets to folder…"),
                );
            } else if let Some(path) = unpin {
                self.set_folder_pin(path, false);
            } else if let Some(path) = destination {
                self.browse_directory(path);
            }
        }
    }

    fn open_system_trash(&mut self) {
        if self.browsing_files
            && self.sidebar_selection == SidebarSelection::Trash
            && self.files.trash_listing.is_some()
        {
            self.close_file_viewer();
            return;
        }
        self.refresh_system_trash();
    }

    fn refresh_system_trash(&mut self) {
        if self.file_manager_idle() {
            self.close_file_viewer();
            self.viewer.close();
            self.browsing_files = true;
            self.files.context_menu = None;
            self.sidebar_selection = SidebarSelection::Trash;
            self.submit(Operation::ReadTrash, Word::plain("Reading system Trash…"));
        }
    }

    fn trash_location(&mut self, ui: &mut Ui) {
        if chrome_icon("chevron_left", "Back to files")
            .enabled(self.file_manager_idle())
            .show(ui)
            .clicked()
        {
            if let Some(directory) = &self.files.directory {
                self.browse_directory(directory.path.clone());
            } else {
                self.show_file_browser();
            }
        }
        Text::new(Word::plain("System Trash"))
            .role(TypeRole::BodyStrong)
            .show(ui);
    }

    fn trash_actions(&mut self, ui: &mut Ui) {
        if chrome_icon("refresh", "Refresh system Trash")
            .enabled(self.file_manager_idle())
            .show(ui)
            .clicked()
        {
            self.refresh_system_trash();
        }
        self.file_labels_button(ui);
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        if Button::new(Word::plain("Empty Trash…"))
            .icon(IconSpec::svg(IconId::new("trash")))
            .enabled(self.can_empty_system_trash())
            .show(ui)
            .clicked()
        {
            self.files.empty_trash_open = true;
        }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            let item = self.files.trash_selection.items.first().and_then(|index| {
                self.files
                    .trash_listing
                    .as_ref()?
                    .as_ref()
                    .ok()?
                    .entries
                    .get(*index)?
                    .restore
                    .as_ref()
            });
            if Button::new(Word::plain("Restore…"))
                .enabled(self.file_manager_idle() && item.is_some())
                .show(ui)
                .clicked()
            {
                self.files.trash_restore_draft = item.cloned();
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn can_empty_system_trash(&self) -> bool {
        self.file_manager_idle()
            && self.browsing_files
            && self.sidebar_selection == SidebarSelection::Trash
            && matches!(&self.files.trash_listing, Some(Ok(listing)) if listing.pending_cleanup || !listing.entries.is_empty())
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub(super) fn empty_system_trash_dialog(&mut self, ui: &mut Ui) {
        if !self.files.empty_trash_open {
            return;
        }
        let enabled = self.can_empty_system_trash();
        let shown = Dialog::prompt(Word::plain("Empty system Trash?"))
            .opened(Bind::bound(&mut self.files.empty_trash_open))
            .close_on_enter(false)
            .buttons([
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
                FooterButton::new(Word::plain("Empty Trash"), DialogRole::Destructive)
                    .enabled(enabled),
            ])
            .show(ui, |ui, _| {
                Text::new(Word::plain(
                    "This permanently deletes all items in the system Trash across connected drives.",
                )).show(ui);
            });
        if shown.output.picked == Some(1) && enabled {
            self.files.empty_trash_open = false;
            self.submit(
                Operation::EmptySystemTrash,
                Word::plain("Emptying system Trash…"),
            );
        }
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub(super) fn restore_trash_dialog(&mut self, ui: &mut Ui) {
        let Some(item) = &self.files.trash_restore_draft else {
            return;
        };
        let mut open = true;
        let shown = Dialog::prompt(Word::plain("Restore to original location"))
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain("Restore"), DialogRole::Accept)
                    .enabled(self.file_manager_idle()),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(item.destination.display().to_string()).show(ui);
            });
        if shown.output.picked == Some(0) && self.file_manager_idle() {
            if let Some(item) = self.files.trash_restore_draft.take() {
                self.submit(
                    Operation::RestoreTrash(item),
                    Word::plain("Restoring item…"),
                );
            }
        } else if shown.output.closed.is_some() {
            self.files.trash_restore_draft = None;
        }
    }

    pub(super) fn trash_contents(&mut self, ui: &mut Ui) {
        let Some(result) = &self.files.trash_listing else {
            return;
        };
        let listing = match result {
            Ok(listing) => listing,
            Err(error) => {
                Notice::new(Tone::Bad, Word::plain("Could not read the system Trash"))
                    .lines([error.to_string()])
                    .show(ui);
                return;
            }
        };
        if !listing.warnings.is_empty() {
            Notice::new(
                Tone::Warn,
                Word::plain("Some Trash folders could not be read"),
            )
            .lines(listing.warnings.iter().cloned())
            .show(ui);
            #[cfg(target_os = "macos")]
            Text::new(Word::plain(
                "Check Full Disk Access in System Settings > Privacy & Security, then refresh.",
            ))
            .show(ui);
        } else if listing.entries.is_empty() {
            Text::new(Word::plain("System Trash is empty")).show(ui);
        }
        let entries: Vec<_> = listing
            .entries
            .iter()
            .map(|entry| FileEntry {
                path: entry
                    .file
                    .as_ref()
                    .map_or_else(|| PathBuf::from(&entry.name), |(path, _)| path.clone()),
                name: entry.name.clone(),
                directory: entry.directory,
                stat: entry.file.as_ref().map(|(_, stat)| *stat),
                created: None,
            })
            .collect();
        if entries.is_empty() {
            return;
        }
        let mut indices: Vec<_> = (0..entries.len()).collect();
        sort_files(&mut indices, &entries, self.files.file_sort.as_ref());
        let visible: Vec<_> = indices
            .into_iter()
            .map(|index| (index, &entries[index]))
            .collect();
        let idle = self.file_manager_idle();
        let zoom_spec = self.zoom_spec(1.0);
        ui.push_id("trash-file-collection", |ui| {
            FileCollectionRender {
                select: SelectMode::Single,
                selection: &mut self.files.trash_selection,
                columns: &mut self.files.file_columns,
                sort: &mut self.files.file_sort,
                previews: &self.previews,
                display: self.display,
                show_labels: self.files.show_file_labels,
                zoom: &mut self.zoom,
                zoom_spec,
                idle,
                space_preview: false,
                restore_focus: false,
                drag_source: None,
            }
            .show(ui, &entries, &visible);
        });
    }

    #[cfg(target_os = "macos")]
    pub(super) fn trash_access_intro(&mut self, ui: &mut Ui) {
        if !self.files.trash_access_intro_open {
            return;
        }
        let shown = Dialog::prompt(Word::plain("Full Disk Access"))
            .opened(Bind::bound(&mut self.files.trash_access_intro_open))
            .buttons([
                FooterButton::new(Word::plain("Open System Settings"), DialogRole::Accept),
                FooterButton::new(Word::plain("Later"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                Text::new(Word::plain("To view the system Trash in AssetCraft, enable AssetCraft under Privacy & Security > Full Disk Access in System Settings.")).show(ui);
            });
        if shown.output.picked == Some(0)
            && let Err(error) = craft::platform::open::open_external(
                "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles",
            )
        {
            self.failure(error);
        }
        if shown.output.closed.is_some() {
            self.files.trash_access_intro_open = false;
            if let Err(error) = desktop_recents::dismiss_trash_access_intro() {
                self.failure(error.to_string());
            }
        }
    }

    fn location_rows(
        &self,
        ui: &mut Ui,
        title: &'static str,
        items: &[(Cow<'_, str>, &'static str, PathBuf)],
    ) -> LocationRowOutcome {
        let source = keyed(items, |(_, _, path)| path.clone())
            .with_text(|(name, _, _)| Cow::Borrowed(name.as_ref()));
        let selection = match &self.sidebar_selection {
            SidebarSelection::Location(path) if items.iter().any(|(_, _, item)| item == path) => {
                Selection::single(path.clone())
            }
            _ => Selection::default(),
        };
        let can_export_assets = self.library.is_some();
        let rows = List::new(Word::plain(title))
            .select(SelectMode::Single)
            .activate(ActivateOn::Click)
            .selection(Bind::given(selection))
            .takes_drop(DropKind::new::<DraggedAssets>(
                DropPlace::Onto,
                move |_, _| can_export_assets,
            ))
            .sizing(Sizing::FillWidth)
            .natural_height(true)
            .show_items(ui, &source, &mut |_, cx| {
                let (name, icon, path) = &items[cx.at];
                ListRow::new(name.clone().into_owned())
                    .icon(IconSpec::svg(IconId::new(icon)))
                    .tooltip(path.display().to_string())
            });
        let mut unpin = None;
        if let Some(request) = rows.menu
            && items
                .iter()
                .any(|(_, icon, path)| *icon == "pin" && *path == request.key)
        {
            let _ =
                Menu::context(Word::plain("Pinned folder"), &rows.response).show(ui, |ui, _| {
                    if MenuItem::new(Word::plain("Unpin folder"))
                        .icon(IconSpec::svg(IconId::new("pin")))
                        .enabled(self.file_manager_idle())
                        .show(ui)
                        .ran
                    {
                        unpin = Some(request.key.clone());
                    }
                });
        }
        let mut destination = None;
        let mut exported_drop = None;
        for event in rows.events {
            match event {
                CollectionEvent::Activate(path) => destination = Some(path),
                CollectionEvent::Dropped {
                    at: DropAt::Onto(target_dir),
                    payload,
                    ..
                } => {
                    if let Some(assets) = payload.get::<DraggedAssets>()
                        && !assets.0.is_empty()
                    {
                        exported_drop = Some((target_dir, assets.0.clone()));
                    }
                }
                _ => {}
            }
        }
        LocationRowOutcome {
            destination,
            unpin,
            exported_drop,
        }
    }

    fn set_folder_pin(&mut self, path: PathBuf, pinned: bool) {
        match desktop_recents::set_folder_pin(path, pinned) {
            Ok(folders) => {
                self.files.pinned_folders = folders;
                let message = if pinned {
                    "Folder pinned"
                } else {
                    "Folder unpinned"
                };
                self.announcement = Some(message.to_owned());
            }
            Err(error) => self.set_status(
                Tone::Warn,
                "Could not save pinned folders".to_owned(),
                vec![error.to_string()],
            ),
        }
    }

    pub(super) fn file_information(&mut self, ui: &mut Ui) {
        if let Some(transfer) = &self.file_transfer {
            Text::new(self.work.unwrap_or(Word::plain("Transfer")))
                .role(TypeRole::BodyStrong)
                .show(ui);
            let preview = std::array::from_fn(|i| match transfer.preview.get(i) {
                Some((_, true)) => SelectionPreview::Folder,
                Some((path, false)) => SelectionPreview::File(path),
                None => SelectionPreview::Unavailable,
            });
            self.inspector_preview(ui, preview, transfer.count);
            return;
        }
        let items = &self.files.file_selection.items;
        if items.len() != 1 {
            Text::new(Word::plain("Inspector"))
                .role(TypeRole::BodyStrong)
                .show(ui);
            if items.is_empty() {
                Text::new(Word::plain("No selection"))
                    .shade(Shade::Muted)
                    .show(ui);
                return;
            }
            let Some(directory) = &self.files.directory else {
                return;
            };
            let selected: Vec<&FileEntry> = items
                .iter()
                .filter_map(|index| directory.entries.get(*index))
                .collect();
            if selected.is_empty() {
                Text::new(Word::plain("No selection"))
                    .shade(Shade::Muted)
                    .show(ui);
                return;
            }
            let folder_count = selected.iter().filter(|entry| entry.directory).count();
            let file_count = selected.len() - folder_count;
            let total_size: u64 = selected
                .iter()
                .filter_map(|entry| entry.stat.map(|stat| stat.len))
                .sum();
            let regular_files: Vec<PathBuf> = selected
                .iter()
                .filter(|entry| !entry.directory && entry.stat.is_some())
                .map(|entry| entry.path.clone())
                .collect();
            let all_paths: Vec<PathBuf> = selected.iter().map(|entry| entry.path.clone()).collect();
            let gap = Env::of(ui).tokens.space.gap;
            ui.add_space(gap.row);
            Text::new(format!("{} items selected", selected.len()))
                .role(TypeRole::BodyStrong)
                .show(ui);
            let preview = std::array::from_fn(|i| match selected.get(i) {
                Some(entry) if entry.directory => SelectionPreview::Folder,
                Some(entry) => {
                    self.previews.observe(&entry.path, entry.stat, None);
                    SelectionPreview::File(&entry.path)
                }
                None => SelectionPreview::Unavailable,
            });
            self.inspector_preview(ui, preview, selected.len());
            let mut properties: Vec<(&'static str, String)> = Vec::new();
            let breakdown = match (file_count, folder_count) {
                (f, 0) => format!("{f} {}", if f == 1 { "file" } else { "files" }),
                (0, d) => format!("{d} {}", if d == 1 { "folder" } else { "folders" }),
                (f, d) => format!(
                    "{f} {}, {d} {}",
                    if f == 1 { "file" } else { "files" },
                    if d == 1 { "folder" } else { "folders" }
                ),
            };
            properties.push(("Selection", breakdown));
            if file_count > 0 {
                properties.push(("Total size", file_size(total_size)));
            }
            property_table(ui, "Properties", &properties);
            let mut import = false;
            let mut trash = false;
            if self.library.is_some() && !regular_files.is_empty() {
                ui.add_space(gap.section);
                let label = if regular_files.len() == 1 {
                    "Add file to active library".to_owned()
                } else {
                    format!("Add {} files to active library", regular_files.len())
                };
                if Button::new(label)
                    .icon(IconSpec::svg(IconId::new("bookmark")))
                    .size(ControlSize::Sm)
                    .enabled(self.can_import())
                    .show(ui)
                    .clicked()
                {
                    import = true;
                }
            }
            ui.add_space(gap.row);
            if Button::new(format!("Move {} items to system trash", all_paths.len()))
                .icon(IconSpec::svg(IconId::new("trash")))
                .size(ControlSize::Sm)
                .enabled(self.file_manager_idle())
                .show(ui)
                .clicked()
            {
                trash = true;
            }
            if import {
                self.import_files(regular_files);
            } else if trash {
                self.trash_paths(all_paths);
            }
            return;
        }
        let index = items[0];
        let Some(entry) = self
            .files
            .directory
            .as_ref()
            .and_then(|directory| directory.entries.get(index))
        else {
            return;
        };
        let name = entry.name.clone();
        let path = entry.path.clone();
        let directory = entry.directory;
        let stat = entry.stat;
        let created = entry.created;
        let gap = Env::of(ui).tokens.space.gap;
        if let Some(stat) = stat {
            self.previews.observe(&path, Some(stat), None);
            self.inspector_preview(
                ui,
                [
                    SelectionPreview::File(&path),
                    SelectionPreview::Unavailable,
                    SelectionPreview::Unavailable,
                ],
                1,
            );
        }
        ui.add_space(gap.row);
        Text::new(name)
            .role(TypeRole::BodyStrong)
            .elide(Elide::Middle)
            .show(ui);

        let viewing = self.files.open_file == Some(index);
        let mut open_preview = false;
        let mut open_folder = false;
        if directory {
            if Button::new(Word::plain("Open folder"))
                .size(ControlSize::Sm)
                .enabled(self.file_manager_idle())
                .show(ui)
                .clicked()
            {
                open_folder = true;
            }
        } else if stat.is_some() && !viewing {
            if Button::new(Word::plain("Open preview"))
                .size(ControlSize::Sm)
                .enabled(self.file_manager_idle())
                .show(ui)
                .clicked()
            {
                open_preview = true;
            }
        } else if stat.is_none() {
            Text::new(Word::plain("Original unavailable"))
                .tone(Tone::Warn)
                .show(ui);
        }

        let mut properties: Vec<(&'static str, String)> = Vec::new();
        if directory {
            properties.push(("Kind", "Folder".to_owned()));
        } else if let Some(extension) = path.extension().and_then(|extension| extension.to_str()) {
            properties.push(("Format", extension.to_ascii_uppercase()));
        } else {
            properties.push(("Format", "Unknown".to_owned()));
        }
        if let Some(size) = self.previews.dimensions(&path) {
            properties.push(("Dimensions", format!("{} × {} px", size.width, size.height)));
        }
        properties.extend(self.previews.properties(&path));
        if let Some(stat) = stat {
            properties.push(("File size", file_size(stat.len)));
            if let Some(created) = created {
                properties.push(("File created", format_local_date(created.into())));
            }
            if let Some(modified) = stat.modified {
                properties.push(("File modified", format_local_date(modified.into())));
            }
        }
        properties.push(("Location", path.display().to_string()));
        property_table(ui, "Properties", &properties);

        if !directory && stat.is_some() {
            ui.add_space(gap.section);
            if Button::new(Word::plain("Open with default app"))
                .icon(IconSpec::svg(IconId::new("folder_open")))
                .size(ControlSize::Sm)
                .enabled(self.file_manager_idle())
                .show(ui)
                .clicked()
            {
                self.submit(
                    Operation::OpenFile(path.clone()),
                    Word::plain("Opening file…"),
                );
            }
        }

        if open_folder {
            self.read_directory(path, None);
        } else if open_preview {
            self.open_browser_file(index);
        }
    }

    fn edit_disk(&mut self, edit: FileEdit) {
        if let Some(directory) = &self.files.directory {
            let folder = directory.path.clone();
            self.edit_folder(folder, edit);
        }
    }

    fn edit_folder(&mut self, folder: PathBuf, edit: FileEdit) {
        if self.file_manager_idle() {
            self.submit(
                Operation::EditDisk(folder, edit),
                Word::plain("Updating folder…"),
            );
        }
    }

    fn edit_folder_batch(
        &mut self,
        target: PathBuf,
        edits: Vec<FileEdit>,
        progress: Word,
        summary: &'static str,
    ) {
        if edits.is_empty() || !self.file_manager_idle() {
            return;
        }
        let current = self
            .files
            .directory
            .as_ref()
            .map_or_else(|| target.clone(), |directory| directory.path.clone());
        self.submit(
            Operation::BatchDiskEdit(target, current, edits, summary),
            progress,
        );
    }

    fn trash_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if paths.len() == 1 {
            self.edit_disk(FileEdit::Trash(paths.into_iter().next().unwrap()));
        } else if let Some(directory) = &self.files.directory {
            let folder = directory.path.clone();
            let edits = paths.into_iter().map(FileEdit::Trash).collect();
            self.edit_folder_batch(
                folder,
                edits,
                Word::plain("Moving items to system trash…"),
                "Moved to system trash",
            );
        }
    }

    pub(super) fn copy_file_manager_paths(&mut self, paths: Vec<PathBuf>, cut: bool) {
        if paths.is_empty() {
            return;
        }
        let count = paths.len();
        self.clipboard
            .set_file_manager(paths, cut, &crate::desktop_clipboard::SystemOsClipboard);
        let verb = if cut { "Cut" } else { "Copied" };
        self.announcement = Some(if count == 1 {
            verb.to_owned()
        } else {
            format!("{verb} {count} items")
        });
    }

    pub(super) fn paste_into_file_manager(&mut self, folder: PathBuf) {
        if !self.file_manager_idle() {
            return;
        }
        let Some(resolved) = self
            .clipboard
            .resolve_paste(&crate::desktop_clipboard::SystemOsClipboard)
        else {
            self.announcement = Some("Clipboard is empty".to_owned());
            return;
        };
        let current_dir = self
            .files
            .directory
            .as_ref()
            .map_or_else(|| folder.clone(), |dir| dir.path.clone());
        match resolved {
            crate::desktop_clipboard::ResolvedPaste::FileManager { paths, cut }
            | crate::desktop_clipboard::ResolvedPaste::ExternalFiles { paths, cut } => {
                let paths: Vec<PathBuf> = paths
                    .into_iter()
                    .filter(|path| path.parent() != Some(folder.as_path()))
                    .collect();
                if paths.is_empty() {
                    self.announcement = Some("Items are already in this folder".to_owned());
                    return;
                }
                if paths.len() == 1 {
                    let path = paths.into_iter().next().unwrap();
                    self.edit_folder(
                        folder,
                        if cut {
                            FileEdit::Move(path)
                        } else {
                            FileEdit::Copy(path)
                        },
                    );
                } else {
                    let edits = paths
                        .into_iter()
                        .map(|path| {
                            if cut {
                                FileEdit::Move(path)
                            } else {
                                FileEdit::Copy(path)
                            }
                        })
                        .collect();
                    self.edit_folder_batch(
                        folder,
                        edits,
                        if cut {
                            Word::plain("Moving files…")
                        } else {
                            Word::plain("Copying files…")
                        },
                        if cut { "Files moved" } else { "Files copied" },
                    );
                }
            }
            crate::desktop_clipboard::ResolvedPaste::ExternalPng(png_bytes) => {
                self.submit(
                    Operation::SaveClipboardImageToFolder {
                        folder,
                        current_dir,
                        png_bytes,
                    },
                    Word::plain("Saving clipboard image…"),
                );
            }
            crate::desktop_clipboard::ResolvedPaste::Library {
                catalog, assets, ..
            } => {
                if assets.is_empty() {
                    return;
                }
                self.submit(
                    Operation::ExportLibraryAssetsToFolder {
                        catalog,
                        assets,
                        destination: folder,
                        current_dir,
                    },
                    Word::plain("Copying library assets…"),
                );
            }
        }
    }

    pub(super) fn undo_file_manager(&mut self) {
        if !self.file_manager_idle() {
            return;
        }
        let Some(entry) = self.file_undo.peek_undo().cloned() else {
            return;
        };
        let current_dir = self
            .files
            .directory
            .as_ref()
            .map(|dir| dir.path.clone())
            .unwrap_or_else(desktop_files::home);
        let operation = Operation::RunFileHistory {
            entry,
            is_undo: true,
            current_dir,
        };
        if let Some(reason) = self.file_mutation_conflict(&operation) {
            self.set_status(
                Tone::Bad,
                "Action blocked to protect library data".to_owned(),
                vec![reason],
            );
            return;
        }
        let _ = self.file_undo.pop_undo();
        self.submit(operation, Word::plain("Undoing file action…"));
    }

    pub(super) fn redo_file_manager(&mut self) {
        if !self.file_manager_idle() {
            return;
        }
        let Some(entry) = self.file_undo.peek_redo().cloned() else {
            return;
        };
        let current_dir = self
            .files
            .directory
            .as_ref()
            .map(|dir| dir.path.clone())
            .unwrap_or_else(desktop_files::home);
        let operation = Operation::RunFileHistory {
            entry,
            is_undo: false,
            current_dir,
        };
        if let Some(reason) = self.file_mutation_conflict(&operation) {
            self.set_status(
                Tone::Bad,
                "Action blocked to protect library data".to_owned(),
                vec![reason],
            );
            return;
        }
        let _ = self.file_undo.pop_redo();
        self.submit(operation, Word::plain("Redoing file action…"));
    }

    fn file_sort_controls(&mut self, ui: &mut Ui) {
        let sort = self.files.file_sort.clone();
        let (icon, label) = match &sort {
            Some(sort) if sort.descending => ("sort_descending", "Sorted descending"),
            Some(_) => ("sort_ascending", "Sorted ascending"),
            None => ("sort", "Sort"),
        };
        let custom = sort
            .as_ref()
            .is_some_and(|sort| sort.key != NAME || sort.descending);
        let opener = chrome_icon(icon, label)
            .selected(custom)
            .popup(PopupKind::Menu)
            .popup_mark(PopupMark::Menu)
            .show(ui);
        let mut chosen = None;
        let _ = Menu::new(Word::plain("Sort"))
            .opened_by(&opener, Trigger::Click)
            .show(ui, |ui, _| {
                for (label, key, descending) in [
                    ("Name (A–Z)", NAME, false),
                    ("Name (Z–A)", NAME, true),
                    ("Size (smallest first)", SIZE, false),
                    ("Size (largest first)", SIZE, true),
                    ("Modified (oldest first)", MODIFIED, false),
                    ("Modified (newest first)", MODIFIED, true),
                ] {
                    let checked = sort
                        .as_ref()
                        .is_some_and(|sort| sort.key == key && sort.descending == descending);
                    if MenuItem::new(Word::plain(label))
                        .check(checked)
                        .show(ui)
                        .ran
                    {
                        chosen = Some(Some(ColumnSort::new(key.clone(), descending)));
                    }
                }
                Divider::horizontal().show(ui);
                if MenuItem::new(Word::plain("Default order"))
                    .check(sort.is_none())
                    .show(ui)
                    .ran
                {
                    chosen = Some(None);
                }
            });
        if let Some(sort) = chosen {
            if let Some(sort) = &sort {
                self.files
                    .file_columns
                    .hidden
                    .retain(|key| *key != sort.key);
            }
            self.files.file_sort = sort;
            self.files.context_menu = None;
        }
    }

    fn file_actions(&mut self, ui: &mut Ui) {
        let Some(_) = self.files.directory else {
            return;
        };
        let opener = chrome_icon("more", "File actions")
            .popup(PopupKind::Menu)
            .popup_mark(PopupMark::Menu)
            .show(ui);
        let mut action = None;
        let _ = Menu::new(Word::plain("File actions"))
            .opened_by(&opener, Trigger::Click)
            .show(ui, |ui, _| {
                action = self.file_menu_items(ui, None, false);
            });
        if let Some(action) = action {
            self.apply_file_menu(action);
        }
    }

    fn selected_entries(&self, target: Option<usize>, context: bool) -> Vec<(usize, &FileEntry)> {
        let Some(directory) = self.files.directory.as_ref() else {
            return Vec::new();
        };
        let indices: Vec<usize> = if context {
            match target {
                None => Vec::new(),
                Some(index) => {
                    if self.files.file_selection.items.contains(&index)
                        && self.files.file_selection.items.len() > 1
                    {
                        self.files.file_selection.items.clone()
                    } else {
                        vec![index]
                    }
                }
            }
        } else {
            self.files.file_selection.items.clone()
        };
        let mut seen = HashSet::new();
        indices
            .into_iter()
            .filter(|index| seen.insert(*index))
            .filter_map(|index| directory.entries.get(index).map(|entry| (index, entry)))
            .collect()
    }

    fn file_menu_items(
        &self,
        ui: &mut Ui,
        target: Option<usize>,
        context: bool,
    ) -> Option<FileMenuAction> {
        let selected = self.selected_entries(target, context);
        let single = (selected.len() == 1).then(|| selected[0]);
        let entry = single.map(|(_, entry)| entry);
        let directory = self.files.directory.as_ref();
        let idle = self.file_manager_idle();
        let background = context && target.is_none();
        let mut action = None;

        if context && !background {
            if let Some((index, entry)) = single {
                let label = if entry.directory {
                    "Open folder"
                } else {
                    "Open preview"
                };
                let icon = if entry.directory { "folder" } else { "open" };
                if MenuItem::new(Word::plain(label))
                    .icon(IconSpec::svg(IconId::new(icon)))
                    .enabled(idle && (entry.directory || entry.stat.is_some()))
                    .show(ui)
                    .ran
                {
                    action = Some(FileMenuAction::Open(index));
                }
                Divider::horizontal().show(ui);
            }
        } else if (!context || background)
            && MenuItem::new(Word::plain("New folder…"))
                .icon(IconSpec::svg(IconId::new("plus")))
                .enabled(idle)
                .show(ui)
                .ran
        {
            action = Some(FileMenuAction::NewFolder);
        }

        if let Some(entry) = entry
            && entry.directory
            && !self.files.pinned_folders.contains(&entry.path)
            && !self
                .files
                .file_places
                .iter()
                .any(|(_, _, path)| *path == entry.path)
            && MenuItem::new(Word::plain("Pin folder"))
                .icon(IconSpec::svg(IconId::new("pin")))
                .enabled(idle)
                .show(ui)
                .ran
        {
            action = Some(FileMenuAction::PinFolder(entry.path.clone()));
        }

        if let Some(entry) = entry
            && !entry.directory
            && entry.stat.is_some()
            && MenuItem::new(Word::plain("Open with default app"))
                .icon(IconSpec::svg(IconId::new("folder_open")))
                .enabled(idle)
                .show(ui)
                .ran
        {
            action = Some(FileMenuAction::OpenExternal(entry.path.clone()));
        }

        if let Some(entry) = entry
            && !entry.directory
            && entry.stat.is_some()
            && desktop_files::is_archive(&entry.path)
            && MenuItem::new(Word::plain("Extract here"))
                .icon(IconSpec::svg(IconId::new("layers")))
                .enabled(idle)
                .show(ui)
                .ran
        {
            action = Some(FileMenuAction::Extract(entry.path.clone()));
        }

        if let Some(entry) = entry
            && desktop_files::ATOMIC_RENAME
            && MenuItem::new(Word::plain("Rename…"))
                .enabled(
                    idle && entry
                        .path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some(),
                )
                .show(ui)
                .ran
        {
            action = Some(FileMenuAction::Rename(
                entry.path.clone(),
                entry.name.clone(),
            ));
        }

        if desktop_files::FILE_TRANSFER {
            if !selected.is_empty() {
                let count = selected.len();
                let copy_label = if count == 1 {
                    "Copy".to_owned()
                } else {
                    format!("Copy {count} items")
                };
                let cut_label = if count == 1 {
                    "Cut".to_owned()
                } else {
                    format!("Cut {count} items")
                };
                for (label, cut, key) in [(copy_label, false, "C"), (cut_label, true, "X")] {
                    if MenuItem::new(label)
                        .shortcut(crate::desktop_clipboard::shortcut_hint(key))
                        .enabled(idle)
                        .show(ui)
                        .ran
                    {
                        let paths = selected.iter().map(|(_, e)| e.path.clone()).collect();
                        action = Some(FileMenuAction::Clipboard(paths, cut));
                    }
                }
            }
            let paste_folder = if context {
                entry
                    .filter(|entry| entry.directory)
                    .map(|entry| entry.path.clone())
            } else {
                None
            }
            .or_else(|| directory.map(|directory| directory.path.clone()));
            if let Some(folder) = paste_folder {
                let label = match self.clipboard.source() {
                    Some(crate::desktop_clipboard::ClipboardSource::FileManager {
                        paths, ..
                    }) if paths.len() > 1 => format!("Paste {} items", paths.len()),
                    Some(crate::desktop_clipboard::ClipboardSource::Library { assets, .. })
                        if assets.len() > 1 =>
                    {
                        format!("Paste {} assets", assets.len())
                    }
                    _ => "Paste".to_owned(),
                };
                if MenuItem::new(label)
                    .shortcut(crate::desktop_clipboard::shortcut_hint("V"))
                    .enabled(idle)
                    .show(ui)
                    .ran
                {
                    action = Some(FileMenuAction::PasteInto(folder));
                }
            }
        }
        if !context || background {
            if MenuItem::new(Word::plain("Select all"))
                .shortcut(crate::desktop_clipboard::shortcut_hint("A"))
                .enabled(idle && directory.is_some_and(|dir| !dir.entries.is_empty()))
                .show(ui)
                .ran
            {
                action = Some(FileMenuAction::SelectAll);
            }
            Divider::horizontal().show(ui);
            let undo_label = self.file_undo.peek_undo().map_or_else(
                || "Undo".to_owned(),
                |entry| format!("Undo {}", entry.label),
            );
            if MenuItem::new(undo_label)
                .shortcut(crate::desktop_clipboard::shortcut_hint("Z"))
                .enabled(idle && self.file_undo.can_undo())
                .show(ui)
                .ran
            {
                action = Some(FileMenuAction::Undo);
            }
            let redo_label = self.file_undo.peek_redo().map_or_else(
                || "Redo".to_owned(),
                |entry| format!("Redo {}", entry.label),
            );
            if MenuItem::new(redo_label)
                .shortcut(crate::desktop_clipboard::shortcut_shift_hint("Z"))
                .enabled(idle && self.file_undo.can_redo())
                .show(ui)
                .ran
            {
                action = Some(FileMenuAction::Redo);
            }
        }
        if !selected.is_empty() {
            let label = if selected.len() == 1 {
                "Move to system trash".to_owned()
            } else {
                format!("Move {} items to system trash", selected.len())
            };
            if MenuItem::new(label)
                .icon(IconSpec::svg(IconId::new("trash")))
                .enabled(idle)
                .show(ui)
                .ran
            {
                let paths = selected.iter().map(|(_, e)| e.path.clone()).collect();
                action = Some(FileMenuAction::Trash(paths));
            }
        }

        if !context || background {
            Divider::horizontal().show(ui);
            if MenuItem::new(Word::plain("Show hidden files"))
                .check(self.files.show_hidden_files)
                .show(ui)
                .ran
            {
                action = Some(FileMenuAction::ToggleHidden);
            }
        }

        let files: Vec<PathBuf> = selected
            .iter()
            .filter(|(_, entry)| !entry.directory && entry.stat.is_some())
            .map(|(_, entry)| entry.path.clone())
            .collect();
        if !background && self.library.is_some() {
            Divider::horizontal().show(ui);
            let label = if files.len() <= 1 {
                "Add to active library".to_owned()
            } else {
                format!("Add {} files to active library", files.len())
            };
            if MenuItem::new(label)
                .icon(IconSpec::svg(IconId::new("bookmark")))
                .enabled(self.can_import() && !files.is_empty())
                .show(ui)
                .ran
            {
                action = Some(FileMenuAction::AddToLibrary(files));
            }
        }
        action
    }

    fn apply_file_menu(&mut self, action: FileMenuAction) {
        match action {
            FileMenuAction::NewFolder => {
                self.files.file_name_draft = Some((None, String::new()));
            }
            FileMenuAction::Open(index) => self.open_entry(index),
            FileMenuAction::PinFolder(path) => self.set_folder_pin(path, true),
            FileMenuAction::OpenExternal(path) => {
                if self.file_manager_idle() {
                    self.submit(Operation::OpenFile(path), Word::plain("Opening file…"));
                }
            }
            FileMenuAction::Rename(path, name) => {
                self.files.file_name_draft = Some((Some(path), name));
            }
            FileMenuAction::SelectAll => {
                let visible_order = self.visible_indices(false);
                let items: Vec<usize> = visible_order.iter().copied().collect();
                let count = items.len();
                let lead = items.last().copied();
                let anchor = items.first().copied();
                self.files.file_selection = Selection::new(items, lead, anchor);
                self.announcement = Some(if count == 1 {
                    "Selected 1 item".to_owned()
                } else {
                    format!("Selected {count} items")
                });
            }
            FileMenuAction::Clipboard(paths, cut) => {
                self.copy_file_manager_paths(paths, cut);
            }
            FileMenuAction::PasteInto(folder) => {
                self.paste_into_file_manager(folder);
            }
            FileMenuAction::Undo => self.undo_file_manager(),
            FileMenuAction::Redo => self.redo_file_manager(),
            FileMenuAction::Trash(paths) => self.trash_paths(paths),
            FileMenuAction::Extract(path) => self.edit_disk(FileEdit::Extract(path)),
            FileMenuAction::ToggleHidden => {
                self.files.show_hidden_files = !self.files.show_hidden_files;
                self.files.file_selection = Selection::default();
            }
            FileMenuAction::AddToLibrary(paths) => self.import_files(paths),
        }
    }

    pub(super) fn open_entry(&mut self, index: usize) {
        if !self.file_manager_idle() {
            return;
        }
        let Some(entry) = self
            .files
            .directory
            .as_ref()
            .and_then(|directory| directory.entries.get(index))
        else {
            return;
        };
        if entry.directory {
            let path = entry.path.clone();
            self.read_directory(path, None);
        } else {
            self.open_browser_file(index);
        }
    }

    pub(super) fn file_workspace_toolbar(&mut self, ui: &mut Ui, room: Rect) {
        let trash = self.sidebar_selection == SidebarSelection::Trash;
        let env = Env::of(ui);
        let rail = env.tokens.size.rail.width;
        let gap = env.tokens.space.gap.section;
        if trash {
            let side_width = (room.width() - rail * 3.0).max(0.0) / 2.0;
            let modes = Rect::from_min_max(
                craft::egui::pos2(room.left() + side_width, room.top()),
                craft::egui::pos2(room.right() - side_width, room.bottom()),
            );
            let left = Rect::from_min_max(
                room.min,
                craft::egui::pos2((modes.left() - gap).max(room.left()), room.bottom()),
            );
            let right = Rect::from_min_max(
                craft::egui::pos2((modes.right() + gap).min(room.right()), room.top()),
                room.max,
            );
            ui.scope_builder(
                UiBuilder::new()
                    .id_salt("file-location")
                    .max_rect(left)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    ui.set_clip_rect(ui.clip_rect().intersect(left));
                    ui.add_space(f32::from(panel_padding(ui)));
                    self.trash_location(ui);
                },
            );
            ui.scope_builder(
                UiBuilder::new()
                    .id_salt("file-view-mode")
                    .max_rect(modes)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    ui.set_clip_rect(ui.clip_rect().intersect(modes));
                    self.display_control(ui);
                },
            );
            ui.scope_builder(
                UiBuilder::new()
                    .id_salt("file-filter")
                    .max_rect(right)
                    .layout(Layout::right_to_left(Align::Center)),
                |ui| {
                    ui.set_clip_rect(ui.clip_rect().intersect(right));
                    self.trash_actions(ui);
                },
            );
            return;
        }

        // Keep all toolbar gaps derived from Craft's density tokens so Compact
        // and Comfortable modes scale every group and control uniformly.
        let tight = env.tokens.space.gap.tight;
        let group_gap = env.tokens.space.gap.row;
        let control = env.tokens.size.control.md;
        // Right side holds only View dropdown, Sort, and File actions.
        let right_controls_width = control * 4.5 + tight * 3.0;
        let right_width = right_controls_width.min((room.width() * 0.35).max(0.0));
        let right = Rect::from_min_max(
            craft::egui::pos2((room.right() - right_width).max(room.left()), room.top()),
            room.max,
        );
        let left = Rect::from_min_max(
            room.min,
            craft::egui::pos2((right.left() - group_gap).max(room.left()), room.bottom()),
        );

        let actions_width = control * 2.0 + tight;
        let actions_left = (left.right() - actions_width).max(left.left());
        let address_right = (actions_left - tight).max(left.left());
        let address = Rect::from_min_max(left.min, craft::egui::pos2(address_right, left.bottom()));
        let folder_actions =
            Rect::from_min_max(craft::egui::pos2(actions_left, left.top()), left.max);

        if self.file_manager_idle()
            && !self.any_modal_open()
            && self
                .shortcuts
                .consume(super::desktop_shortcuts::ShortcutAction::FocusSearch, ui)
        {
            self.files.file_filter_open = true;
            self.files.focus_file_filter = true;
            self.files.editing_directory_address = false;
        }
        let searching = self.files.file_filter_open || !self.files.file_filter.is_empty();

        ui.scope_builder(
            UiBuilder::new()
                .id_salt("file-location")
                .max_rect(address)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(address));
                ui.spacing_mut().item_spacing.x = tight;
                self.file_location(ui);
                ui.add_space(tight);
                if searching {
                    self.file_filter_bar(ui);
                } else {
                    self.file_address_bar(ui);
                }
            },
        );

        ui.scope_builder(
            UiBuilder::new()
                .id_salt("folder-navigation-actions")
                .max_rect(folder_actions)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(folder_actions));
                ui.spacing_mut().item_spacing.x = tight;
                self.file_address_actions(ui);
            },
        );

        ui.scope_builder(
            UiBuilder::new()
                .id_salt("file-filter")
                .max_rect(right)
                .layout(Layout::right_to_left(Align::Center)),
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(right));
                ui.spacing_mut().item_spacing.x = tight;
                self.file_actions(ui);
                self.file_sort_controls(ui);
                self.display_control(ui);
            },
        );
    }

    fn file_location(&mut self, ui: &mut Ui) {
        let idle = self.file_manager_idle();
        let mut destination = None;
        for (position, icon, label) in [
            (
                self.files.directory_position.checked_sub(1),
                "chevron_left",
                "Back",
            ),
            (
                Some(self.files.directory_position + 1),
                "chevron_right",
                "Forward",
            ),
        ] {
            let path = position.and_then(|index| self.files.directory_history.get(index));
            if chrome_icon(icon, label)
                .enabled(path.is_some())
                .show(ui)
                .clicked()
                && idle
                && let Some(path) = path
            {
                destination = Some((path.clone(), position));
            }
        }
        if let Some((path, history)) = destination {
            self.read_directory(path, history);
        }
    }

    fn file_address_actions(&mut self, ui: &mut Ui) {
        let idle = self.file_manager_idle();
        let current = self
            .files
            .directory
            .as_ref()
            .map(|directory| directory.path.clone());
        let parent = current.as_deref().and_then(Path::parent);
        if chrome_icon("arrow_up", "Parent folder")
            .enabled(idle && parent.is_some())
            .show(ui)
            .clicked()
            && let Some(parent) = parent
        {
            self.read_directory(parent.to_path_buf(), None);
            return;
        }
        if chrome_icon("refresh", "Refresh folder")
            .enabled(idle && current.is_some())
            .show(ui)
            .clicked()
            && let Some(path) = &current
        {
            self.read_directory(path.clone(), Some(self.files.directory_position));
        }
    }

    fn file_address_bar(&mut self, ui: &mut Ui) {
        let idle = self.file_manager_idle();
        let current = self
            .files
            .directory
            .as_ref()
            .map(|directory| directory.path.clone());
        let env = Env::of(ui);
        let fill =
            craft::egui::Color32::from(craft::theme::Srgba::from(env.tokens.color.surface.control));
        let corner = crate::UiTokens::corner(env.tokens.shape.radius.control);
        let control_height = env.tokens.size.control.md;
        let tight = env.tokens.space.gap.tight;
        let mut navigate = None;
        let mut submitted_path = None;
        let inner_width = (ui.available_width() - 12.0).max(0.0);
        let focus_shortcut =
            idle && ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::L));
        let mut start_edit = focus_shortcut;
        let mut open_search = false;
        let search_btn_width = env.tokens.size.control.sm;
        let _ = craft::egui::Frame::new()
            .fill(fill)
            .corner_radius(corner)
            .inner_margin(craft::egui::Margin::symmetric(6, 0))
            .show(ui, |ui| {
                ui.set_min_width(inner_width);
                ui.set_max_width(inner_width);
                ui.set_height(control_height);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = tight;
                    if start_edit && !self.files.editing_directory_address {
                        self.files.directory_address = current
                            .as_deref()
                            .map_or_else(String::new, |path| path.display().to_string());
                        self.files.editing_directory_address = true;
                        self.files.focus_directory_address = true;
                    }
                    if self.files.editing_directory_address || current.is_none() {
                        let mut field = TextField::new(
                            Word::plain("Folder path"),
                            Bind::bound(&mut self.files.directory_address),
                        )
                        .placeholder(Word::plain("Enter a folder path"))
                        .sizing(Sizing::FillWidth)
                        .enabled(idle)
                        .submits();
                        if !craft::ui::runtime::measure::active(ui.ctx())
                            && std::mem::take(&mut self.files.focus_directory_address)
                        {
                            field = field.request_focus(FocusRequest::Take);
                        }
                        let output = field.show(ui);
                        if output.escaped {
                            self.files.editing_directory_address = false;
                        } else if output.submitted || output.response.lost_focus() {
                            self.files.editing_directory_address = false;
                            let trimmed = self.files.directory_address.trim();
                            if !trimmed.is_empty() {
                                let path = PathBuf::from(trimmed);
                                let path = if path.is_absolute() {
                                    path
                                } else {
                                    current
                                        .clone()
                                        .unwrap_or_else(desktop_files::home)
                                        .join(path)
                                };
                                if current.as_ref() != Some(&path) {
                                    submitted_path = Some(path);
                                }
                            }
                        }
                    } else if let Some(path) = current.as_ref() {
                        let crumbs_width =
                            (ui.available_width() - search_btn_width - tight).max(0.0);
                        let text_primary = craft::egui::Color32::from(craft::theme::Srgba::from(
                            env.tokens.color.text.normal,
                        ));
                        let text_muted = craft::egui::Color32::from(craft::theme::Srgba::from(
                            env.tokens.color.text.muted,
                        ));
                        let text_faint = craft::egui::Color32::from(craft::theme::Srgba::from(
                            env.tokens.color.text.faint,
                        ));
                        let hover_bg = ui.visuals().widgets.hovered.weak_bg_fill;
                        let crumb_pad = craft::egui::vec2(5.0, 3.0);
                        let font = ui
                            .style()
                            .text_styles
                            .get(&craft::egui::TextStyle::Body)
                            .cloned()
                            .unwrap_or_else(|| craft::egui::FontId::proportional(13.0));
                        if craft::ui::runtime::measure::active(ui.ctx()) {
                            let _ = ui.allocate_exact_size(
                                craft::egui::vec2(crumbs_width, control_height),
                                craft::egui::Sense::hover(),
                            );
                        } else {
                            craft::egui::ScrollArea::horizontal()
                                .id_salt("file-address-breadcrumbs")
                                .scroll_bar_visibility(
                                    craft::egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                                )
                                .stick_to_right(true)
                                .auto_shrink([false, true])
                                .max_width(crumbs_width)
                                .show(ui, |ui| {
                                    ui.set_height(control_height);
                                    ui.set_min_width(crumbs_width);
                                    ui.horizontal_centered(|ui| {
                                        ui.spacing_mut().item_spacing.x = 1.0;
                                        let segments = path_breadcrumbs(path);
                                        let root_is_slash =
                                            segments.first().is_some_and(|(label, _)| label == "/");
                                        let last = segments.len().saturating_sub(1);
                                        for (index, (label, target)) in
                                            segments.into_iter().enumerate()
                                        {
                                            if index > 0 && !(index == 1 && root_is_slash) {
                                                let sep_galley = ui.painter().layout_no_wrap(
                                                    "/".to_owned(),
                                                    font.clone(),
                                                    text_faint,
                                                );
                                                let (sep_rect, _) = ui.allocate_exact_size(
                                                    craft::egui::vec2(
                                                        sep_galley.size().x + 4.0,
                                                        control_height,
                                                    ),
                                                    craft::egui::Sense::hover(),
                                                );
                                                let sep_pos = craft::egui::pos2(
                                                    sep_rect.center().x - sep_galley.size().x * 0.5,
                                                    sep_rect.center().y - sep_galley.size().y * 0.5,
                                                );
                                                ui.painter()
                                                    .galley(sep_pos, sep_galley, text_faint);
                                            }
                                            let is_last = index == last;
                                            let fg =
                                                if is_last { text_primary } else { text_muted };
                                            let galley = ui.painter().layout_no_wrap(
                                                label,
                                                font.clone(),
                                                fg,
                                            );
                                            let desired = craft::egui::vec2(
                                                galley.size().x + crumb_pad.x * 2.0,
                                                (galley.size().y + crumb_pad.y * 2.0)
                                                    .min(control_height - 4.0),
                                            );
                                            let (rect, response) = ui.allocate_exact_size(
                                                desired,
                                                craft::egui::Sense::click(),
                                            );
                                            if response.hovered() && idle {
                                                ui.painter().rect_filled(rect, corner, hover_bg);
                                            }
                                            let text_pos = craft::egui::pos2(
                                                rect.left() + crumb_pad.x,
                                                rect.center().y - galley.size().y * 0.5,
                                            );
                                            ui.painter().galley(text_pos, galley, fg);
                                            if response.clicked() && idle {
                                                if is_last {
                                                    start_edit = true;
                                                } else {
                                                    navigate = Some(target);
                                                }
                                            }
                                        }
                                        let trailing = ui.available_width();
                                        if trailing > 0.0
                                            && ui
                                                .allocate_response(
                                                    craft::egui::vec2(trailing, control_height),
                                                    craft::egui::Sense::click(),
                                                )
                                                .clicked()
                                            && idle
                                        {
                                            start_edit = true;
                                        }
                                    });
                                });
                        }
                        if chrome_icon("search", "Filter this folder")
                            .size(ControlSize::Sm)
                            .enabled(idle)
                            .show(ui)
                            .clicked()
                        {
                            open_search = true;
                        }
                    }
                });
            });
        if open_search {
            self.files.file_filter_open = true;
            self.files.focus_file_filter = true;
            self.files.editing_directory_address = false;
        } else if !self.files.editing_directory_address
            && navigate.is_none()
            && submitted_path.is_none()
            && start_edit
        {
            self.files.directory_address = current
                .as_deref()
                .map_or_else(String::new, |path| path.display().to_string());
            self.files.editing_directory_address = true;
            self.files.focus_directory_address = true;
            ui.ctx().request_repaint();
        }
        if let Some(target) = submitted_path.or(navigate) {
            self.read_directory(target, None);
        }
    }

    pub(super) fn file_labels_button(&mut self, ui: &mut Ui) {
        if self.display == DisplayMode::List {
            return;
        }
        let label = if self.files.show_file_labels {
            "Hide file labels"
        } else {
            "Show file labels"
        };
        if chrome_icon("info", label)
            .size(ControlSize::Sm)
            .selected(self.files.show_file_labels)
            .show(ui)
            .clicked()
        {
            self.files.show_file_labels = !self.files.show_file_labels;
        }
    }

    fn file_filter_bar(&mut self, ui: &mut Ui) {
        let env = Env::of(ui);
        let sizes = env.tokens.size;
        let width = ui.available_width().max(0.0);
        let close_width = sizes.control.sm;
        let gap = env.tokens.space.gap.tight;
        let field_width = (width - close_width - gap).max(0.0);
        let mut filter = self.files.file_filter.clone();
        let mut escaped = false;
        let mut close_clicked = false;
        ui.allocate_ui_with_layout(
            Vec2::new(width, sizes.control.md),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.allocate_ui_with_layout(
                    Vec2::new(field_width, sizes.control.md),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        let mut field = TextField::search(
                            Word::plain("Filter this folder"),
                            Bind::bound(&mut filter),
                        )
                        .placeholder(Word::plain("Filter this folder"))
                        .sizing(Sizing::FillWidth)
                        .clear_button(true);
                        if !craft::ui::runtime::measure::active(ui.ctx())
                            && std::mem::take(&mut self.files.focus_file_filter)
                        {
                            field = field.request_focus(FocusRequest::Take);
                        }
                        let output = field.show(ui);
                        escaped = output.escaped;
                    },
                );
                if chrome_icon("close", "Cancel search")
                    .size(ControlSize::Sm)
                    .show(ui)
                    .clicked()
                {
                    close_clicked = true;
                }
            },
        );
        if escaped || close_clicked {
            self.files.file_filter_open = false;
            if !self.files.file_filter.is_empty() {
                self.files.file_filter.clear();
                self.files.file_selection = Selection::default();
                self.files.context_menu = None;
            }
        } else if filter != self.files.file_filter {
            self.files.file_filter = filter;
            self.files.file_selection = Selection::default();
            self.files.context_menu = None;
        }
    }

    pub(super) fn file_name_dialog(&mut self, ui: &mut Ui) {
        let idle = self.file_manager_idle();
        let Some((source, name)) = &mut self.files.file_name_draft else {
            return;
        };
        let mut open = true;
        let title = Word::plain(if source.is_some() {
            "Rename"
        } else {
            "New folder"
        });
        let can_save = idle && !name.trim().is_empty();
        let shown = Dialog::prompt(title)
            .id_salt("file-name-dialog")
            .opened(Bind::bound(&mut open))
            .buttons([
                FooterButton::new(Word::plain("Save"), DialogRole::Accept).enabled(can_save),
                FooterButton::new(Word::plain("Cancel"), DialogRole::Cancel),
            ])
            .show(ui, |ui, _| {
                let tokens = &Env::of(ui).tokens;
                let dialog_width = tokens.size.dialog.wrap.min(
                    (ui.ctx().content_rect().width() - 4.0 * tokens.space.gap.section).max(180.0),
                );
                ui.set_width(dialog_width);
                TextField::new(Word::plain("Name"), Bind::bound(name))
                    .sizing(Sizing::FillWidth)
                    .enabled(idle)
                    .submits()
                    .show(ui)
                    .submitted
            });
        if (shown.output.picked == Some(0) || shown.inner.unwrap_or(false)) && can_save {
            let trimmed = name.trim().to_owned();
            let edit = match source.take() {
                Some(path) => FileEdit::Rename(path, trimmed),
                None => FileEdit::NewFolder(trimmed),
            };
            self.files.file_name_draft = None;
            self.edit_disk(edit);
        } else if shown.output.closed.is_some() {
            self.files.file_name_draft = None;
        }
    }

    pub(super) fn file_browser_contents(&mut self, ui: &mut Ui) {
        let idle = self.file_manager_idle();
        let visible_order = self.visible_indices(false);
        let mut shortcut_action = None;
        if idle
            && self.workspace_shortcuts_enabled(ui.ctx())
            && !self.files.editing_directory_address
        {
            use super::desktop_shortcuts::ShortcutAction;
            if self.shortcuts.consume(ShortcutAction::QuickPreview, ui) {
                if let Some(index) = self
                    .files
                    .file_selection
                    .lead
                    .or_else(|| self.files.file_selection.items.first().copied())
                    && let Some(directory) = &self.files.directory
                    && let Some(entry) = directory.entries.get(index)
                    && !entry.directory
                {
                    self.quick_preview_hold_started = Some(std::time::Instant::now());
                    self.open_entry(index);
                    ui.ctx().request_repaint();
                }
            } else if self.shortcuts.consume(ShortcutAction::SelectAll, ui) {
                shortcut_action = Some(FileMenuAction::SelectAll);
            } else if self.shortcuts.consume(ShortcutAction::Redo, ui)
                || ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Y))
            {
                if self.file_undo.can_redo() {
                    shortcut_action = Some(FileMenuAction::Redo);
                }
            } else if self.shortcuts.consume(ShortcutAction::Undo, ui) {
                if self.file_undo.can_undo() {
                    shortcut_action = Some(FileMenuAction::Undo);
                }
            } else if desktop_files::FILE_TRANSFER
                && self.shortcuts.consume(ShortcutAction::Copy, ui)
            {
                let paths: Vec<PathBuf> = self
                    .selected_entries(None, false)
                    .into_iter()
                    .map(|(_, entry)| entry.path.clone())
                    .collect();
                if !paths.is_empty() {
                    shortcut_action = Some(FileMenuAction::Clipboard(paths, false));
                }
            } else if desktop_files::FILE_TRANSFER
                && self.shortcuts.consume(ShortcutAction::Cut, ui)
            {
                let paths: Vec<PathBuf> = self
                    .selected_entries(None, false)
                    .into_iter()
                    .map(|(_, entry)| entry.path.clone())
                    .collect();
                if !paths.is_empty() {
                    shortcut_action = Some(FileMenuAction::Clipboard(paths, true));
                }
            } else if desktop_files::FILE_TRANSFER
                && self.shortcuts.consume(ShortcutAction::Paste, ui)
                && let Some(directory) = &self.files.directory
            {
                shortcut_action = Some(FileMenuAction::PasteInto(directory.path.clone()));
            } else if self.shortcuts.consume(ShortcutAction::MoveToTrash, ui) {
                let paths: Vec<PathBuf> = self
                    .selected_entries(None, false)
                    .into_iter()
                    .map(|(_, entry)| entry.path.clone())
                    .collect();
                if !paths.is_empty() {
                    shortcut_action = Some(FileMenuAction::Trash(paths));
                }
            } else if self.shortcuts.consume(ShortcutAction::ToggleNavigation, ui) {
                self.navigation_hidden = !self.navigation_hidden;
            } else if self.shortcuts.consume(ShortcutAction::ToggleInspector, ui) {
                self.inspector_hidden = !self.inspector_hidden;
            }
        }
        if let Some(action) = shortcut_action {
            self.apply_file_menu(action);
        }
        let Some(directory) = &self.files.directory else {
            return;
        };
        let visible: Vec<_> = visible_order
            .iter()
            .copied()
            .filter_map(|index| directory.entries.get(index).map(|entry| (index, entry)))
            .collect();
        if visible.is_empty() {
            let title = if !self.files.file_filter.is_empty() {
                "No files match the filter"
            } else if !self.files.show_hidden_files {
                "No visible files or folders"
            } else {
                "This folder is empty"
            };
            let response = (!craft::ui::runtime::measure::active(ui.ctx())).then(|| {
                self.files.context_menu = None;
                ui.interact(
                    ui.available_rect_before_wrap(),
                    ui.scope_id()
                        .with(("empty-folder-actions", &directory.path)),
                    Sense::click(),
                )
            });
            super::empty_state(ui, "folder_open", title, "Nothing to show here yet");
            let Some(response) = response else { return };
            let mut action = None;
            Menu::context(Word::plain("File actions"), &response).show(ui, |ui, _| {
                action = self.file_menu_items(ui, None, true);
            });
            if let Some(action) = action {
                self.apply_file_menu(action);
            }
            return;
        }
        let zoom_spec = self.zoom_spec(1.0);
        let space_preview = self
            .shortcuts
            .binding(super::desktop_shortcuts::ShortcutAction::QuickPreview)
            .is_plain_space();
        let restore_focus = !craft::ui::runtime::measure::active(ui.ctx())
            && std::mem::take(&mut self.restore_grid_focus);
        let collection = ui
            .push_id(&directory.path, |ui| {
                FileCollectionRender {
                    select: SelectMode::Multi,
                    selection: &mut self.files.file_selection,
                    columns: &mut self.files.file_columns,
                    sort: &mut self.files.file_sort,
                    previews: &self.previews,
                    display: self.display,
                    show_labels: self.files.show_file_labels,
                    zoom: &mut self.zoom,
                    zoom_spec,
                    idle,
                    space_preview,
                    restore_focus,
                    drag_source: Some(directory.entries.clone()),
                }
                .show(ui, &directory.entries, &visible)
            })
            .inner;
        let FileCollectionOutput {
            activated,
            previewed,
            dropped,
            background,
            menu,
            response,
        } = collection;
        if let Some((target, sources)) = dropped {
            if idle
                && desktop_files::FILE_TRANSFER
                && let Some(current) = self.files.directory.as_ref().map(|dir| dir.path.clone())
            {
                self.submit(
                    Operation::MoveInto(sources, target, current),
                    Word::plain("Moving files…"),
                );
            }
        } else if idle && let Some(index) = activated {
            self.files.context_menu = None;
            self.open_entry(index);
        } else if idle
            && let Some(index) = previewed
            && directory
                .entries
                .get(index)
                .is_some_and(|entry| !entry.directory)
        {
            self.files.context_menu = None;
            self.quick_preview_hold_started = Some(std::time::Instant::now());
            self.open_entry(index);
        }
        if let Some(index) = menu {
            if !self.files.file_selection.items.contains(&index) {
                self.files.file_selection = Selection::single(index);
            }
            self.files.context_menu = Some(FileMenuTarget::Entry(index));
        } else if background {
            self.files.context_menu = Some(FileMenuTarget::Background);
        }
        if let Some(target) = self.files.context_menu {
            let mut action = None;
            let shown = Menu::context(Word::plain("File actions"), &response).show(ui, |ui, _| {
                let target = match target {
                    FileMenuTarget::Entry(index) => Some(index),
                    FileMenuTarget::Background => None,
                };
                action = self.file_menu_items(ui, target, true);
            });
            if let Some(action) = action {
                self.files.context_menu = None;
                self.apply_file_menu(action);
            } else if shown.output.closed.is_some() {
                self.files.context_menu = None;
            }
        }
    }
}

struct FileCollectionRender<'a> {
    select: SelectMode,
    selection: &'a mut Selection<usize>,
    columns: &'a mut ColumnLayout,
    sort: &'a mut Option<ColumnSort>,
    previews: &'a crate::desktop_thumbnails::Previews,
    display: DisplayMode,
    show_labels: bool,
    zoom: &'a mut f64,
    zoom_spec: super::TileZoom,
    idle: bool,
    space_preview: bool,
    restore_focus: bool,
    drag_source: Option<std::sync::Arc<[FileEntry]>>,
}

struct FileCollectionOutput {
    activated: Option<usize>,
    previewed: Option<usize>,
    dropped: Option<(PathBuf, Vec<PathBuf>)>,
    background: bool,
    menu: Option<usize>,
    response: craft::egui::Response,
}

struct FileGridSource<'a> {
    visible: &'a [(usize, &'a FileEntry)],
    previews: &'a super::Previews,
    max_justified_aspect: f32,
}

impl craft::behavior::DisplayOrder<usize> for FileGridSource<'_> {
    fn len(&self) -> usize {
        self.visible.len()
    }

    fn key(&self, at: usize) -> usize {
        self.visible[at].0
    }

    fn index_of(&self, key: &usize) -> Option<usize> {
        self.visible.iter().position(|(index, _)| index == key)
    }

    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        Some(Cow::Borrowed(self.visible[at].1.name.as_str()))
    }
}

impl craft::behavior::ItemSource<usize> for FileGridSource<'_> {
    fn size_hint(&self, at: usize) -> craft::behavior::SizeHint {
        let (_, entry) = self.visible[at];
        if entry.directory {
            return craft::behavior::SizeHint::Auto;
        }
        self.previews
            .dimensions(&entry.path)
            .map_or(craft::behavior::SizeHint::Auto, |size| {
                craft::behavior::SizeHint::Aspect(super::clamped_justified_aspect(
                    size.width,
                    size.height,
                    self.max_justified_aspect,
                ))
            })
    }
}

impl FileCollectionRender<'_> {
    fn show(
        self,
        ui: &mut Ui,
        entries: &[FileEntry],
        visible: &[(usize, &FileEntry)],
    ) -> FileCollectionOutput {
        let idle = self.idle;
        let display = self.display;
        let zoom_spec = self.zoom_spec;
        let mut zoom_value = *self.zoom;
        let list_thumb = super::thumb_size_for_zoom(zoom_value);
        let current_sort = self.sort.clone();
        let selected: HashSet<usize> = self.selection.items.iter().copied().collect();
        let (activated, previewed, sort, dropped, background, menu, response) = {
            let _ = idle;
            if display != DisplayMode::List {
                let mut zoom = zoom_value;
                let caption = if self.show_labels {
                    CaptionPlace::Below
                } else {
                    CaptionPlace::None
                };
                let env = Env::of(ui);
                let style = craft::ui::style::StyleCx::of_env(ui.ctx(), &env);
                let surround = Tile::around_picture(&style, caption, false).width();
                let content_width =
                    (ui.available_width() - 2.0 * env.tokens.space.gap.inline).max(1.0);
                let max_justified_aspect = super::justified_max_aspect(
                    content_width,
                    zoom_value as f32 * env.tokens.size.thumb.card,
                    surround,
                );
                let source = FileGridSource {
                    visible,
                    previews: self.previews,
                    max_justified_aspect,
                };
                let drag_entries = self.drag_source.clone();
                let mut grid = TileGrid::new(Word::plain("Files and folders"))
                            .select(self.select)
                            .activate(ActivateOn::DoubleClick)
                            .space(if self.space_preview {
                                craft::ui::contract::SpaceAction::Preview
                            } else {
                                craft::ui::contract::SpaceAction::Activate
                            })
                            .selection(Bind::bound(&mut *self.selection))
                            .drag_payload(move |drag| {
                                let drag_entries = drag_entries.as_ref()?;
                                let paths: Vec<_> = drag
                                    .keys
                                    .iter()
                                    .filter_map(|index| drag_entries.get(*index))
                                    .collect();
                                (!paths.is_empty()).then(|| DraggedFiles {
                                    preview_folders: std::array::from_fn(|i| paths.get(i).is_some_and(|entry| entry.directory)),
                                    paths: paths.into_iter().map(|entry| entry.path.clone()).collect(),
                                })
                            })
                            .drag_preview(super::RowPreview::None)
                            .caption(caption)
                            .takes_drop(DropKind::new::<DraggedFiles>(
                                DropPlace::Onto,
                                |_, at| {
                                    self.drag_source.is_some() && desktop_files::FILE_TRANSFER && matches!(at, DropAt::Onto(index) if entries.get(*index).is_some_and(|entry: &FileEntry| entry.directory))
                                },
                            ))
                            .zoom(GridZoom::Bound(Bind::bound(&mut zoom), zoom_spec));
                grid = if display == DisplayMode::Justified && zoom_value < *zoom_spec.range().end()
                {
                    grid.justified()
                } else {
                    grid.aspect(4.0 / 3.0)
                        .column_rule(craft::ui::tile_grid::ColumnRule::FillRow)
                };
                if self.restore_focus {
                    grid = grid.request_focus(super::FocusRequest::Take);
                }
                let collection = grid
                    .show_items(ui, &source, &mut |&index, _| {
                        let entry = &entries[index];
                        let tile = Tile::new(entry.name.clone()).flat_thumbnail();
                        if let Some(stat) = entry.stat {
                            self.previews.observe(&entry.path, Some(stat), None);
                            let is_selected = selected.contains(&index);
                            let previews = &self.previews;
                            let path = entry.path.clone();
                            let aspect = previews
                                .dimensions(&path)
                                .map_or(ThumbAspect::SQUARE, |size| {
                                    super::thumb_aspect_from_size(size.width, size.height)
                                });
                            tile.thumb(aspect, move |cx, rect| {
                                if !previews.paint(cx, rect, &path, PreviewSurface::Grid) {
                                    paint_file_icon(cx, rect, &path);
                                }
                                if is_selected {
                                    paint_selection_ring(cx, rect);
                                }
                            })
                        } else if entry.directory {
                            let is_selected = selected.contains(&index);
                            tile.thumb(ThumbAspect::SQUARE, move |cx, rect| {
                                paint_folder_tile(cx, rect);
                                if is_selected {
                                    paint_selection_ring(cx, rect);
                                }
                            })
                        } else {
                            tile.thumb(ThumbAspect::SQUARE, |cx, rect| {
                                paint_file_icon(cx, rect, &entry.path)
                            })
                        }
                    })
                    .response;
                zoom_value = zoom;
                let background = collection
                    .events
                    .iter()
                    .any(|event| matches!(event, CollectionEvent::EmptyContextMenu { .. }));
                let sort = sort_change(&collection.events, &current_sort);
                let dropped = dropped_into(&collection.events, entries);
                let (activated, previewed) = activated_or_previewed_index(collection.events);
                (
                    activated,
                    previewed,
                    sort,
                    dropped,
                    background,
                    collection.menu.map(|request| request.key),
                    collection.response,
                )
            } else {
                let source = keyed(visible, |(index, _)| *index)
                    .with_text(|(_, entry)| Cow::Borrowed(entry.name.as_str()));
                let columns = vec![
                    ColumnSpec::new(NAME, Word::plain("Name"), ColumnWidth::fill(2.0))
                        .sortable()
                        .resizable()
                        .movable(),
                    ColumnSpec::new(SIZE, Word::plain("Size"), ColumnWidth::fill(1.0))
                        .numeric()
                        .sortable()
                        .resizable()
                        .movable()
                        .hideable(),
                    ColumnSpec::new(MODIFIED, Word::plain("Modified"), ColumnWidth::fill(1.3))
                        .sortable()
                        .resizable()
                        .movable()
                        .hideable(),
                ];
                let mut table = Table::new(Word::plain("Files and folders"), columns)
                    .select(self.select)
                    .activate(ActivateOn::DoubleClick)
                    .space(if self.space_preview {
                        craft::ui::contract::SpaceAction::Preview
                    } else {
                        craft::ui::contract::SpaceAction::Activate
                    })
                    .selection(Bind::bound(&mut *self.selection))
                    .column_layout(Bind::bound(&mut *self.columns))
                    .sort(self.sort.clone())
                    .takes_drop(DropKind::new::<DraggedFiles>(
                        DropPlace::Onto,
                        |_, at| {
                            self.drag_source.is_some()
                                && desktop_files::FILE_TRANSFER
                                && matches!(at, DropAt::Onto(index) if entries.get(*index).is_some_and(|entry: &FileEntry| entry.directory))
                        },
                    ))
                    .sizing(Sizing::FillWidth);
                if self.restore_focus {
                    table = table.request_focus(super::FocusRequest::Take);
                }
                let collection = table.show_items(ui, &source, &mut |&index, cx| {
                    let entry = &entries[index];
                    let row = ListRow::new(entry.name.clone())
                        .cells(cx.cells())
                        .tooltip(entry.name.clone())
                        .cell_lines(
                            SIZE,
                            entry
                                .stat
                                .map_or_else(String::new, |stat| file_size(stat.len)),
                        )
                        .cell_lines(
                            MODIFIED,
                            entry
                                .stat
                                .and_then(|stat| stat.modified)
                                .map_or_else(String::new, |modified| {
                                    format_local_date(modified.into())
                                }),
                        );
                    if entry.directory {
                        row.thumb(list_thumb, paint_folder_tile)
                    } else if let Some(stat) = entry.stat {
                        self.previews.observe(&entry.path, Some(stat), None);
                        row.thumb(list_thumb, |cx, rect| {
                            if !self
                                .previews
                                .paint(cx, rect, &entry.path, PreviewSurface::Grid)
                            {
                                paint_file_icon(cx, rect, &entry.path);
                            }
                        })
                    } else {
                        row.thumb(list_thumb, |cx, rect| {
                            paint_file_icon(cx, rect, &entry.path)
                        })
                    }
                });
                let background = collection
                    .events
                    .iter()
                    .any(|event| matches!(event, CollectionEvent::EmptyContextMenu { .. }));
                let sort = sort_change(&collection.events, &current_sort);
                let dropped = dropped_into(&collection.events, entries);
                let (activated, previewed) = activated_or_previewed_index(collection.events);
                (
                    activated,
                    previewed,
                    sort,
                    dropped,
                    background,
                    collection.menu.map(|request| request.key),
                    collection.response,
                )
            }
        };
        *self.zoom = zoom_value;
        if let Some(sort) = sort {
            *self.sort = sort;
        }
        FileCollectionOutput {
            activated,
            previewed,
            dropped,
            background,
            menu,
            response,
        }
    }
}

pub(super) fn path_breadcrumbs(path: &Path) -> Vec<(String, PathBuf)> {
    use std::path::Component;

    let mut segments: Vec<(String, PathBuf)> = Vec::new();
    let mut acc = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                acc.push(prefix.as_os_str());
                let raw = prefix.as_os_str().to_string_lossy();
                let label = raw.trim_start_matches(r"\\?\").to_owned();
                segments.push((label, acc.clone()));
            }
            Component::RootDir => {
                acc.push(component.as_os_str());
                if let Some((label, last_path)) = segments.last_mut() {
                    label.push(std::path::MAIN_SEPARATOR);
                    *last_path = acc.clone();
                } else {
                    segments.push((std::path::MAIN_SEPARATOR.to_string(), acc.clone()));
                }
            }
            Component::Normal(part) => {
                acc.push(part);
                segments.push((part.to_string_lossy().into_owned(), acc.clone()));
            }
            Component::CurDir => {}
            Component::ParentDir => {
                acc.push("..");
                segments.push(("..".to_owned(), acc.clone()));
            }
        }
    }
    segments
}

struct LocationRowOutcome {
    destination: Option<PathBuf>,
    unpin: Option<PathBuf>,
    exported_drop: Option<(PathBuf, Vec<uuid::Uuid>)>,
}

fn sort_files(visible: &mut [usize], entries: &[FileEntry], sort: Option<&ColumnSort>) {
    if let Some(sort) = sort {
        visible.sort_by(|&a, &b| {
            let ea = &entries[a];
            let eb = &entries[b];
            // Always keep folders ahead of files, even when sorting descending.
            let dir_order = eb.directory.cmp(&ea.directory);
            if dir_order != std::cmp::Ordering::Equal {
                return dir_order;
            }
            let ord = if sort.key == NAME {
                ea.name.to_lowercase().cmp(&eb.name.to_lowercase())
            } else if sort.key == SIZE {
                ea.stat
                    .map_or(0, |stat| stat.len)
                    .cmp(&eb.stat.map_or(0, |stat| stat.len))
            } else if sort.key == MODIFIED {
                ea.stat
                    .and_then(|stat| stat.modified)
                    .cmp(&eb.stat.and_then(|stat| stat.modified))
            } else {
                std::cmp::Ordering::Equal
            };
            if sort.descending { ord.reverse() } else { ord }
        });
    }
}

fn activated_or_previewed_index<E>(
    events: Vec<CollectionEvent<usize, E>>,
) -> (Option<usize>, Option<usize>) {
    let mut activated = None;
    let mut previewed = None;
    for event in events {
        match event {
            CollectionEvent::Activate(index) => activated = Some(index),
            CollectionEvent::Preview(index) => previewed = Some(index),
            _ => {}
        }
    }
    (activated, previewed)
}

fn dropped_into<E>(
    events: &[CollectionEvent<usize, E>],
    entries: &[FileEntry],
) -> Option<(PathBuf, Vec<PathBuf>)> {
    events.iter().find_map(|event| match event {
        CollectionEvent::Dropped {
            at: DropAt::Onto(index),
            payload,
            ..
        } => {
            let target = entries.get(*index)?;
            if !target.directory {
                return None;
            }
            payload
                .get::<DraggedFiles>()
                .map(|files| (target.path.clone(), files.paths.clone()))
        }
        _ => None,
    })
}

fn sort_change<E>(
    events: &[CollectionEvent<usize, E>],
    current: &Option<ColumnSort>,
) -> Option<Option<ColumnSort>> {
    let mut sort = None;
    for event in events {
        match event {
            CollectionEvent::Column(ColumnEvent::Sort {
                key, descending, ..
            }) => {
                let next = match current {
                    Some(sort) if sort.key == *key && sort.descending => None,
                    _ => Some(ColumnSort::new(key.clone(), *descending)),
                };
                sort = Some(next);
            }
            CollectionEvent::Column(ColumnEvent::Unsorted) => sort = Some(None),
            _ => {}
        }
    }
    sort
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_breadcrumbs_builds_clickable_ancestors() {
        let path = Path::new("assets").join("textures").join("wood");
        let crumbs = path_breadcrumbs(&path);
        assert_eq!(crumbs.len(), 3);
        assert_eq!(crumbs[0], ("assets".to_owned(), PathBuf::from("assets")));
        assert_eq!(
            crumbs[1],
            ("textures".to_owned(), Path::new("assets").join("textures"))
        );
        assert_eq!(crumbs[2], ("wood".to_owned(), path));
    }

    #[cfg(unix)]
    #[test]
    fn path_breadcrumbs_handles_unix_root_and_absolute_paths() {
        let root = path_breadcrumbs(Path::new("/"));
        assert_eq!(root, vec![("/".to_owned(), PathBuf::from("/"))]);

        let nested = path_breadcrumbs(Path::new("/home/alice/projects"));
        assert_eq!(
            nested,
            vec![
                ("/".to_owned(), PathBuf::from("/")),
                ("home".to_owned(), PathBuf::from("/home")),
                ("alice".to_owned(), PathBuf::from("/home/alice")),
                ("projects".to_owned(), PathBuf::from("/home/alice/projects")),
            ]
        );
    }

    #[test]
    fn sort_files_keeps_folders_ahead_even_when_descending() {
        let entries = vec![
            FileEntry {
                path: PathBuf::from("a.png"),
                name: "a.png".to_owned(),
                directory: false,
                stat: None,
                created: None,
            },
            FileEntry {
                path: PathBuf::from("z_folder"),
                name: "z_folder".to_owned(),
                directory: true,
                stat: None,
                created: None,
            },
            FileEntry {
                path: PathBuf::from("b_folder"),
                name: "b_folder".to_owned(),
                directory: true,
                stat: None,
                created: None,
            },
            FileEntry {
                path: PathBuf::from("z.png"),
                name: "z.png".to_owned(),
                directory: false,
                stat: None,
                created: None,
            },
        ];
        let mut order = vec![0, 1, 2, 3];
        sort_files(&mut order, &entries, Some(&ColumnSort::new(NAME, true)));
        let names: Vec<&str> = order.iter().map(|&i| entries[i].name.as_str()).collect();
        assert_eq!(names, vec!["z_folder", "b_folder", "z.png", "a.png"]);
    }
}
