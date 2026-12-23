//! Pure state machine for Infynitae's standalone file manager mode: multi-tab browsing,
//! toggleable dual-pane split view, Trash browsing/restore/empty, clipboard copy/cut/paste,
//! inline rename / new folder / new file / permanent delete confirmation, bounded undo stack,
//! right-click context menu, Properties card, and background job progress/conflict handling.
//! Carries no Wayland or Cairo types so every workflow is unit-tested without a display.

use crate::added;
use crate::fs_list::{
    entry_from_recent, format_size, shorten_home, sort_entries, FileEntry, SortColumn, SortOrder,
};
use crate::manager::drives::DriveActionResult;
use crate::manager::ipc::IpcRequest;
use crate::manager::launch::ClipboardMode;
use crate::manager::ops::{
    create_dir, create_empty_file, delete_permanently, inspect_properties, rename_entry,
    ConflictAnswer, ConflictChoice, ConflictInfo, JobKind, JobOutcome, JobProgress, JobSpec,
    PropertiesInfo,
};
use crate::manager::search::{SearchResult, SearchScope};
use crate::manager::trash::{
    delete_trash_entry_permanently, empty_trash, list_trash, restore_trash_entry, trash_items,
    TrashEntry,
};
use crate::manager::undo::{UndoEntry, UndoStack};
use crate::mime::MimeDb;
use crate::places::{
    add_gtk_bookmark, gtk_bookmarks_path, home_dir, remove_gtk_bookmark, DrivePlace, FolderPlace,
    Places,
};
use crate::portal::mode::KeyMods;
use crate::preview::PreviewContent;
use crate::recent::{load_recent_files, record_recent_files, xbel_path, RecentItem};
use crate::text_input::{complete_path, normalize_lexical, resolve_typed_path, TextInput};
use crate::thumbs::ThumbCache;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewMode {
    #[default]
    List,
    Grid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneLocation {
    Dir(PathBuf),
    Recent,
    Trash,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneId {
    Left,
    Right,
}

impl PaneId {
    pub fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagerPlaceTarget {
    Recent,
    Folder(usize),
    Trash,
    Drive(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagerFocus {
    Places,
    PathEdit,
    Search,
    InlineInput,
    FileList,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManagerKey {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Space,
    F2,
    F3,
    F5,
    F10,
    Menu,
    Char(char),
}

#[derive(Clone, Debug)]
pub struct FileClipboard {
    pub mode: ClipboardMode,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
pub enum InlineBar {
    NewFolder(TextInput),
    NewFile(TextInput),
    Rename {
        target: PathBuf,
        original_name: String,
        input: TextInput,
    },
    ConfirmPermanentDelete {
        paths: Vec<PathBuf>,
    },
    ConfirmPermanentDeleteTrash {
        entries: Vec<TrashEntry>,
    },
    ConfirmEmptyTrash {
        count: usize,
        total_bytes: u64,
    },
    /// an AppImage may move to ~/Applications as it is added
    AddAppImage {
        file: PathBuf,
    },
    /// the first time a Windows program is opened
    RunOrAdd {
        file: PathBuf,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuAction {
    Open,
    OpenWith,
    OpenInNewTab,
    OpenPlace,
    MountDrive,
    EjectDrive,
    FormatDrive,
    AddBookmark,
    RemoveBookmark,
    Copy,
    Cut,
    Paste,
    Rename,
    MoveToTrash,
    DeletePermanently,
    RestoreFromTrash,
    EmptyTrash,
    NewFolder,
    NewFile,
    Properties,
    OpenTerminalHere,
    AddToApps,
    RemoveFromApps,
    TextCut,
    TextCopy,
    TextPaste,
    TextSelectAll,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenuItem {
    pub label: String,
    pub action: ContextMenuAction,
    pub danger: bool,
    pub enabled: bool,
    /// Draws a 9 px group separator row immediately above this item.
    pub separator_before: bool,
}

impl ContextMenuItem {
    fn new(label: impl Into<String>, action: ContextMenuAction, enabled: bool) -> Self {
        Self {
            label: label.into(),
            action,
            danger: false,
            enabled,
            separator_before: false,
        }
    }
    fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    fn sep(mut self) -> Self {
        self.separator_before = true;
        self
    }
}

#[derive(Clone, Debug)]
pub struct ContextMenuState {
    pub pos: (f64, f64),
    pub target_paths: Vec<PathBuf>,
    pub target_drive: Option<DrivePlace>,
    pub target_text: Option<ManagerFocus>,
    pub items: Vec<ContextMenuItem>,
    /// the item an arrow key or a typed letter chose; pointer motion clears it
    pub selected: Option<usize>,
    /// the item currently under the pointer (used when pressing Enter/Space after hovering)
    pub hovered: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct StatusNotice {
    pub message: String,
    pub can_undo: bool,
    pub is_error: bool,
}

#[derive(Debug)]
pub struct ConflictPromptState {
    pub info: ConflictInfo,
    pub reply: mpsc::Sender<ConflictAnswer>,
    pub apply_to_all: bool,
}

#[derive(Debug)]
pub struct ActiveJobState {
    pub id: u64,
    pub kind: JobKind,
    pub dest_dir: PathBuf,
    pub progress: JobProgress,
    pub paused: bool,
    pub conflict: Option<ConflictPromptState>,
}

/// Side effects emitted by `ManagerState` for the Wayland runner (or asserted in tests).
#[derive(Clone, Debug)]
pub enum ManagerEffect {
    LoadDir {
        pane: PaneId,
        tab_idx: usize,
        dir: PathBuf,
    },
    RunGlobalSearch {
        pane: PaneId,
        tab_idx: usize,
        query: String,
    },
    CancelGlobalSearch {
        pane: PaneId,
    },
    LoadPreview(PathBuf),
    ClearPreview,
    SetTextClipboard(String),
    RequestTextPaste,
    RequestFilePaste,
    SetFileClipboard {
        mode: ClipboardMode,
        paths: Vec<PathBuf>,
    },
    StartJob(JobSpec),
    CancelActiveJob,
    SetActiveJobPaused(bool),
    OpenFile(PathBuf),
    OpenWith(PathBuf),
    OpenTerminal(PathBuf),
    AddToApps {
        file: PathBuf,
        move_it: bool,
    },
    RemoveFromApps(PathBuf),
    MountDrive(DrivePlace),
    EjectDrive(DrivePlace),
    FormatDrive(DrivePlace),
    UpdateTitle(String),
    WatchDirs(Vec<PathBuf>),
    Quit,
}

/// State for one directory pane (left pane, or right pane when split view is active).
pub struct PaneState {
    pub location: PaneLocation,
    pub current_dir: PathBuf,
    pub back_stack: Vec<PaneLocation>,
    pub forward_stack: Vec<PaneLocation>,
    pub loading: bool,
    pub raw_entries: Vec<FileEntry>,
    pub trash_entries: Vec<TrashEntry>,
    pub visible: Vec<usize>,
    pub cursor: Option<usize>,
    pub selection_anchor: Option<usize>,
    pub selected: BTreeSet<usize>,
    pub sort_col: SortColumn,
    pub sort_order: SortOrder,
    pub show_hidden: bool,
    pub view_mode: ViewMode,
    pub grid_cols: usize,
    pub list_scroll: f64,
    pub path_editing: bool,
    pub path_input: TextInput,
    pub search_input: TextInput,
    pub search_scope: SearchScope,
    pub global_search_loading: bool,
    pub global_search_results: Vec<FileEntry>,
    pub global_search_truncated: bool,
    pub global_search_error: Option<String>,
    pub pending_select_name: Option<String>,
    pub error_msg: Option<String>,
}

impl PaneState {
    pub fn new(initial_dir: PathBuf, home: Option<&Path>) -> Self {
        let mut pane = Self {
            location: PaneLocation::Dir(initial_dir.clone()),
            current_dir: initial_dir,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            loading: true,
            raw_entries: Vec::new(),
            trash_entries: Vec::new(),
            visible: Vec::new(),
            cursor: None,
            selection_anchor: None,
            selected: BTreeSet::new(),
            sort_col: SortColumn::Name,
            sort_order: SortOrder::Asc,
            show_hidden: false,
            view_mode: ViewMode::List,
            grid_cols: 1,
            list_scroll: 0.0,
            path_editing: false,
            path_input: TextInput::new(""),
            search_input: TextInput::new(""),
            search_scope: SearchScope::Folder,
            global_search_loading: false,
            global_search_results: Vec::new(),
            global_search_truncated: false,
            global_search_error: None,
            pending_select_name: None,
            error_msg: None,
        };
        pane.sync_path_input(home);
        pane
    }

    pub fn is_global_search_active(&self) -> bool {
        self.search_scope == SearchScope::All && !self.search_input.as_str().trim().is_empty()
    }

    pub fn active_entries(&self) -> &[FileEntry] {
        if self.is_global_search_active() {
            &self.global_search_results
        } else {
            &self.raw_entries
        }
    }

    pub fn clear_global_search(&mut self) {
        self.global_search_loading = false;
        self.global_search_results.clear();
        self.global_search_truncated = false;
        self.global_search_error = None;
    }

    pub fn in_recent(&self) -> bool {
        matches!(self.location, PaneLocation::Recent)
    }

    pub fn in_trash(&self) -> bool {
        matches!(self.location, PaneLocation::Trash)
    }

    pub fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }

    pub fn can_go_up(&self) -> bool {
        matches!(self.location, PaneLocation::Dir(ref d) if d.parent().is_some())
    }

    pub fn sync_path_input(&mut self, home: Option<&Path>) {
        let text = shorten_home(&self.current_dir, home);
        self.path_input.set_text(text);
    }

    pub fn title(&self, home: Option<&Path>) -> String {
        match &self.location {
            PaneLocation::Recent => "Recent".to_string(),
            PaneLocation::Trash => "Trash".to_string(),
            PaneLocation::Dir(d) => {
                if home == Some(d.as_path()) {
                    "Home".to_string()
                } else {
                    d.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "/".to_string())
                }
            }
        }
    }

    pub fn breadcrumbs(&self, home: Option<&Path>, places: &Places) -> Vec<(String, PathBuf)> {
        match &self.location {
            PaneLocation::Recent => return vec![("Recent".to_string(), PathBuf::new())],
            PaneLocation::Trash => return vec![("Trash".to_string(), PathBuf::new())],
            PaneLocation::Dir(_) => {}
        }
        let mut out = Vec::new();
        if let Some(h) = home {
            if self.current_dir == h {
                return vec![("Home".to_string(), h.to_path_buf())];
            }
            if let Ok(rel) = self.current_dir.strip_prefix(h) {
                out.push(("Home".to_string(), h.to_path_buf()));
                let mut acc = h.to_path_buf();
                for comp in rel.components() {
                    acc.push(comp);
                    out.push((comp.as_os_str().to_string_lossy().into_owned(), acc.clone()));
                }
                return out;
            }
        }
        for d in &places.drives {
            if d.mounted && d.mount_point != Path::new("/") {
                if self.current_dir == d.mount_point {
                    return vec![(d.name.clone(), d.mount_point.clone())];
                }
                if let Ok(rel) = self.current_dir.strip_prefix(&d.mount_point) {
                    out.push((d.name.clone(), d.mount_point.clone()));
                    let mut acc = d.mount_point.clone();
                    for comp in rel.components() {
                        acc.push(comp);
                        out.push((comp.as_os_str().to_string_lossy().into_owned(), acc.clone()));
                    }
                    return out;
                }
            }
        }
        out.push(("/".to_string(), PathBuf::from("/")));
        let mut acc = PathBuf::from("/");
        for comp in self.current_dir.components().skip(1) {
            acc.push(comp);
            out.push((comp.as_os_str().to_string_lossy().into_owned(), acc.clone()));
        }
        out
    }

    pub fn visible_entry(&self, vis_idx: usize) -> Option<&FileEntry> {
        let raw_idx = *self.visible.get(vis_idx)?;
        self.active_entries().get(raw_idx)
    }

    pub fn selected_entries(&self) -> Vec<&FileEntry> {
        let mut out = Vec::new();
        for &vi in &self.selected {
            if let Some(e) = self.visible_entry(vi) {
                out.push(e);
            }
        }
        if out.is_empty() {
            if let Some(c) = self.cursor {
                if let Some(e) = self.visible_entry(c) {
                    out.push(e);
                }
            }
        }
        out
    }

    pub fn selected_trash_entries(&self) -> Vec<TrashEntry> {
        if !self.in_trash() {
            return Vec::new();
        }
        let mut idxs: Vec<usize> = self
            .selected
            .iter()
            .filter_map(|&vi| self.visible.get(vi).copied())
            .collect();
        if idxs.is_empty() {
            if let Some(c) = self.cursor {
                if let Some(&ri) = self.visible.get(c) {
                    idxs.push(ri);
                }
            }
        }
        idxs.into_iter()
            .filter_map(|ri| self.trash_entries.get(ri).cloned())
            .collect()
    }

    pub fn rebuild_visible(&mut self) {
        let q = self.search_input.as_str().trim().to_ascii_lowercase();
        let prev_selected_paths: std::collections::HashSet<PathBuf> = self
            .selected
            .iter()
            .filter_map(|&vi| self.visible_entry(vi))
            .map(|e| e.path.clone())
            .collect();

        self.visible.clear();
        if self.is_global_search_active() {
            let show_dotfiles = self.show_hidden || q.starts_with('.');
            for (i, e) in self.global_search_results.iter().enumerate() {
                if !show_dotfiles && e.is_hidden {
                    continue;
                }
                self.visible.push(i);
            }
        } else {
            for (i, e) in self.raw_entries.iter().enumerate() {
                if !self.in_trash() && !self.show_hidden && e.is_hidden {
                    continue;
                }
                if !q.is_empty() && !e.display_name.to_ascii_lowercase().contains(&q) {
                    continue;
                }
                self.visible.push(i);
            }
        }

        self.selected.clear();
        if !prev_selected_paths.is_empty() {
            for (vi, &ri) in self.visible.iter().enumerate() {
                if let Some(entry) = self.active_entries().get(ri) {
                    if prev_selected_paths.contains(&entry.path) {
                        self.selected.insert(vi);
                    }
                }
            }
        }
        if let Some(c) = self.cursor {
            if c >= self.visible.len() {
                self.cursor = self.visible.len().checked_sub(1);
            }
        }
        if self.cursor.is_none() && !self.visible.is_empty() {
            self.cursor = Some(0);
        }
        self.list_scroll = 0.0;
    }

    fn apply_dir_loaded(&mut self, dir: PathBuf, result: Result<Vec<FileEntry>, String>) {
        if self.location != PaneLocation::Dir(dir) {
            return;
        }
        self.loading = false;
        match result {
            Ok(mut entries) => {
                sort_entries(&mut entries, self.sort_col, self.sort_order);
                self.raw_entries = entries;
                self.error_msg = None;
            }
            Err(msg) => {
                self.raw_entries.clear();
                self.error_msg = Some(msg);
            }
        }
        self.rebuild_visible();
        if let Some(target_name) = self.pending_select_name.take() {
            if let Some(vis_idx) = self
                .visible
                .iter()
                .position(|&ri| self.raw_entries[ri].display_name == target_name)
            {
                self.cursor = Some(vis_idx);
                self.selected.clear();
                self.selected.insert(vis_idx);
                self.selection_anchor = Some(vis_idx);
            }
        }
    }
}

pub struct TabState {
    pub left: PaneState,
    pub right: Option<PaneState>,
    pub active_pane: PaneId,
}

impl TabState {
    pub fn new(initial_dir: PathBuf, home: Option<&Path>) -> Self {
        Self {
            left: PaneState::new(initial_dir, home),
            right: None,
            active_pane: PaneId::Left,
        }
    }

    pub fn is_split(&self) -> bool {
        self.right.is_some()
    }

    pub fn active(&self) -> &PaneState {
        match self.active_pane {
            PaneId::Left => &self.left,
            PaneId::Right => self.right.as_ref().unwrap_or(&self.left),
        }
    }

    pub fn active_mut(&mut self) -> &mut PaneState {
        match self.active_pane {
            PaneId::Left => &mut self.left,
            PaneId::Right => self.right.as_mut().unwrap_or(&mut self.left),
        }
    }

    pub fn pane(&self, id: PaneId) -> Option<&PaneState> {
        match id {
            PaneId::Left => Some(&self.left),
            PaneId::Right => self.right.as_ref(),
        }
    }

    pub fn pane_mut(&mut self, id: PaneId) -> Option<&mut PaneState> {
        match id {
            PaneId::Left => Some(&mut self.left),
            PaneId::Right => self.right.as_mut(),
        }
    }

    pub fn title(&self, home: Option<&Path>) -> String {
        self.active().title(home)
    }
}

pub struct ManagerState {
    pub home: Option<PathBuf>,
    pub data_home_override: Option<PathBuf>,
    pub xbel_override: Option<PathBuf>,
    /// "Add to apps"; None without a home folder
    pub apps: Option<added::Env>,
    /// Adds and removes still running: closing would lose their record.
    apps_running: usize,
    /// Closing was refused once for them; the next close goes through.
    close_warned: bool,
    pub bookmarks_path: Option<PathBuf>,
    pub places: Places,
    pub mime_db: Arc<MimeDb>,
    pub recent_items: Vec<RecentItem>,

    pub tabs: Vec<TabState>,
    pub active_tab: usize,
    pub closed_tabs: Vec<PaneLocation>,

    pub places_scroll: f64,
    pub place_cursor: usize,
    pub focus: ManagerFocus,
    pub preview_open: bool,
    pub preview: PreviewContent,
    pub thumbs: ThumbCache,

    pub clipboard: Option<FileClipboard>,
    pub has_external_file_clipboard: bool,
    pub undo: UndoStack,
    pub inline_bar: Option<InlineBar>,
    pub context_menu: Option<ContextMenuState>,
    /// Anchor position for Menu / Shift+F10 (updated from rendered layout by the window runner).
    pub menu_anchor: Option<(f64, f64)>,
    pub properties: Option<PropertiesInfo>,
    pub active_job: Option<ActiveJobState>,
    pub notice: Option<StatusNotice>,
    pub next_job_id: u64,
    pub should_quit: bool,
}

impl ManagerState {
    pub fn from_system(
        initial_dir: Option<PathBuf>,
        select_path: Option<PathBuf>,
    ) -> (Self, Vec<ManagerEffect>) {
        let home = home_dir();
        let places = Places::load_system();
        let mime_db = Arc::new(MimeDb::load_system());
        let recent = load_recent_files();
        let start = initial_dir
            .filter(|p| p.is_dir())
            .or_else(|| home.clone().filter(|p| p.is_dir()))
            .unwrap_or_else(|| PathBuf::from("/"));
        let (mut state, fx) = Self::new(start, places, mime_db, home, recent, None);
        state.bookmarks_path = gtk_bookmarks_path();
        if let Some(sel) = select_path {
            state.set_pending_select_on_active(&sel);
        }
        (state, fx)
    }

    pub fn new(
        initial_dir: PathBuf,
        places: Places,
        mime_db: Arc<MimeDb>,
        home: Option<PathBuf>,
        recent_items: Vec<RecentItem>,
        data_home_override: Option<PathBuf>,
    ) -> (Self, Vec<ManagerEffect>) {
        let dir = normalize_lexical(&initial_dir);
        let tab = TabState::new(dir.clone(), home.as_deref());
        let win_title = format!("{} - Files", tab.title(home.as_deref()));

        let apps = home
            .clone()
            .map(|h| added::Env::new(h, data_home_override.clone()));
        let state = Self {
            apps,
            apps_running: 0,
            close_warned: false,
            home,
            data_home_override,
            xbel_override: None,
            bookmarks_path: None,
            places,
            mime_db,
            recent_items,
            tabs: vec![tab],
            active_tab: 0,
            closed_tabs: Vec::new(),
            places_scroll: 0.0,
            place_cursor: 0,
            focus: ManagerFocus::FileList,
            preview_open: true,
            preview: PreviewContent::Empty,
            thumbs: ThumbCache::default(),
            clipboard: None,
            has_external_file_clipboard: false,
            undo: UndoStack::new(),
            inline_bar: None,
            context_menu: None,
            menu_anchor: None,
            properties: None,
            active_job: None,
            notice: None,
            next_job_id: 1,
            should_quit: false,
        };
        let effects = vec![
            ManagerEffect::UpdateTitle(win_title),
            ManagerEffect::WatchDirs(vec![dir.clone()]),
            ManagerEffect::LoadDir {
                pane: PaneId::Left,
                tab_idx: 0,
                dir,
            },
        ];
        (state, effects)
    }

    pub fn current_tab(&self) -> &TabState {
        &self.tabs[self.active_tab]
    }

    pub fn current_tab_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active_tab]
    }

    pub fn active_pane(&self) -> &PaneState {
        self.current_tab().active()
    }

    pub fn active_pane_mut(&mut self) -> &mut PaneState {
        self.current_tab_mut().active_mut()
    }

    pub fn is_split(&self) -> bool {
        self.current_tab().is_split()
    }

    pub fn is_cut_path(&self, path: &Path) -> bool {
        self.clipboard
            .as_ref()
            .is_some_and(|c| c.mode == ClipboardMode::Cut && c.paths.iter().any(|p| p == path))
    }

    fn watched_dirs_effect(&self) -> ManagerEffect {
        let mut dirs = Vec::new();
        let tab = self.current_tab();
        if let PaneLocation::Dir(ref d) = tab.left.location {
            dirs.push(d.clone());
        }
        if let Some(ref right) = tab.right {
            if let PaneLocation::Dir(ref d) = right.location {
                if !dirs.contains(d) {
                    dirs.push(d.clone());
                }
            }
        }
        ManagerEffect::WatchDirs(dirs)
    }

    fn window_title_effect(&self) -> ManagerEffect {
        let name = self.current_tab().title(self.home.as_deref());
        ManagerEffect::UpdateTitle(format!("{name} - Files"))
    }

    fn set_pending_select_on_active(&mut self, path: &Path) {
        if let Some(name) = path.file_name() {
            let name_str = name.to_string_lossy().into_owned();
            let pane = self.active_pane_mut();
            if name_str.starts_with('.') {
                pane.show_hidden = true;
            }
            pane.pending_select_name = Some(name_str);
        }
    }

    /// Routes an incoming single-instance IPC request into a new tab (opening a directory, or
    /// opening the parent folder and selecting the requested item).
    pub fn apply_ipc_request(&mut self, req: IpcRequest) -> Vec<ManagerEffect> {
        match req {
            IpcRequest::OpenTab { path: None } => {
                let loc = self.home.clone().map(PaneLocation::Dir);
                self.new_tab(loc)
            }
            IpcRequest::OpenTab { path: Some(path) } => {
                if path.is_file() {
                    let parent = path
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("/"))
                        .to_path_buf();
                    let fx = self.new_tab(Some(PaneLocation::Dir(parent)));
                    self.set_pending_select_on_active(&path);
                    fx
                } else {
                    self.new_tab(Some(PaneLocation::Dir(path)))
                }
            }
            IpcRequest::Select { path } => {
                let parent = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("/"))
                    .to_path_buf();
                let fx = self.new_tab(Some(PaneLocation::Dir(parent)));
                self.set_pending_select_on_active(&path);
                fx
            }
        }
    }

    /* ---- Tab and Split View controls ---- */

    pub fn new_tab(&mut self, location: Option<PaneLocation>) -> Vec<ManagerEffect> {
        self.dismiss_popups();
        let target_loc =
            location.unwrap_or_else(|| PaneLocation::Dir(self.active_pane().current_dir.clone()));
        let base_dir = match &target_loc {
            PaneLocation::Dir(d) => d.clone(),
            _ => self.home.clone().unwrap_or_else(|| PathBuf::from("/")),
        };
        let tab = TabState::new(base_dir, self.home.as_deref());
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.focus = ManagerFocus::FileList;
        let mut fx = self.enter_location_in_pane(self.active_tab, PaneId::Left, target_loc);
        fx.push(self.window_title_effect());
        fx.push(self.watched_dirs_effect());
        fx
    }

    pub fn close_tab(&mut self, idx: usize) -> Vec<ManagerEffect> {
        self.dismiss_popups();
        if self.tabs.len() <= 1 {
            return self.request_quit();
        }
        if idx >= self.tabs.len() {
            return Vec::new();
        }
        let removed = self.tabs.remove(idx);
        self.closed_tabs.push(removed.active().location.clone());
        if self.closed_tabs.len() > 20 {
            self.closed_tabs.remove(0);
        }
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
        let mut fx = self.refresh_preview_effect();
        fx.push(self.window_title_effect());
        fx.push(self.watched_dirs_effect());
        fx
    }

    pub fn reopen_closed_tab(&mut self) -> Vec<ManagerEffect> {
        let Some(loc) = self.closed_tabs.pop() else {
            return Vec::new();
        };
        self.new_tab(Some(loc))
    }

    pub fn select_tab(&mut self, idx: usize) -> Vec<ManagerEffect> {
        if idx >= self.tabs.len() || idx == self.active_tab {
            return Vec::new();
        }
        self.dismiss_popups();
        self.active_tab = idx;
        self.focus = ManagerFocus::FileList;
        let mut fx = self.refresh_active_tab_panes();
        fx.push(self.window_title_effect());
        fx.push(self.watched_dirs_effect());
        fx
    }

    pub fn cycle_tab(&mut self, forward: bool) -> Vec<ManagerEffect> {
        if self.tabs.len() <= 1 {
            return Vec::new();
        }
        let next = if forward {
            (self.active_tab + 1) % self.tabs.len()
        } else {
            (self.active_tab + self.tabs.len() - 1) % self.tabs.len()
        };
        self.select_tab(next)
    }

    pub fn toggle_split_view(&mut self) -> Vec<ManagerEffect> {
        self.dismiss_popups();
        let tab_idx = self.active_tab;
        if self.tabs[tab_idx].right.is_some() {
            self.tabs[tab_idx].right = None;
            self.tabs[tab_idx].active_pane = PaneId::Left;
            let mut fx = self.refresh_preview_effect();
            fx.push(self.window_title_effect());
            fx.push(self.watched_dirs_effect());
            return fx;
        }

        let start_dir = self.tabs[tab_idx].left.current_dir.clone();
        let right = PaneState::new(start_dir.clone(), self.home.as_deref());
        self.tabs[tab_idx].right = Some(right);
        self.tabs[tab_idx].active_pane = PaneId::Right;
        self.focus = ManagerFocus::FileList;

        vec![
            ManagerEffect::LoadDir {
                pane: PaneId::Right,
                tab_idx,
                dir: start_dir,
            },
            self.window_title_effect(),
            self.watched_dirs_effect(),
        ]
    }

    pub fn focus_pane(&mut self, pane: PaneId) -> Vec<ManagerEffect> {
        let tab = self.current_tab_mut();
        if pane == PaneId::Right && tab.right.is_none() {
            return Vec::new();
        }
        if tab.active_pane == pane {
            return Vec::new();
        }
        tab.active_pane = pane;
        let mut fx = self.refresh_preview_effect();
        fx.push(self.window_title_effect());
        fx
    }

    pub fn switch_active_pane(&mut self) -> Vec<ManagerEffect> {
        if !self.is_split() {
            return Vec::new();
        }
        let other = self.current_tab().active_pane.other();
        self.focus_pane(other)
    }

    /* ---- Navigation ---- */

    pub fn navigate_to(&mut self, dir: PathBuf) -> Vec<ManagerEffect> {
        let tab_idx = self.active_tab;
        let pane_id = self.current_tab().active_pane;
        self.navigate_pane_to(tab_idx, pane_id, dir)
    }

    pub fn navigate_pane_to(
        &mut self,
        tab_idx: usize,
        pane_id: PaneId,
        dir: PathBuf,
    ) -> Vec<ManagerEffect> {
        self.dismiss_popups();
        let norm = normalize_lexical(&dir);
        let Some(pane) = self.tabs[tab_idx].pane_mut(pane_id) else {
            return Vec::new();
        };
        if pane.location == PaneLocation::Dir(norm.clone()) && !pane.loading {
            return Vec::new();
        }
        let prev = pane.location.clone();
        pane.back_stack.push(prev);
        pane.forward_stack.clear();
        let mut fx = self.enter_location_in_pane(tab_idx, pane_id, PaneLocation::Dir(norm));
        if tab_idx == self.active_tab {
            fx.push(self.window_title_effect());
            fx.push(self.watched_dirs_effect());
        }
        fx
    }

    pub fn open_place(&mut self, target: ManagerPlaceTarget) -> Vec<ManagerEffect> {
        self.dismiss_popups();
        let tab_idx = self.active_tab;
        let pane_id = self.current_tab().active_pane;
        match target {
            ManagerPlaceTarget::Recent => {
                self.navigate_special(tab_idx, pane_id, PaneLocation::Recent)
            }
            ManagerPlaceTarget::Trash => {
                self.navigate_special(tab_idx, pane_id, PaneLocation::Trash)
            }
            ManagerPlaceTarget::Folder(i) => {
                if let Some(f) = self.places.folders.get(i) {
                    self.navigate_pane_to(tab_idx, pane_id, f.path.clone())
                } else {
                    Vec::new()
                }
            }
            ManagerPlaceTarget::Drive(i) => {
                if let Some(d) = self.places.drives.get(i).cloned() {
                    if !d.mounted {
                        self.notice = Some(StatusNotice {
                            message: format!("Mounting {}...", d.name),
                            can_undo: false,
                            is_error: false,
                        });
                        vec![ManagerEffect::MountDrive(d)]
                    } else {
                        self.navigate_pane_to(tab_idx, pane_id, d.mount_point)
                    }
                } else {
                    Vec::new()
                }
            }
        }
    }

    pub fn open_place_in_new_tab(&mut self, target: ManagerPlaceTarget) -> Vec<ManagerEffect> {
        let loc = match target {
            ManagerPlaceTarget::Recent => PaneLocation::Recent,
            ManagerPlaceTarget::Trash => PaneLocation::Trash,
            ManagerPlaceTarget::Folder(i) => {
                let Some(f) = self.places.folders.get(i) else {
                    return Vec::new();
                };
                PaneLocation::Dir(f.path.clone())
            }
            ManagerPlaceTarget::Drive(i) => {
                let Some(d) = self.places.drives.get(i).cloned() else {
                    return Vec::new();
                };
                if !d.mounted {
                    self.notice = Some(StatusNotice {
                        message: format!("Mounting {}...", d.name),
                        can_undo: false,
                        is_error: false,
                    });
                    return vec![ManagerEffect::MountDrive(d)];
                }
                PaneLocation::Dir(d.mount_point)
            }
        };
        self.new_tab(Some(loc))
    }

    fn navigate_special(
        &mut self,
        tab_idx: usize,
        pane_id: PaneId,
        loc: PaneLocation,
    ) -> Vec<ManagerEffect> {
        let Some(pane) = self.tabs[tab_idx].pane_mut(pane_id) else {
            return Vec::new();
        };
        if pane.location == loc {
            return Vec::new();
        }
        let prev = pane.location.clone();
        pane.back_stack.push(prev);
        pane.forward_stack.clear();
        let mut fx = self.enter_location_in_pane(tab_idx, pane_id, loc);
        if tab_idx == self.active_tab {
            fx.push(self.window_title_effect());
            fx.push(self.watched_dirs_effect());
        }
        fx
    }

    pub fn go_back(&mut self) -> Vec<ManagerEffect> {
        self.dismiss_popups();
        let tab_idx = self.active_tab;
        let pane_id = self.current_tab().active_pane;
        let Some(pane) = self.tabs[tab_idx].pane_mut(pane_id) else {
            return Vec::new();
        };
        let Some(prev) = pane.back_stack.pop() else {
            return Vec::new();
        };
        let cur = pane.location.clone();
        pane.forward_stack.push(cur);
        let mut fx = self.enter_location_in_pane(tab_idx, pane_id, prev);
        fx.push(self.window_title_effect());
        fx.push(self.watched_dirs_effect());
        fx
    }

    pub fn go_forward(&mut self) -> Vec<ManagerEffect> {
        self.dismiss_popups();
        let tab_idx = self.active_tab;
        let pane_id = self.current_tab().active_pane;
        let Some(pane) = self.tabs[tab_idx].pane_mut(pane_id) else {
            return Vec::new();
        };
        let Some(next) = pane.forward_stack.pop() else {
            return Vec::new();
        };
        let cur = pane.location.clone();
        pane.back_stack.push(cur);
        let mut fx = self.enter_location_in_pane(tab_idx, pane_id, next);
        fx.push(self.window_title_effect());
        fx.push(self.watched_dirs_effect());
        fx
    }

    pub fn go_up(&mut self) -> Vec<ManagerEffect> {
        let parent = match &self.active_pane().location {
            PaneLocation::Dir(d) => d.parent().map(Path::to_path_buf),
            _ => None,
        };
        match parent {
            Some(p) => self.navigate_to(p),
            None => Vec::new(),
        }
    }

    fn enter_location_in_pane(
        &mut self,
        tab_idx: usize,
        pane_id: PaneId,
        loc: PaneLocation,
    ) -> Vec<ManagerEffect> {
        let home = self.home.clone();
        let mime_db = Arc::clone(&self.mime_db);
        let data_home = self.data_home_override.clone();
        let recent_items = self.recent_items.clone();

        let Some(pane) = self.tabs[tab_idx].pane_mut(pane_id) else {
            return Vec::new();
        };
        let had_global_search = pane.search_scope == SearchScope::All || pane.global_search_loading;
        pane.error_msg = None;
        pane.path_editing = false;
        pane.search_input.clear();
        pane.search_scope = SearchScope::Folder;
        pane.clear_global_search();
        pane.selected.clear();
        pane.cursor = None;
        pane.selection_anchor = None;
        pane.list_scroll = 0.0;
        pane.trash_entries.clear();

        let mut fx = match loc {
            PaneLocation::Recent => {
                pane.location = PaneLocation::Recent;
                pane.loading = false;
                pane.raw_entries = recent_items
                    .iter()
                    .filter_map(|item| {
                        entry_from_recent(
                            item.path.clone(),
                            home.as_deref(),
                            &mime_db,
                            item.modified_secs,
                        )
                    })
                    .collect();
                pane.rebuild_visible();
                self.refresh_preview_effect()
            }
            PaneLocation::Trash => {
                pane.location = PaneLocation::Trash;
                pane.loading = false;
                let trashed = list_trash(data_home.as_deref());
                pane.raw_entries = trashed
                    .iter()
                    .map(|t| trash_entry_to_file_entry(t, home.as_deref(), &mime_db))
                    .collect();
                pane.trash_entries = trashed;
                pane.rebuild_visible();
                self.refresh_preview_effect()
            }
            PaneLocation::Dir(dir) => {
                pane.location = PaneLocation::Dir(dir.clone());
                pane.current_dir = dir.clone();
                pane.loading = true;
                pane.raw_entries.clear();
                pane.visible.clear();
                pane.sync_path_input(home.as_deref());
                if tab_idx == self.active_tab && pane_id == self.tabs[tab_idx].active_pane {
                    self.preview = PreviewContent::Empty;
                }
                vec![
                    ManagerEffect::ClearPreview,
                    ManagerEffect::LoadDir {
                        pane: pane_id,
                        tab_idx,
                        dir,
                    },
                ]
            }
        };
        if had_global_search {
            fx.insert(0, ManagerEffect::CancelGlobalSearch { pane: pane_id });
        }
        if tab_idx == self.active_tab
            && pane_id == self.tabs[tab_idx].active_pane
            && matches!(self.focus, ManagerFocus::PathEdit | ManagerFocus::Search)
        {
            self.focus = ManagerFocus::FileList;
        }
        fx
    }

    pub fn apply_dir_loaded(
        &mut self,
        tab_idx: usize,
        pane_id: PaneId,
        dir: PathBuf,
        result: Result<Vec<FileEntry>, String>,
    ) -> Vec<ManagerEffect> {
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return Vec::new();
        };
        let Some(pane) = tab.pane_mut(pane_id) else {
            return Vec::new();
        };
        pane.apply_dir_loaded(dir, result);
        if tab_idx == self.active_tab && pane_id == self.tabs[tab_idx].active_pane {
            self.refresh_preview_effect()
        } else {
            Vec::new()
        }
    }

    pub fn apply_preview_loaded(&mut self, content: PreviewContent) {
        self.preview = content;
    }

    pub fn refresh_active_tab_panes(&mut self) -> Vec<ManagerEffect> {
        let tab_idx = self.active_tab;
        let mut fx = Vec::new();
        for pane_id in [PaneId::Left, PaneId::Right] {
            let loc = self.tabs[tab_idx].pane(pane_id).map(|p| p.location.clone());
            match loc {
                Some(PaneLocation::Dir(dir)) => {
                    if let Some(p) = self.tabs[tab_idx].pane_mut(pane_id) {
                        p.loading = true;
                    }
                    fx.push(ManagerEffect::LoadDir {
                        pane: pane_id,
                        tab_idx,
                        dir,
                    });
                }
                Some(PaneLocation::Trash) => {
                    let trashed = list_trash(self.data_home_override.as_deref());
                    let home = self.home.clone();
                    let mime_db = Arc::clone(&self.mime_db);
                    if let Some(p) = self.tabs[tab_idx].pane_mut(pane_id) {
                        p.raw_entries = trashed
                            .iter()
                            .map(|t| trash_entry_to_file_entry(t, home.as_deref(), &mime_db))
                            .collect();
                        p.trash_entries = trashed;
                        p.rebuild_visible();
                    }
                }
                Some(PaneLocation::Recent) => {
                    let home = self.home.clone();
                    let mime_db = Arc::clone(&self.mime_db);
                    let recent = self.recent_items.clone();
                    if let Some(p) = self.tabs[tab_idx].pane_mut(pane_id) {
                        p.raw_entries = recent
                            .iter()
                            .filter_map(|item| {
                                entry_from_recent(
                                    item.path.clone(),
                                    home.as_deref(),
                                    &mime_db,
                                    item.modified_secs,
                                )
                            })
                            .collect();
                        p.rebuild_visible();
                    }
                }
                None => {}
            }
        }
        fx.extend(self.refresh_preview_effect());
        fx
    }

    pub fn refresh_dirs(&mut self, dirs: &[PathBuf]) -> Vec<ManagerEffect> {
        let mut fx = Vec::new();
        let tab_idx = self.active_tab;
        for pane_id in [PaneId::Left, PaneId::Right] {
            let loc = self.tabs[tab_idx].pane(pane_id).map(|p| p.location.clone());
            match loc {
                Some(PaneLocation::Dir(d)) if dirs.is_empty() || dirs.contains(&d) => {
                    fx.push(ManagerEffect::LoadDir {
                        pane: pane_id,
                        tab_idx,
                        dir: d,
                    });
                }
                Some(PaneLocation::Trash) => {
                    let trashed = list_trash(self.data_home_override.as_deref());
                    let home = self.home.clone();
                    let mime_db = Arc::clone(&self.mime_db);
                    if let Some(p) = self.tabs[tab_idx].pane_mut(pane_id) {
                        p.raw_entries = trashed
                            .iter()
                            .map(|t| trash_entry_to_file_entry(t, home.as_deref(), &mime_db))
                            .collect();
                        p.trash_entries = trashed;
                        p.rebuild_visible();
                    }
                }
                _ => {}
            }
        }
        fx
    }

    /* ---- Selection, sorting, search, preview, hidden ---- */

    pub fn click_row(
        &mut self,
        pane_id: PaneId,
        vis_idx: usize,
        mods: KeyMods,
    ) -> Vec<ManagerEffect> {
        self.context_menu = None;
        let mut fx = self.focus_pane(pane_id);
        self.focus = ManagerFocus::FileList;
        let pane = self.active_pane_mut();
        if vis_idx >= pane.visible.len() {
            return fx;
        }
        if mods.shift {
            let anchor = pane.selection_anchor.unwrap_or(vis_idx);
            let (lo, hi) = if anchor <= vis_idx {
                (anchor, vis_idx)
            } else {
                (vis_idx, anchor)
            };
            pane.selected.clear();
            for i in lo..=hi {
                pane.selected.insert(i);
            }
            pane.cursor = Some(vis_idx);
        } else if mods.ctrl {
            if !pane.selected.remove(&vis_idx) {
                pane.selected.insert(vis_idx);
            }
            pane.cursor = Some(vis_idx);
            pane.selection_anchor = Some(vis_idx);
        } else {
            pane.selected.clear();
            pane.selected.insert(vis_idx);
            pane.cursor = Some(vis_idx);
            pane.selection_anchor = Some(vis_idx);
        }
        fx.extend(self.refresh_preview_effect());
        fx
    }

    pub fn activate_row(&mut self, pane_id: PaneId, vis_idx: usize) -> Vec<ManagerEffect> {
        let mut fx = self.focus_pane(pane_id);
        let in_trash = self.active_pane().in_trash();
        let Some(entry) = self.active_pane().visible_entry(vis_idx).cloned() else {
            return fx;
        };
        if in_trash {
            // Never execute trashed files directly; show properties or hint to Restore.
            self.notice = Some(StatusNotice {
                message: "Restore items from Trash before opening them".to_string(),
                can_undo: false,
                is_error: false,
            });
            return fx;
        }
        if entry.is_dir {
            fx.extend(self.navigate_to(entry.path));
            return fx;
        }
        if let Some(apps) = &self.apps {
            match added::should_ask(apps, &entry.path) {
                Ok(false) => {}
                Ok(true) => {
                    self.inline_bar = Some(InlineBar::RunOrAdd { file: entry.path });
                    self.focus = ManagerFocus::FileList;
                    return fx;
                }
                Err(e) => {
                    self.error_notice(e);
                    return fx;
                }
            }
        }
        fx.extend(self.open_file(entry.path));
        fx
    }

    fn open_file(&mut self, path: PathBuf) -> Vec<ManagerEffect> {
        // Record opened file in recently-used.xbel (isolated in tests when override set).
        if let Some(xbel) = self
            .xbel_override
            .clone()
            .or_else(|| self.data_home_override.is_none().then(xbel_path).flatten())
        {
            let _ = record_recent_files(
                &xbel,
                std::slice::from_ref(&path),
                &self.mime_db,
                "infynitae-files",
            );
        }
        vec![ManagerEffect::OpenFile(path)]
    }

    fn error_notice(&mut self, message: String) {
        self.notice = Some(StatusNotice {
            message,
            can_undo: false,
            is_error: true,
        });
    }

    /* ---- Add to apps ---- */

    fn add_to_apps(&mut self, file: PathBuf, move_it: bool) -> Vec<ManagerEffect> {
        self.inline_bar = None;
        self.focus = ManagerFocus::FileList;
        self.notice = Some(StatusNotice {
            message: format!("Adding {} to apps", added::name_of(&file)),
            can_undo: false,
            is_error: false,
        });
        self.start_apps(ManagerEffect::AddToApps { file, move_it })
    }

    fn start_apps(&mut self, effect: ManagerEffect) -> Vec<ManagerEffect> {
        self.apps_running += 1;
        self.close_warned = false;
        vec![effect]
    }

    /// The menu row for a single file that is in the apps, or can be put there.
    fn apps_menu_row(&self, selected: &[PathBuf]) -> Option<(&'static str, ContextMenuAction)> {
        let ([file], Some(apps)) = (selected, &self.apps) else {
            return None;
        };
        if file.is_dir() {
            None
        } else if apps.is_added(file) {
            Some(("Remove from apps", ContextMenuAction::RemoveFromApps))
        } else {
            added::kind_of(file)
                .is_some_and(|kind| apps.offers(kind, file))
                .then_some(("Add to apps", ContextMenuAction::AddToApps))
        }
    }

    /// The bar's other answer: "Move and add", or "Add to apps" instead of running.
    pub fn alternate_inline_bar(&mut self) -> Vec<ManagerEffect> {
        match self.inline_bar.clone() {
            Some(InlineBar::AddAppImage { file }) => self.add_to_apps(file, true),
            Some(InlineBar::RunOrAdd { file }) => {
                self.remember_asked(&file);
                self.add_to_apps(file, false)
            }
            _ => Vec::new(),
        }
    }

    fn remember_asked(&mut self, file: &Path) {
        if let Some(apps) = &self.apps {
            if let Err(e) = added::remember_asked(apps, file) {
                self.error_notice(e);
            }
        }
    }

    /// An add or remove of `file` ended.
    pub fn apply_apps_finished(
        &mut self,
        file: &Path,
        result: Result<added::Done, String>,
    ) -> Vec<ManagerEffect> {
        self.apps_running = self.apps_running.saturating_sub(1);
        let mut dirs: Vec<PathBuf> = file.parent().map(Path::to_path_buf).into_iter().collect();
        match result {
            Ok(done) => {
                // moved to ~/Applications
                dirs.extend(
                    done.file
                        .parent()
                        .filter(|_| done.file != file)
                        .map(Path::to_path_buf),
                );
                self.notice = Some(StatusNotice {
                    message: done.message,
                    can_undo: false,
                    is_error: false,
                });
            }
            Err(e) => self.error_notice(e),
        }
        self.refresh_dirs(&dirs)
    }

    /// Launcher entries follow files Files itself moved.
    fn follow_apps<'a>(&mut self, moves: impl IntoIterator<Item = (&'a Path, &'a Path)>) {
        let Some(apps) = &self.apps else {
            return;
        };
        let errors: Vec<String> = moves
            .into_iter()
            .filter_map(|(from, to)| added::follow(apps, from, to).err())
            .collect();
        if let Some(e) = errors.into_iter().next() {
            self.error_notice(e);
        }
    }

    pub fn set_sort(&mut self, pane_id: PaneId, col: SortColumn) -> Vec<ManagerEffect> {
        let mut fx = self.focus_pane(pane_id);
        let pane = self.active_pane_mut();
        if pane.sort_col == col {
            pane.sort_order = pane.sort_order.flip();
        } else {
            pane.sort_col = col;
            pane.sort_order = match col {
                SortColumn::Name => SortOrder::Asc,
                SortColumn::Modified | SortColumn::Size => SortOrder::Desc,
            };
        }
        if pane.is_global_search_active() {
            sort_entries(
                &mut pane.global_search_results,
                pane.sort_col,
                pane.sort_order,
            );
        } else if !pane.in_recent() && !pane.in_trash() {
            sort_entries(&mut pane.raw_entries, pane.sort_col, pane.sort_order);
        }
        pane.rebuild_visible();
        fx.extend(self.refresh_preview_effect());
        fx
    }

    pub fn toggle_search_scope(&mut self) -> Vec<ManagerEffect> {
        let pane_id = self.current_tab().active_pane;
        let next = match self.active_pane().search_scope {
            SearchScope::Folder => SearchScope::All,
            SearchScope::All => SearchScope::Folder,
        };
        let pane = self.active_pane_mut();
        pane.search_scope = next;
        if next == SearchScope::Folder {
            pane.clear_global_search();
            pane.rebuild_visible();
            let mut fx = vec![ManagerEffect::CancelGlobalSearch { pane: pane_id }];
            fx.extend(self.refresh_preview_effect());
            fx
        } else if pane.search_input.as_str().trim().is_empty() {
            self.focus = ManagerFocus::Search;
            Vec::new()
        } else {
            self.on_search_query_changed()
        }
    }

    pub fn clear_search(&mut self) -> Vec<ManagerEffect> {
        let pane_id = self.current_tab().active_pane;
        let was_all = self.active_pane().search_scope == SearchScope::All
            || self.active_pane().global_search_loading;
        let pane = self.active_pane_mut();
        pane.search_input.clear();
        pane.clear_global_search();
        pane.rebuild_visible();
        self.focus = ManagerFocus::FileList;
        let mut fx = Vec::new();
        if was_all {
            fx.push(ManagerEffect::CancelGlobalSearch { pane: pane_id });
        }
        fx.extend(self.refresh_preview_effect());
        fx
    }

    fn on_search_query_changed(&mut self) -> Vec<ManagerEffect> {
        let tab_idx = self.active_tab;
        let pane_id = self.current_tab().active_pane;
        if self.active_pane().search_scope == SearchScope::All {
            let query = self.active_pane().search_input.as_str().trim().to_string();
            let pane = self.active_pane_mut();
            if query.is_empty() {
                pane.clear_global_search();
                pane.rebuild_visible();
                let mut fx = vec![ManagerEffect::CancelGlobalSearch { pane: pane_id }];
                fx.extend(self.refresh_preview_effect());
                fx
            } else {
                pane.global_search_loading = true;
                pane.global_search_error = None;
                pane.global_search_results.clear();
                pane.global_search_truncated = false;
                pane.rebuild_visible();
                self.preview = PreviewContent::Empty;
                vec![
                    ManagerEffect::ClearPreview,
                    ManagerEffect::RunGlobalSearch {
                        pane: pane_id,
                        tab_idx,
                        query,
                    },
                ]
            }
        } else {
            self.active_pane_mut().rebuild_visible();
            self.refresh_preview_effect()
        }
    }

    pub fn apply_global_search_loaded(
        &mut self,
        tab_idx: usize,
        pane_id: PaneId,
        query: String,
        result: Result<SearchResult, String>,
    ) -> Vec<ManagerEffect> {
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return Vec::new();
        };
        let Some(pane) = tab.pane_mut(pane_id) else {
            return Vec::new();
        };
        if pane.search_scope != SearchScope::All || pane.search_input.as_str().trim() != query {
            return Vec::new();
        }
        pane.global_search_loading = false;
        match result {
            Ok(mut res) => {
                sort_entries(&mut res.entries, pane.sort_col, pane.sort_order);
                pane.global_search_results = res.entries;
                pane.global_search_truncated = res.truncated;
                pane.global_search_error = None;
            }
            Err(err) => {
                pane.global_search_results.clear();
                pane.global_search_truncated = false;
                pane.global_search_error = Some(err);
            }
        }
        pane.rebuild_visible();
        if tab_idx == self.active_tab && pane_id == self.tabs[tab_idx].active_pane {
            self.refresh_preview_effect()
        } else {
            Vec::new()
        }
    }

    pub fn is_bookmarked(&self, path: &Path) -> bool {
        let norm = normalize_lexical(path);
        self.places
            .folders
            .iter()
            .any(|f| f.is_bookmark && normalize_lexical(&f.path) == norm)
    }

    pub fn is_builtin_place(&self, path: &Path) -> bool {
        let norm = normalize_lexical(path);
        self.places
            .folders
            .iter()
            .any(|f| !f.is_bookmark && normalize_lexical(&f.path) == norm)
    }

    pub fn add_bookmark(&mut self, dir: PathBuf) {
        let norm = normalize_lexical(&dir);
        if !norm.is_dir() {
            self.notice = Some(StatusNotice {
                message: format!("Cannot bookmark {}: not a folder", norm.display()),
                can_undo: false,
                is_error: true,
            });
            return;
        }
        if self.is_builtin_place(&norm) {
            self.notice = Some(StatusNotice {
                message: "Folder is already in Places".to_string(),
                can_undo: false,
                is_error: false,
            });
            return;
        }
        if self.is_bookmarked(&norm) {
            self.notice = Some(StatusNotice {
                message: "Folder is already bookmarked".to_string(),
                can_undo: false,
                is_error: false,
            });
            return;
        }
        if let Some(ref bm_file) = self.bookmarks_path {
            if let Err(e) = add_gtk_bookmark(bm_file, &norm, None) {
                self.notice = Some(StatusNotice {
                    message: format!("Cannot save bookmark: {e}"),
                    can_undo: false,
                    is_error: true,
                });
                return;
            }
        }
        let name = norm
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| norm.to_string_lossy().into_owned());
        self.places.folders.push(FolderPlace {
            name: name.clone(),
            path: norm,
            is_home: false,
            is_bookmark: true,
        });
        self.notice = Some(StatusNotice {
            message: format!("Bookmarked \"{name}\""),
            can_undo: false,
            is_error: false,
        });
    }

    pub fn remove_bookmark(&mut self, dir: &Path) {
        let norm = normalize_lexical(dir);
        if let Some(ref bm_file) = self.bookmarks_path {
            if let Err(e) = remove_gtk_bookmark(bm_file, &norm) {
                self.notice = Some(StatusNotice {
                    message: format!("Cannot update bookmarks: {e}"),
                    can_undo: false,
                    is_error: true,
                });
                return;
            }
        }
        let removed_name = self
            .places
            .folders
            .iter()
            .find(|f| f.is_bookmark && normalize_lexical(&f.path) == norm)
            .map(|f| f.name.clone());
        self.places
            .folders
            .retain(|f| !(f.is_bookmark && normalize_lexical(&f.path) == norm));
        let total_places = 2 + self.places.folders.len() + self.places.drives.len();
        if self.place_cursor >= total_places {
            self.place_cursor = total_places.saturating_sub(1);
        }
        if let Some(name) = removed_name {
            self.notice = Some(StatusNotice {
                message: format!("Removed bookmark \"{name}\""),
                can_undo: false,
                is_error: false,
            });
        }
    }

    pub fn toggle_hidden(&mut self) -> Vec<ManagerEffect> {
        let pane = self.active_pane_mut();
        pane.show_hidden = !pane.show_hidden;
        pane.rebuild_visible();
        self.refresh_preview_effect()
    }

    pub fn set_view_mode(&mut self, mode: ViewMode) -> Vec<ManagerEffect> {
        let pane = self.active_pane_mut();
        if pane.view_mode != mode {
            pane.view_mode = mode;
            pane.list_scroll = 0.0;
        }
        Vec::new()
    }

    pub fn toggle_view_mode(&mut self) -> Vec<ManagerEffect> {
        let next = match self.active_pane().view_mode {
            ViewMode::List => ViewMode::Grid,
            ViewMode::Grid => ViewMode::List,
        };
        self.set_view_mode(next)
    }

    pub fn toggle_preview(&mut self) -> Vec<ManagerEffect> {
        self.preview_open = !self.preview_open;
        if self.preview_open {
            self.refresh_preview_effect()
        } else {
            vec![ManagerEffect::ClearPreview]
        }
    }

    pub fn start_path_edit(&mut self) {
        self.dismiss_popups();
        let home = self.home.clone();
        let pane = self.active_pane_mut();
        pane.sync_path_input(home.as_deref());
        pane.path_input.select_all();
        pane.path_editing = true;
        self.focus = ManagerFocus::PathEdit;
    }

    /* ---- File operations: copy, cut, paste, rename, new folder/file, trash, delete, undo ---- */

    pub fn copy_or_cut_selected(&mut self, mode: ClipboardMode) -> Vec<ManagerEffect> {
        self.context_menu = None;
        if self.active_pane().in_trash() {
            self.notice = Some(StatusNotice {
                message: "Restore items from Trash first".to_string(),
                can_undo: false,
                is_error: false,
            });
            return Vec::new();
        }
        let paths: Vec<PathBuf> = self
            .active_pane()
            .selected_entries()
            .into_iter()
            .map(|e| e.path.clone())
            .collect();
        if paths.is_empty() {
            return Vec::new();
        }
        let verb = match mode {
            ClipboardMode::Copy => "Copied",
            ClipboardMode::Cut => "Cut",
        };
        let label = if paths.len() == 1 {
            format!(
                "{verb} {}",
                paths[0]
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            )
        } else {
            format!("{verb} {} items", paths.len())
        };
        self.clipboard = Some(FileClipboard {
            mode,
            paths: paths.clone(),
        });
        self.notice = Some(StatusNotice {
            message: label,
            can_undo: false,
            is_error: false,
        });
        vec![ManagerEffect::SetFileClipboard { mode, paths }]
    }

    pub fn paste_into_active(&mut self) -> Vec<ManagerEffect> {
        let Some(cb) = self.clipboard.clone() else {
            return Vec::new();
        };
        self.start_paste_job(cb.mode, cb.paths)
    }

    pub fn start_paste_job(
        &mut self,
        mode: ClipboardMode,
        sources: Vec<PathBuf>,
    ) -> Vec<ManagerEffect> {
        self.context_menu = None;
        if sources.is_empty() {
            return Vec::new();
        }
        let dest_dir = match &self.active_pane().location {
            PaneLocation::Dir(d) => d.clone(),
            _ => {
                self.notice = Some(StatusNotice {
                    message: "Open a folder to paste files".to_string(),
                    can_undo: false,
                    is_error: true,
                });
                return Vec::new();
            }
        };
        if self.active_job.is_some() {
            self.notice = Some(StatusNotice {
                message: "Wait for the current transfer to finish".to_string(),
                can_undo: false,
                is_error: true,
            });
            return Vec::new();
        }

        let id = self.next_job_id;
        self.next_job_id += 1;
        let kind = match mode {
            ClipboardMode::Copy => JobKind::Copy,
            ClipboardMode::Cut => JobKind::Move,
        };
        let spec = JobSpec {
            id,
            kind,
            sources,
            dest_dir: dest_dir.clone(),
            force_cross_fs: false,
            dest_fs_override: None,
        };
        self.active_job = Some(ActiveJobState {
            id,
            kind,
            dest_dir,
            progress: JobProgress::default(),
            paused: false,
            conflict: None,
        });
        vec![ManagerEffect::StartJob(spec)]
    }

    pub fn start_drop_transfer(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        copy: bool,
    ) -> Vec<ManagerEffect> {
        self.context_menu = None;
        if crate::manager::dnd::is_noop_drop(&sources, &dest) {
            return Vec::new();
        }
        if self.active_job.is_some() {
            self.notice = Some(StatusNotice {
                message: "Wait for the current transfer to finish".to_string(),
                can_undo: false,
                is_error: true,
            });
            return Vec::new();
        }

        let id = self.next_job_id;
        self.next_job_id += 1;
        let kind = if copy { JobKind::Copy } else { JobKind::Move };
        let spec = JobSpec {
            id,
            kind,
            sources,
            dest_dir: dest.clone(),
            force_cross_fs: false,
            dest_fs_override: None,
        };
        self.active_job = Some(ActiveJobState {
            id,
            kind,
            dest_dir: dest,
            progress: JobProgress::default(),
            paused: false,
            conflict: None,
        });
        vec![ManagerEffect::StartJob(spec)]
    }

    pub fn apply_job_progress(&mut self, id: u64, progress: JobProgress) {
        if let Some(ref mut job) = self.active_job {
            if job.id == id {
                job.progress = progress;
            }
        }
    }

    pub fn apply_job_conflict(
        &mut self,
        id: u64,
        info: ConflictInfo,
        reply: mpsc::Sender<ConflictAnswer>,
    ) {
        if let Some(ref mut job) = self.active_job {
            if job.id == id {
                job.conflict = Some(ConflictPromptState {
                    info,
                    reply,
                    apply_to_all: false,
                });
            }
        }
    }

    pub fn toggle_conflict_apply_to_all(&mut self) {
        if let Some(ref mut job) = self.active_job {
            if let Some(ref mut c) = job.conflict {
                c.apply_to_all = !c.apply_to_all;
            }
        }
    }

    pub fn answer_conflict(&mut self, choice: ConflictChoice) {
        if let Some(ref mut job) = self.active_job {
            if let Some(c) = job.conflict.take() {
                let _ = c.reply.send(ConflictAnswer {
                    choice,
                    apply_to_all: c.apply_to_all,
                });
            }
        }
    }

    pub fn toggle_pause_active_job(&mut self) -> Vec<ManagerEffect> {
        let Some(ref mut job) = self.active_job else {
            return Vec::new();
        };
        job.paused = !job.paused;
        vec![ManagerEffect::SetActiveJobPaused(job.paused)]
    }

    pub fn cancel_active_job(&mut self) -> Vec<ManagerEffect> {
        if let Some(ref mut job) = self.active_job {
            if let Some(c) = job.conflict.take() {
                let _ = c.reply.send(ConflictAnswer {
                    choice: ConflictChoice::Cancel,
                    apply_to_all: false,
                });
            }
        }
        vec![ManagerEffect::CancelActiveJob]
    }

    pub fn apply_job_finished(&mut self, outcome: JobOutcome) -> Vec<ManagerEffect> {
        if self.active_job.as_ref().is_some_and(|j| j.id == outcome.id) {
            self.active_job = None;
        }
        let mut refresh_dirs = vec![outcome.dest_dir.clone()];
        for rec in &outcome.items {
            if let Some(p) = rec.original.parent() {
                let pb = p.to_path_buf();
                if !refresh_dirs.contains(&pb) {
                    refresh_dirs.push(pb);
                }
            }
        }

        if outcome.kind == JobKind::Move && !outcome.items.is_empty() {
            // Clear Cut clipboard once files have moved.
            if self
                .clipboard
                .as_ref()
                .is_some_and(|c| c.mode == ClipboardMode::Cut)
            {
                self.clipboard = None;
            }
            self.undo.push(UndoEntry::MoveBatch {
                items: outcome.items.clone(),
            });
        }

        if let Some(err) = outcome.error {
            self.notice = Some(StatusNotice {
                message: err,
                can_undo: false,
                is_error: true,
            });
        } else if outcome.cancelled {
            self.notice = Some(StatusNotice {
                message: "Transfer cancelled".to_string(),
                can_undo: false,
                is_error: false,
            });
        } else {
            let verb = match outcome.kind {
                JobKind::Copy => "Copied",
                JobKind::Move => "Moved",
            };
            let count = outcome.files_done.max(outcome.items.len());
            let mut msg = if count == 1 {
                format!("{verb} 1 item")
            } else {
                format!("{verb} {count} items")
            };
            if outcome.skipped > 0 {
                msg.push_str(&format!(" ({} skipped)", outcome.skipped));
            }
            self.notice = Some(StatusNotice {
                message: msg,
                can_undo: outcome.kind == JobKind::Move && !outcome.items.is_empty(),
                is_error: false,
            });
        }

        if outcome.kind == JobKind::Move {
            self.follow_apps(
                outcome
                    .items
                    .iter()
                    .map(|r| (r.original.as_path(), r.moved_to.as_path())),
            );
        }

        self.refresh_dirs(&refresh_dirs)
    }

    pub fn start_new_folder(&mut self) {
        self.dismiss_popups();
        if !matches!(self.active_pane().location, PaneLocation::Dir(_)) {
            self.notice = Some(StatusNotice {
                message: "Open a folder first to create a new folder".to_string(),
                can_undo: false,
                is_error: true,
            });
            return;
        }
        self.inline_bar = Some(InlineBar::NewFolder(TextInput::new("")));
        self.focus = ManagerFocus::InlineInput;
    }

    pub fn start_new_file(&mut self) {
        self.dismiss_popups();
        if !matches!(self.active_pane().location, PaneLocation::Dir(_)) {
            self.notice = Some(StatusNotice {
                message: "Open a folder first to create a file".to_string(),
                can_undo: false,
                is_error: true,
            });
            return;
        }
        self.inline_bar = Some(InlineBar::NewFile(TextInput::new("")));
        self.focus = ManagerFocus::InlineInput;
    }

    pub fn start_rename(&mut self) {
        self.dismiss_popups();
        if self.active_pane().in_trash() {
            return;
        }
        let Some(entry) = self
            .active_pane()
            .selected_entries()
            .into_iter()
            .next()
            .cloned()
        else {
            return;
        };
        let mut input = TextInput::new(entry.display_name.clone());
        if entry.is_dir {
            input.select_all();
        } else {
            input.select_stem_before_dot();
        }
        self.inline_bar = Some(InlineBar::Rename {
            target: entry.path,
            original_name: entry.display_name,
            input,
        });
        self.focus = ManagerFocus::InlineInput;
    }

    pub fn confirm_inline_bar(&mut self) -> Vec<ManagerEffect> {
        let Some(bar) = self.inline_bar.clone() else {
            return Vec::new();
        };
        match bar {
            InlineBar::NewFolder(input) => {
                let dir = self.active_pane().current_dir.clone();
                match create_dir(&dir, input.as_str()) {
                    Ok(created) => {
                        let name = created
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        self.inline_bar = None;
                        self.focus = ManagerFocus::FileList;
                        self.active_pane_mut().pending_select_name = Some(name.clone());
                        self.undo.push(UndoEntry::CreateDir { path: created });
                        self.notice = Some(StatusNotice {
                            message: format!("Created folder \"{name}\""),
                            can_undo: true,
                            is_error: false,
                        });
                        self.refresh_dirs(&[dir])
                    }
                    Err(e) => {
                        self.notice = Some(StatusNotice {
                            message: e,
                            can_undo: false,
                            is_error: true,
                        });
                        Vec::new()
                    }
                }
            }
            InlineBar::NewFile(input) => {
                let dir = self.active_pane().current_dir.clone();
                match create_empty_file(&dir, input.as_str()) {
                    Ok(created) => {
                        let name = created
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        self.inline_bar = None;
                        self.focus = ManagerFocus::FileList;
                        self.active_pane_mut().pending_select_name = Some(name.clone());
                        self.undo.push(UndoEntry::CreateFile { path: created });
                        self.notice = Some(StatusNotice {
                            message: format!("Created file \"{name}\""),
                            can_undo: true,
                            is_error: false,
                        });
                        self.refresh_dirs(&[dir])
                    }
                    Err(e) => {
                        self.notice = Some(StatusNotice {
                            message: e,
                            can_undo: false,
                            is_error: true,
                        });
                        Vec::new()
                    }
                }
            }
            InlineBar::Rename {
                target,
                original_name,
                input,
            } => {
                let new_name = input.as_str().trim().to_string();
                if new_name == original_name {
                    self.inline_bar = None;
                    self.focus = ManagerFocus::FileList;
                    return Vec::new();
                }
                match rename_entry(&target, &new_name) {
                    Ok(res) => {
                        let parent = res.to.parent().map(Path::to_path_buf);
                        let final_name = res
                            .to
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        self.inline_bar = None;
                        self.focus = ManagerFocus::FileList;
                        self.active_pane_mut().pending_select_name = Some(final_name.clone());
                        let (from, to) = (res.from.clone(), res.to.clone());
                        self.undo.push(UndoEntry::Rename {
                            from: res.from,
                            to: res.to,
                            dev: res.dev,
                            ino: res.ino,
                        });
                        self.notice = Some(StatusNotice {
                            message: format!("Renamed to \"{final_name}\""),
                            can_undo: true,
                            is_error: false,
                        });
                        self.follow_apps([(from.as_path(), to.as_path())]);
                        if let Some(p) = parent {
                            self.refresh_dirs(&[p])
                        } else {
                            Vec::new()
                        }
                    }
                    Err(e) => {
                        self.notice = Some(StatusNotice {
                            message: e,
                            can_undo: false,
                            is_error: true,
                        });
                        Vec::new()
                    }
                }
            }
            InlineBar::AddAppImage { file } => self.add_to_apps(file, false),
            InlineBar::RunOrAdd { file } => {
                self.inline_bar = None;
                self.focus = ManagerFocus::FileList;
                self.remember_asked(&file);
                self.open_file(file)
            }
            InlineBar::ConfirmPermanentDelete { paths } => {
                self.inline_bar = None;
                self.focus = ManagerFocus::FileList;
                let mut affected = Vec::new();
                for p in &paths {
                    if let Some(parent) = p.parent() {
                        let pb = parent.to_path_buf();
                        if !affected.contains(&pb) {
                            affected.push(pb);
                        }
                    }
                }
                let deleted = delete_permanently(&paths);
                // also after a failure: some of them may be gone
                let forgotten = self
                    .apps
                    .as_ref()
                    .map_or(Ok(()), |apps| added::forget_deleted(apps, &paths));
                match deleted.and_then(|n| forgotten.map(|()| n)) {
                    Ok(n) => {
                        self.notice = Some(StatusNotice {
                            message: if n == 1 {
                                "Deleted 1 item permanently".to_string()
                            } else {
                                format!("Deleted {n} items permanently")
                            },
                            can_undo: false,
                            is_error: false,
                        });
                        self.refresh_dirs(&affected)
                    }
                    Err(e) => {
                        self.notice = Some(StatusNotice {
                            message: e,
                            can_undo: false,
                            is_error: true,
                        });
                        self.refresh_dirs(&affected)
                    }
                }
            }
            InlineBar::ConfirmPermanentDeleteTrash { entries } => {
                self.inline_bar = None;
                self.focus = ManagerFocus::FileList;
                let mut removed = 0usize;
                for entry in &entries {
                    if let Err(e) = delete_trash_entry_permanently(entry) {
                        self.notice = Some(StatusNotice {
                            message: e,
                            can_undo: false,
                            is_error: true,
                        });
                        return self.refresh_active_tab_panes();
                    }
                    removed += 1;
                }
                self.notice = Some(StatusNotice {
                    message: if removed == 1 {
                        "Removed 1 item from Trash".to_string()
                    } else {
                        format!("Removed {removed} items from Trash")
                    },
                    can_undo: false,
                    is_error: false,
                });
                self.refresh_active_tab_panes()
            }
            InlineBar::ConfirmEmptyTrash { .. } => {
                self.inline_bar = None;
                self.focus = ManagerFocus::FileList;
                match empty_trash(self.data_home_override.as_deref()) {
                    Ok(n) => {
                        self.notice = Some(StatusNotice {
                            message: if n == 0 {
                                "Trash is already empty".to_string()
                            } else if n == 1 {
                                "Emptied 1 item from Trash".to_string()
                            } else {
                                format!("Emptied {n} items from Trash")
                            },
                            can_undo: false,
                            is_error: false,
                        });
                        self.refresh_active_tab_panes()
                    }
                    Err(e) => {
                        self.notice = Some(StatusNotice {
                            message: e,
                            can_undo: false,
                            is_error: true,
                        });
                        self.refresh_active_tab_panes()
                    }
                }
            }
        }
    }

    pub fn dismiss_inline_bar(&mut self) {
        self.inline_bar = None;
        self.focus = ManagerFocus::FileList;
    }

    pub fn move_selected_to_trash(&mut self) -> Vec<ManagerEffect> {
        self.context_menu = None;
        if self.active_pane().in_trash() {
            let entries = self.active_pane().selected_trash_entries();
            if !entries.is_empty() {
                self.inline_bar = Some(InlineBar::ConfirmPermanentDeleteTrash { entries });
                self.focus = ManagerFocus::FileList;
            }
            return Vec::new();
        }
        let paths: Vec<PathBuf> = self
            .active_pane()
            .selected_entries()
            .into_iter()
            .map(|e| e.path.clone())
            .collect();
        if paths.is_empty() {
            return Vec::new();
        }
        let mut affected = Vec::new();
        for p in &paths {
            if let Some(parent) = p.parent() {
                let pb = parent.to_path_buf();
                if !affected.contains(&pb) {
                    affected.push(pb);
                }
            }
        }
        match trash_items(&paths, self.data_home_override.as_deref()) {
            Ok(trashed) => {
                let count = trashed.len();
                self.undo.push(UndoEntry::TrashBatch { items: trashed });
                self.notice = Some(StatusNotice {
                    message: if count == 1 {
                        "Moved 1 item to Trash".to_string()
                    } else {
                        format!("Moved {count} items to Trash")
                    },
                    can_undo: true,
                    is_error: false,
                });
                self.refresh_dirs(&affected)
            }
            Err(e) => {
                self.notice = Some(StatusNotice {
                    message: e,
                    can_undo: false,
                    is_error: true,
                });
                Vec::new()
            }
        }
    }

    pub fn prompt_permanent_delete(&mut self) {
        self.context_menu = None;
        if self.active_pane().in_trash() {
            let entries = self.active_pane().selected_trash_entries();
            if !entries.is_empty() {
                self.inline_bar = Some(InlineBar::ConfirmPermanentDeleteTrash { entries });
            }
            return;
        }
        let paths: Vec<PathBuf> = self
            .active_pane()
            .selected_entries()
            .into_iter()
            .map(|e| e.path.clone())
            .collect();
        if !paths.is_empty() {
            self.inline_bar = Some(InlineBar::ConfirmPermanentDelete { paths });
        }
    }

    pub fn restore_selected_from_trash(&mut self) -> Vec<ManagerEffect> {
        self.context_menu = None;
        let entries = self.active_pane().selected_trash_entries();
        if entries.is_empty() {
            return Vec::new();
        }
        let mut restored_dirs = Vec::new();
        let mut count = 0usize;
        for entry in &entries {
            match restore_trash_entry(entry, ConflictChoice::KeepBoth) {
                Ok(dest) => {
                    if let Some(parent) = dest.parent() {
                        let pb = parent.to_path_buf();
                        if !restored_dirs.contains(&pb) {
                            restored_dirs.push(pb);
                        }
                    }
                    count += 1;
                }
                Err(e) => {
                    self.notice = Some(StatusNotice {
                        message: e,
                        can_undo: false,
                        is_error: true,
                    });
                    return self.refresh_active_tab_panes();
                }
            }
        }
        self.notice = Some(StatusNotice {
            message: if count == 1 {
                "Restored 1 item".to_string()
            } else {
                format!("Restored {count} items")
            },
            can_undo: false,
            is_error: false,
        });
        let mut fx = self.refresh_dirs(&restored_dirs);
        fx.extend(self.refresh_active_tab_panes());
        fx
    }

    pub fn prompt_empty_trash(&mut self) {
        self.context_menu = None;
        let entries = list_trash(self.data_home_override.as_deref());
        if entries.is_empty() {
            self.notice = Some(StatusNotice {
                message: "Trash is already empty".to_string(),
                can_undo: false,
                is_error: false,
            });
            return;
        }
        let count = entries.len();
        let total_bytes: u64 = entries.iter().map(|e| e.size).sum();
        self.inline_bar = Some(InlineBar::ConfirmEmptyTrash { count, total_bytes });
    }

    pub fn undo_last(&mut self) -> Vec<ManagerEffect> {
        self.dismiss_popups();
        // where the files go back from and to
        let back: Vec<(PathBuf, PathBuf)> = match self.undo.last() {
            Some(UndoEntry::Rename { from, to, .. }) => vec![(to.clone(), from.clone())],
            Some(UndoEntry::MoveBatch { items }) => items
                .iter()
                .map(|r| (r.moved_to.clone(), r.original.clone()))
                .collect(),
            _ => Vec::new(),
        };
        match self.undo.undo_last() {
            Ok(outcome) => {
                if let Some(ref sel) = outcome.select_path {
                    if let Some(name) = sel.file_name() {
                        self.active_pane_mut().pending_select_name =
                            Some(name.to_string_lossy().into_owned());
                    }
                }
                self.notice = Some(StatusNotice {
                    message: outcome.description,
                    can_undo: false,
                    is_error: false,
                });
                self.follow_apps(back.iter().map(|(a, b)| (a.as_path(), b.as_path())));
                let mut fx = self.refresh_dirs(&outcome.affected_dirs);
                if fx.is_empty() {
                    fx = self.refresh_active_tab_panes();
                }
                fx
            }
            Err(e) => {
                self.notice = Some(StatusNotice {
                    message: e,
                    can_undo: false,
                    is_error: true,
                });
                Vec::new()
            }
        }
    }

    pub fn open_properties(&mut self, explicit_path: Option<PathBuf>) {
        self.context_menu = None;
        let target = explicit_path
            .or_else(|| {
                self.active_pane()
                    .selected_entries()
                    .into_iter()
                    .next()
                    .map(|e| e.path.clone())
            })
            .or_else(|| match &self.active_pane().location {
                PaneLocation::Dir(d) => Some(d.clone()),
                _ => None,
            });
        let Some(path) = target else {
            return;
        };
        match inspect_properties(&path, &self.mime_db) {
            Ok(info) => self.properties = Some(info),
            Err(e) => {
                self.notice = Some(StatusNotice {
                    message: e,
                    can_undo: false,
                    is_error: true,
                });
            }
        }
    }

    /* ---- Context menu ---- */

    pub fn open_context_menu(
        &mut self,
        pane_id: PaneId,
        row: Option<usize>,
        pos: (f64, f64),
    ) -> Vec<ManagerEffect> {
        let mut fx = self.focus_pane(pane_id);
        self.properties = None;

        if let Some(vi) = row {
            let pane = self.active_pane_mut();
            if vi < pane.visible.len() && !pane.selected.contains(&vi) {
                pane.selected.clear();
                pane.selected.insert(vi);
                pane.cursor = Some(vi);
                pane.selection_anchor = Some(vi);
            }
            fx.extend(self.refresh_preview_effect());
        }

        let pane = self.active_pane();
        let in_trash = pane.in_trash();
        let in_dir = matches!(pane.location, PaneLocation::Dir(_));
        let has_paste = (self.clipboard.as_ref().is_some_and(|c| !c.paths.is_empty())
            || self.has_external_file_clipboard)
            && in_dir;

        let mut items = Vec::new();
        let mut target_paths = Vec::new();

        if in_trash {
            if row.is_some() && !pane.selected_trash_entries().is_empty() {
                items.push(ContextMenuItem::new(
                    "Restore",
                    ContextMenuAction::RestoreFromTrash,
                    true,
                ));
                items.push(
                    ContextMenuItem::new(
                        "Delete permanently",
                        ContextMenuAction::DeletePermanently,
                        true,
                    )
                    .danger()
                    .sep(),
                );
            }
            let empty_item = ContextMenuItem::new(
                "Empty trash",
                ContextMenuAction::EmptyTrash,
                !pane.trash_entries.is_empty(),
            )
            .danger();
            items.push(empty_item);
        } else if row.is_some() {
            let selected = pane.selected_entries();
            target_paths = selected.iter().map(|e| e.path.clone()).collect();
            let single = selected.len() == 1;
            let single_is_dir = single && selected[0].is_dir;

            items.push(ContextMenuItem::new(
                "Open",
                ContextMenuAction::Open,
                !selected.is_empty(),
            ));
            if single && !single_is_dir {
                items.push(ContextMenuItem::new(
                    "Open with",
                    ContextMenuAction::OpenWith,
                    true,
                ));
            }
            if single_is_dir {
                items.push(ContextMenuItem::new(
                    "Open in new tab",
                    ContextMenuAction::OpenInNewTab,
                    true,
                ));
                if self.is_bookmarked(&selected[0].path) {
                    items.push(ContextMenuItem::new(
                        "Remove bookmark",
                        ContextMenuAction::RemoveBookmark,
                        true,
                    ));
                } else if !self.is_builtin_place(&selected[0].path) {
                    items.push(ContextMenuItem::new(
                        "Bookmark folder",
                        ContextMenuAction::AddBookmark,
                        true,
                    ));
                }
            }
            items.push(
                ContextMenuItem::new("Copy", ContextMenuAction::Copy, !selected.is_empty()).sep(),
            );
            items.push(ContextMenuItem::new(
                "Cut",
                ContextMenuAction::Cut,
                !selected.is_empty(),
            ));
            if in_dir {
                items.push(ContextMenuItem::new(
                    "Paste",
                    ContextMenuAction::Paste,
                    has_paste,
                ));
            }
            let mut edit_sep = true;
            if let Some((label, action)) = self.apps_menu_row(&target_paths) {
                items.push(ContextMenuItem::new(label, action, true).sep());
                edit_sep = false;
            }
            if single {
                let mut it = ContextMenuItem::new("Rename", ContextMenuAction::Rename, true);
                if edit_sep {
                    it = it.sep();
                    edit_sep = false;
                }
                items.push(it);
            }
            let mut trash_it = ContextMenuItem::new(
                "Move to trash",
                ContextMenuAction::MoveToTrash,
                !selected.is_empty(),
            );
            if edit_sep {
                trash_it = trash_it.sep();
            }
            items.push(trash_it);
            items.push(
                ContextMenuItem::new("Properties", ContextMenuAction::Properties, single).sep(),
            );
            if in_dir {
                items.push(ContextMenuItem::new(
                    "Open terminal here",
                    ContextMenuAction::OpenTerminalHere,
                    true,
                ));
            }
        } else if in_dir {
            items.push(ContextMenuItem::new(
                "New folder",
                ContextMenuAction::NewFolder,
                true,
            ));
            items.push(ContextMenuItem::new(
                "New file",
                ContextMenuAction::NewFile,
                true,
            ));
            items.push(ContextMenuItem::new("Paste", ContextMenuAction::Paste, has_paste).sep());
            items.push(
                ContextMenuItem::new("Properties", ContextMenuAction::Properties, true).sep(),
            );
            if self.is_bookmarked(&pane.current_dir) {
                items.push(ContextMenuItem::new(
                    "Remove bookmark",
                    ContextMenuAction::RemoveBookmark,
                    true,
                ));
            } else if !self.is_builtin_place(&pane.current_dir) {
                items.push(ContextMenuItem::new(
                    "Bookmark folder",
                    ContextMenuAction::AddBookmark,
                    true,
                ));
            }
            items.push(ContextMenuItem::new(
                "Open terminal here",
                ContextMenuAction::OpenTerminalHere,
                true,
            ));
        }

        if !items.is_empty() {
            self.context_menu = Some(ContextMenuState {
                pos,
                target_paths,
                target_drive: None,
                target_text: None,
                items,
                selected: None,
                hovered: None,
            });
        }
        fx
    }

    /// Opens a right-click context menu for an item in the Places sidebar (drives and folders).
    pub fn open_place_context_menu(&mut self, target: ManagerPlaceTarget, pos: (f64, f64)) {
        self.properties = None;
        let mut items = Vec::new();
        let mut target_paths = Vec::new();
        let mut target_drive = None;

        match target {
            ManagerPlaceTarget::Drive(di) => {
                if let Some(drive) = self.places.drives.get(di).cloned() {
                    if !drive.mounted {
                        items.push(ContextMenuItem::new(
                            "Mount",
                            ContextMenuAction::MountDrive,
                            true,
                        ));
                        if drive.removable {
                            items.push(
                                ContextMenuItem::new(
                                    "Format",
                                    ContextMenuAction::FormatDrive,
                                    true,
                                )
                                .danger()
                                .sep(),
                            );
                        }
                    } else {
                        let is_root = drive.mount_point == Path::new("/");
                        target_paths.push(drive.mount_point.clone());
                        items.push(ContextMenuItem::new(
                            "Open",
                            ContextMenuAction::OpenPlace,
                            true,
                        ));
                        items.push(ContextMenuItem::new(
                            "Open in new tab",
                            ContextMenuAction::OpenInNewTab,
                            true,
                        ));
                        if !is_root {
                            items.push(
                                ContextMenuItem::new(
                                    if drive.removable { "Eject" } else { "Unmount" },
                                    ContextMenuAction::EjectDrive,
                                    true,
                                )
                                .sep(),
                            );
                            if drive.removable {
                                items.push(
                                    ContextMenuItem::new(
                                        "Format",
                                        ContextMenuAction::FormatDrive,
                                        true,
                                    )
                                    .danger(),
                                );
                            }
                        }
                    }
                    target_drive = Some(drive);
                }
            }
            ManagerPlaceTarget::Folder(fi) => {
                if let Some(folder) = self.places.folders.get(fi) {
                    target_paths.push(folder.path.clone());
                    items.push(ContextMenuItem::new(
                        "Open",
                        ContextMenuAction::OpenPlace,
                        true,
                    ));
                    items.push(ContextMenuItem::new(
                        "Open in new tab",
                        ContextMenuAction::OpenInNewTab,
                        true,
                    ));
                    if folder.is_bookmark {
                        items.push(
                            ContextMenuItem::new(
                                "Remove bookmark",
                                ContextMenuAction::RemoveBookmark,
                                true,
                            )
                            .sep(),
                        );
                    }
                }
            }
            ManagerPlaceTarget::Trash => {
                items.push(
                    ContextMenuItem::new(
                        "Empty trash",
                        ContextMenuAction::EmptyTrash,
                        !list_trash(self.data_home_override.as_deref()).is_empty(),
                    )
                    .danger(),
                );
            }
            ManagerPlaceTarget::Recent => {}
        }

        if !items.is_empty() {
            self.context_menu = Some(ContextMenuState {
                pos,
                target_paths,
                target_drive,
                target_text: None,
                items,
                selected: None,
                hovered: None,
            });
        } else {
            self.context_menu = None;
        }
    }

    /// Opens a right-click context menu for one of the manager's custom text fields.
    pub fn open_text_context_menu(&mut self, focus: ManagerFocus, pos: (f64, f64)) {
        self.properties = None;
        self.focus = focus;
        let (has_sel, has_text) = match focus {
            ManagerFocus::PathEdit => {
                let ti = &self.active_pane().path_input;
                (ti.selection().is_some(), !ti.is_empty())
            }
            ManagerFocus::Search => {
                let ti = &self.active_pane().search_input;
                (ti.selection().is_some(), !ti.is_empty())
            }
            ManagerFocus::InlineInput => match self.inline_bar.as_ref() {
                Some(
                    InlineBar::NewFolder(ti)
                    | InlineBar::NewFile(ti)
                    | InlineBar::Rename { input: ti, .. },
                ) => (ti.selection().is_some(), !ti.is_empty()),
                _ => return,
            },
            _ => return,
        };
        self.context_menu = Some(ContextMenuState {
            pos,
            target_paths: Vec::new(),
            target_drive: None,
            target_text: Some(focus),
            items: vec![
                ContextMenuItem::new("Cut", ContextMenuAction::TextCut, has_sel),
                ContextMenuItem::new("Copy", ContextMenuAction::TextCopy, has_sel),
                ContextMenuItem::new("Paste", ContextMenuAction::TextPaste, true),
                ContextMenuItem::new("Select all", ContextMenuAction::TextSelectAll, has_text)
                    .sep(),
            ],
            selected: None,
            hovered: None,
        });
    }

    /// Replaces the Places drive list after `/proc/self/mountinfo` changes. If an active pane was
    /// browsing a mount point that vanished on unmount, navigates that pane back to Home.
    pub fn update_drives(&mut self, drives: Vec<DrivePlace>) -> Vec<ManagerEffect> {
        let old_mounts: Vec<PathBuf> = self
            .places
            .drives
            .iter()
            .filter(|d| d.mounted && !d.mount_point.as_os_str().is_empty())
            .map(|d| d.mount_point.clone())
            .collect();
        self.places.drives = drives;
        let removed: Vec<PathBuf> = old_mounts
            .into_iter()
            .filter(|m| {
                !self
                    .places
                    .drives
                    .iter()
                    .any(|d| d.mounted && d.mount_point == *m)
            })
            .collect();
        if removed.is_empty() {
            return Vec::new();
        }
        let fallback = self.home.clone().unwrap_or_else(|| PathBuf::from("/"));
        let mut fx = Vec::new();
        for tab_idx in 0..self.tabs.len() {
            for pane_id in [PaneId::Left, PaneId::Right] {
                let cur_dir = self.tabs[tab_idx]
                    .pane(pane_id)
                    .and_then(|p| match &p.location {
                        PaneLocation::Dir(d) => Some(d.clone()),
                        _ => None,
                    });
                if let Some(dir) = cur_dir {
                    let on_removed = removed.iter().any(|m| dir == *m || dir.starts_with(m));
                    if on_removed {
                        fx.extend(self.navigate_pane_to(tab_idx, pane_id, fallback.clone()));
                    }
                }
            }
        }
        fx
    }

    pub fn apply_drive_action_result(&mut self, res: DriveActionResult) -> Vec<ManagerEffect> {
        self.notice = Some(StatusNotice {
            message: res.message,
            can_undo: false,
            is_error: res.is_error,
        });
        if let Some(path) = res.navigate_to {
            self.navigate_to(path)
        } else {
            Vec::new()
        }
    }

    pub fn trigger_context_action(&mut self, action: ContextMenuAction) -> Vec<ManagerEffect> {
        let menu = self.context_menu.take();
        match action {
            ContextMenuAction::Open => {
                let paths = menu.map(|m| m.target_paths).unwrap_or_default();
                if paths.len() > 1 {
                    let mut fx = Vec::new();
                    let mut first_dir = None;
                    for p in paths {
                        if p.is_dir() {
                            if first_dir.is_none() {
                                first_dir = Some(p);
                            }
                        } else {
                            fx.extend(self.open_file(p));
                        }
                    }
                    if fx.is_empty() {
                        if let Some(dir) = first_dir {
                            fx.extend(self.navigate_to(dir));
                        }
                    }
                    fx
                } else if let Some(vi) = self.active_pane().cursor {
                    self.activate_row(self.current_tab().active_pane, vi)
                } else {
                    Vec::new()
                }
            }
            ContextMenuAction::OpenWith => {
                if let Some(path) = menu.and_then(|m| m.target_paths.into_iter().next()) {
                    vec![ManagerEffect::OpenWith(path)]
                } else {
                    Vec::new()
                }
            }
            ContextMenuAction::AddToApps => {
                let Some(file) = menu.and_then(|m| m.target_paths.into_iter().next()) else {
                    return Vec::new();
                };
                let movable = self.apps.as_ref().is_some_and(|apps| {
                    added::kind_of(&file) == Some(added::Kind::AppImage)
                        && file.parent() != Some(apps.home.join("Applications").as_path())
                });
                if movable {
                    self.inline_bar = Some(InlineBar::AddAppImage { file });
                    self.focus = ManagerFocus::FileList;
                    Vec::new()
                } else {
                    self.add_to_apps(file, false)
                }
            }
            ContextMenuAction::RemoveFromApps => {
                match menu.and_then(|m| m.target_paths.into_iter().next()) {
                    Some(file) => self.start_apps(ManagerEffect::RemoveFromApps(file)),
                    None => Vec::new(),
                }
            }
            ContextMenuAction::OpenInNewTab => {
                if let Some(path) = menu.and_then(|m| m.target_paths.into_iter().next()) {
                    self.new_tab(Some(PaneLocation::Dir(path)))
                } else {
                    Vec::new()
                }
            }
            ContextMenuAction::OpenPlace => {
                if let Some(path) = menu.and_then(|m| m.target_paths.into_iter().next()) {
                    self.navigate_to(path)
                } else {
                    Vec::new()
                }
            }
            ContextMenuAction::MountDrive => {
                if let Some(drive) = menu.and_then(|m| m.target_drive) {
                    self.notice = Some(StatusNotice {
                        message: format!("Mounting {}...", drive.name),
                        can_undo: false,
                        is_error: false,
                    });
                    vec![ManagerEffect::MountDrive(drive)]
                } else {
                    Vec::new()
                }
            }
            ContextMenuAction::EjectDrive => {
                if let Some(drive) = menu.and_then(|m| m.target_drive) {
                    let verb = if drive.removable {
                        "Ejecting"
                    } else {
                        "Unmounting"
                    };
                    self.notice = Some(StatusNotice {
                        message: format!("{verb} {}...", drive.name),
                        can_undo: false,
                        is_error: false,
                    });
                    vec![ManagerEffect::EjectDrive(drive)]
                } else {
                    Vec::new()
                }
            }
            ContextMenuAction::FormatDrive => {
                if let Some(drive) = menu.and_then(|m| m.target_drive) {
                    vec![ManagerEffect::FormatDrive(drive)]
                } else {
                    Vec::new()
                }
            }
            ContextMenuAction::AddBookmark => {
                let dir = menu
                    .and_then(|m| m.target_paths.into_iter().next())
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(|| self.active_pane().current_dir.clone());
                self.add_bookmark(dir);
                Vec::new()
            }
            ContextMenuAction::RemoveBookmark => {
                let dir = menu
                    .and_then(|m| m.target_paths.into_iter().next())
                    .unwrap_or_else(|| self.active_pane().current_dir.clone());
                self.remove_bookmark(&dir);
                Vec::new()
            }
            ContextMenuAction::Copy => self.copy_or_cut_selected(ClipboardMode::Copy),
            ContextMenuAction::Cut => self.copy_or_cut_selected(ClipboardMode::Cut),
            ContextMenuAction::Paste => {
                if self.has_external_file_clipboard {
                    vec![ManagerEffect::RequestFilePaste]
                } else {
                    self.paste_into_active()
                }
            }
            ContextMenuAction::Rename => {
                self.start_rename();
                Vec::new()
            }
            ContextMenuAction::MoveToTrash => self.move_selected_to_trash(),
            ContextMenuAction::DeletePermanently => {
                self.prompt_permanent_delete();
                Vec::new()
            }
            ContextMenuAction::RestoreFromTrash => self.restore_selected_from_trash(),
            ContextMenuAction::EmptyTrash => {
                self.prompt_empty_trash();
                Vec::new()
            }
            ContextMenuAction::NewFolder => {
                self.start_new_folder();
                Vec::new()
            }
            ContextMenuAction::NewFile => {
                self.start_new_file();
                Vec::new()
            }
            ContextMenuAction::Properties => {
                let target = menu.and_then(|m| m.target_paths.into_iter().next());
                self.open_properties(target);
                Vec::new()
            }
            ContextMenuAction::OpenTerminalHere => {
                let dir = menu
                    .and_then(|m| m.target_paths.into_iter().next())
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(|| self.active_pane().current_dir.clone());
                vec![ManagerEffect::OpenTerminal(dir)]
            }
            ContextMenuAction::TextCut => {
                let focus = menu.and_then(|m| m.target_text).unwrap_or(self.focus);
                let cut = match focus {
                    ManagerFocus::PathEdit => self.active_pane_mut().path_input.cut(),
                    ManagerFocus::Search => self.active_pane_mut().search_input.cut(),
                    ManagerFocus::InlineInput => self.inline_input_mut().and_then(TextInput::cut),
                    _ => None,
                };
                let mut fx = Vec::new();
                if let Some(s) = cut {
                    fx.push(ManagerEffect::SetTextClipboard(s));
                    if focus == ManagerFocus::Search {
                        fx.extend(self.on_search_query_changed());
                    }
                }
                fx
            }
            ContextMenuAction::TextCopy => {
                let focus = menu.and_then(|m| m.target_text).unwrap_or(self.focus);
                let copied = match focus {
                    ManagerFocus::PathEdit => self
                        .active_pane()
                        .path_input
                        .selected_text()
                        .map(str::to_string),
                    ManagerFocus::Search => self
                        .active_pane()
                        .search_input
                        .selected_text()
                        .map(str::to_string),
                    ManagerFocus::InlineInput => self
                        .inline_bar
                        .as_ref()
                        .and_then(|b| match b {
                            InlineBar::NewFolder(ti)
                            | InlineBar::NewFile(ti)
                            | InlineBar::Rename { input: ti, .. } => ti.selected_text(),
                            _ => None,
                        })
                        .map(str::to_string),
                    _ => None,
                };
                copied
                    .map(|s| vec![ManagerEffect::SetTextClipboard(s)])
                    .unwrap_or_default()
            }
            ContextMenuAction::TextPaste => {
                if let Some(focus) = menu.and_then(|m| m.target_text) {
                    self.focus = focus;
                }
                vec![ManagerEffect::RequestTextPaste]
            }
            ContextMenuAction::TextSelectAll => {
                let focus = menu.and_then(|m| m.target_text).unwrap_or(self.focus);
                match focus {
                    ManagerFocus::PathEdit => self.active_pane_mut().path_input.select_all(),
                    ManagerFocus::Search => self.active_pane_mut().search_input.select_all(),
                    ManagerFocus::InlineInput => {
                        if let Some(ti) = self.inline_input_mut() {
                            ti.select_all();
                        }
                    }
                    _ => {}
                }
                Vec::new()
            }
        }
    }

    /// Keys while the context menu is open: it takes them all, so an arrow never moves the file
    /// cursor under it. Arrows, Tab, Home and End step over the items that can run, a letter
    /// chooses the next item starting with it, Enter or Space runs the chosen one.
    fn context_menu_key(&mut self, key: ManagerKey, mods: KeyMods) -> Vec<ManagerEffect> {
        let Some(menu) = self.context_menu.as_mut() else {
            return Vec::new();
        };
        let usable: Vec<usize> = (0..menu.items.len())
            .filter(|&i| menu.items[i].enabled)
            .collect();
        let Some((&first, &last)) = usable.first().zip(usable.last()) else {
            return Vec::new();
        };
        let at = menu
            .selected
            .and_then(|s| usable.iter().position(|&i| i == s));
        let back = matches!(key, ManagerKey::Up) || (key == ManagerKey::Tab && mods.shift);
        menu.selected = match key {
            ManagerKey::Home => Some(first),
            ManagerKey::End => Some(last),
            ManagerKey::Up | ManagerKey::Down | ManagerKey::Tab => Some(match (at, back) {
                (None, false) => first,
                (None, true) => last,
                (Some(k), false) => usable[(k + 1) % usable.len()],
                (Some(k), true) => usable[(k + usable.len() - 1) % usable.len()],
            }),
            ManagerKey::Char(c) if !mods.ctrl && !mods.alt => {
                let c = c.to_lowercase().next();
                let n = usable.len();
                let start = at.map_or(0, |k| k + 1);
                let found = (0..n).map(|k| usable[(start + k) % n]).find(|&i| {
                    menu.items[i]
                        .label
                        .chars()
                        .next()
                        .and_then(|f| f.to_lowercase().next())
                        == c
                });
                found.or(menu.selected)
            }
            ManagerKey::Enter | ManagerKey::Space => {
                return match menu.selected.or(menu.hovered) {
                    Some(i) if menu.items.get(i).is_some_and(|it| it.enabled) => {
                        let action = menu.items[i].action;
                        self.trigger_context_action(action)
                    }
                    _ => Vec::new(),
                };
            }
            _ => menu.selected,
        };
        Vec::new()
    }

    pub fn request_quit(&mut self) -> Vec<ManagerEffect> {
        if self.active_job.is_some() {
            self.notice = Some(StatusNotice {
                message: "A transfer is running; cancel it or wait before closing".to_string(),
                can_undo: false,
                is_error: true,
            });
            return Vec::new();
        }
        // an installer that hangs must not keep the window open for good
        if self.apps_running > 0 && !self.close_warned {
            self.close_warned = true;
            self.error_notice(
                "An app is still being added or removed; close again to leave it unfinished"
                    .to_string(),
            );
            return Vec::new();
        }
        self.should_quit = true;
        vec![ManagerEffect::Quit]
    }

    fn dismiss_popups(&mut self) {
        self.context_menu = None;
        self.properties = None;
    }

    /* ---- Text paste into focused text input ---- */

    pub fn handle_text_paste(&mut self, text: &str) -> Vec<ManagerEffect> {
        match self.focus {
            ManagerFocus::PathEdit => {
                self.active_pane_mut().path_input.insert(text);
                Vec::new()
            }
            ManagerFocus::Search => {
                self.active_pane_mut().search_input.insert(text);
                self.on_search_query_changed()
            }
            ManagerFocus::InlineInput => {
                if let Some(ti) = self.inline_input_mut() {
                    ti.insert(text);
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    pub fn inline_input_mut(&mut self) -> Option<&mut TextInput> {
        match self.inline_bar.as_mut()? {
            InlineBar::NewFolder(ti)
            | InlineBar::NewFile(ti)
            | InlineBar::Rename { input: ti, .. } => Some(ti),
            _ => None,
        }
    }

    /* ---- Keyboard handling ---- */

    pub fn handle_key(&mut self, key: ManagerKey, mods: KeyMods) -> Vec<ManagerEffect> {
        // Escape priority: ContextMenu -> Properties -> InlineBar -> PathEdit -> Search -> FileList
        if key == ManagerKey::Escape {
            if self.context_menu.is_some() {
                self.context_menu = None;
                return Vec::new();
            }
            if self.properties.is_some() {
                self.properties = None;
                return Vec::new();
            }
            if self.inline_bar.is_some() {
                self.dismiss_inline_bar();
                return Vec::new();
            }
            if self.active_pane().path_editing {
                let home = self.home.clone();
                let pane = self.active_pane_mut();
                pane.path_editing = false;
                pane.sync_path_input(home.as_deref());
                self.focus = ManagerFocus::FileList;
                return Vec::new();
            }
            if !self.active_pane().search_input.is_empty() || self.focus == ManagerFocus::Search {
                return self.clear_search();
            }
            self.notice = None;
            return Vec::new();
        }

        if self.context_menu.is_some() {
            return self.context_menu_key(key, mods);
        }

        // Global manager shortcuts (work even when text boxes aren't intercepting them).
        if mods.ctrl && !mods.alt {
            match &key {
                ManagerKey::Char('t') | ManagerKey::Char('T') if mods.shift => {
                    return self.reopen_closed_tab();
                }
                ManagerKey::Char('t') | ManagerKey::Char('T') => {
                    return self.new_tab(None);
                }
                ManagerKey::Char('w') | ManagerKey::Char('W') => {
                    return self.close_tab(self.active_tab);
                }
                ManagerKey::Tab => {
                    return self.cycle_tab(!mods.shift);
                }
                ManagerKey::Char('\\') => {
                    return self.toggle_split_view();
                }
                ManagerKey::Char('l') | ManagerKey::Char('L') => {
                    self.start_path_edit();
                    return Vec::new();
                }
                ManagerKey::Char('f') | ManagerKey::Char('F') => {
                    self.dismiss_popups();
                    self.active_pane_mut().search_input.select_all();
                    self.focus = ManagerFocus::Search;
                    return Vec::new();
                }
                ManagerKey::Char('d') | ManagerKey::Char('D')
                    if !matches!(
                        self.focus,
                        ManagerFocus::PathEdit | ManagerFocus::Search | ManagerFocus::InlineInput
                    ) =>
                {
                    if let PaneLocation::Dir(dir) = self.active_pane().location.clone() {
                        self.add_bookmark(dir);
                    }
                    return Vec::new();
                }
                ManagerKey::Char('h') | ManagerKey::Char('H') => {
                    return self.toggle_hidden();
                }
                ManagerKey::Char('1') => {
                    return self.set_view_mode(ViewMode::List);
                }
                ManagerKey::Char('2') => {
                    return self.set_view_mode(ViewMode::Grid);
                }
                ManagerKey::Char('n') | ManagerKey::Char('N') if mods.shift => {
                    self.start_new_folder();
                    return Vec::new();
                }
                ManagerKey::Char('r') | ManagerKey::Char('R') => {
                    return self.refresh_active_tab_panes();
                }
                ManagerKey::Char('z') | ManagerKey::Char('Z')
                    if !matches!(
                        self.focus,
                        ManagerFocus::PathEdit | ManagerFocus::Search | ManagerFocus::InlineInput
                    ) =>
                {
                    return self.undo_last();
                }
                _ => {}
            }
        }

        if mods.alt && !mods.ctrl {
            match &key {
                ManagerKey::Left => return self.go_back(),
                ManagerKey::Right => return self.go_forward(),
                ManagerKey::Up => return self.go_up(),
                ManagerKey::Char('p') | ManagerKey::Char('P') => return self.toggle_preview(),
                ManagerKey::Enter => {
                    self.open_properties(None);
                    return Vec::new();
                }
                ManagerKey::Char(c) if ('1'..='9').contains(c) => {
                    let idx = (*c as usize) - ('1' as usize);
                    return self.select_tab(idx);
                }
                _ => {}
            }
        }

        match key {
            ManagerKey::F3 => return self.toggle_split_view(),
            ManagerKey::F5 => return self.refresh_active_tab_panes(),
            ManagerKey::F2 if self.focus == ManagerFocus::FileList => {
                self.start_rename();
                return Vec::new();
            }
            ManagerKey::F10 if mods.shift => {
                let anchor = self.menu_anchor.unwrap_or((260.0, 140.0));
                if matches!(
                    self.focus,
                    ManagerFocus::PathEdit | ManagerFocus::Search | ManagerFocus::InlineInput
                ) {
                    self.open_text_context_menu(self.focus, anchor);
                    return Vec::new();
                }
                let cur = self.active_pane().cursor;
                return self.open_context_menu(self.current_tab().active_pane, cur, anchor);
            }
            ManagerKey::Menu => {
                let anchor = self.menu_anchor.unwrap_or((260.0, 140.0));
                if matches!(
                    self.focus,
                    ManagerFocus::PathEdit | ManagerFocus::Search | ManagerFocus::InlineInput
                ) {
                    self.open_text_context_menu(self.focus, anchor);
                    return Vec::new();
                }
                let cur = self.active_pane().cursor;
                return self.open_context_menu(self.current_tab().active_pane, cur, anchor);
            }
            _ => {}
        }

        // Confirmation bars respond to Enter directly.
        if matches!(
            self.inline_bar,
            Some(
                InlineBar::ConfirmPermanentDelete { .. }
                    | InlineBar::ConfirmPermanentDeleteTrash { .. }
                    | InlineBar::ConfirmEmptyTrash { .. }
                    | InlineBar::AddAppImage { .. }
                    | InlineBar::RunOrAdd { .. }
            )
        ) && key == ManagerKey::Enter
        {
            return self.confirm_inline_bar();
        }

        match self.focus {
            ManagerFocus::PathEdit => self.handle_path_edit_key(key, mods),
            ManagerFocus::Search => self.handle_search_key(key, mods),
            ManagerFocus::InlineInput => self.handle_inline_input_key(key, mods),
            ManagerFocus::Places => self.handle_places_key(key),
            ManagerFocus::FileList => self.handle_file_list_key(key, mods),
        }
    }

    fn handle_path_edit_key(&mut self, key: ManagerKey, mods: KeyMods) -> Vec<ManagerEffect> {
        match key {
            ManagerKey::Enter => {
                let raw = self.active_pane().path_input.as_str().to_string();
                let cur = self.active_pane().current_dir.clone();
                let target = resolve_typed_path(&raw, &cur, self.home.as_deref());
                if target.is_dir() {
                    self.active_pane_mut().path_editing = false;
                    self.focus = ManagerFocus::FileList;
                    self.navigate_to(target)
                } else if target.is_file() {
                    if let Some(parent) = target.parent().map(Path::to_path_buf) {
                        if let Some(name) = target.file_name() {
                            self.active_pane_mut().pending_select_name =
                                Some(name.to_string_lossy().into_owned());
                        }
                        self.active_pane_mut().path_editing = false;
                        self.focus = ManagerFocus::FileList;
                        self.navigate_to(parent)
                    } else {
                        Vec::new()
                    }
                } else {
                    self.notice = Some(StatusNotice {
                        message: format!("Folder not found: {}", target.display()),
                        can_undo: false,
                        is_error: true,
                    });
                    Vec::new()
                }
            }
            ManagerKey::Tab => {
                let raw = self.active_pane().path_input.as_str().to_string();
                let cur = self.active_pane().current_dir.clone();
                if let Some(completed) = complete_path(&raw, &cur, self.home.as_deref()) {
                    self.active_pane_mut().path_input.set_text(completed);
                }
                Vec::new()
            }
            other => {
                let mut fx = Vec::new();
                edit_text_input(&mut self.active_pane_mut().path_input, other, mods, &mut fx);
                fx
            }
        }
    }

    fn handle_search_key(&mut self, key: ManagerKey, mods: KeyMods) -> Vec<ManagerEffect> {
        match key {
            ManagerKey::Enter | ManagerKey::Down => {
                self.focus = ManagerFocus::FileList;
                Vec::new()
            }
            other => {
                let mut fx = Vec::new();
                if edit_text_input(
                    &mut self.active_pane_mut().search_input,
                    other,
                    mods,
                    &mut fx,
                ) {
                    fx.extend(self.on_search_query_changed());
                }
                fx
            }
        }
    }

    fn handle_inline_input_key(&mut self, key: ManagerKey, mods: KeyMods) -> Vec<ManagerEffect> {
        if key == ManagerKey::Enter {
            return self.confirm_inline_bar();
        }
        let mut fx = Vec::new();
        if let Some(ti) = self.inline_input_mut() {
            edit_text_input(ti, key, mods, &mut fx);
        }
        fx
    }

    fn handle_places_key(&mut self, key: ManagerKey) -> Vec<ManagerEffect> {
        let total = 2 + self.places.folders.len() + self.places.drives.len();
        match key {
            ManagerKey::Up => {
                self.place_cursor = self.place_cursor.saturating_sub(1);
                Vec::new()
            }
            ManagerKey::Down => {
                if self.place_cursor + 1 < total {
                    self.place_cursor += 1;
                }
                Vec::new()
            }
            ManagerKey::Home => {
                self.place_cursor = 0;
                Vec::new()
            }
            ManagerKey::End => {
                self.place_cursor = total.saturating_sub(1);
                Vec::new()
            }
            ManagerKey::Enter | ManagerKey::Space => {
                let target = self.place_target_at(self.place_cursor);
                self.focus = ManagerFocus::FileList;
                target.map(|t| self.open_place(t)).unwrap_or_default()
            }
            ManagerKey::Tab | ManagerKey::Right => {
                self.focus = ManagerFocus::FileList;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn place_target_at(&self, idx: usize) -> Option<ManagerPlaceTarget> {
        if idx == 0 {
            return Some(ManagerPlaceTarget::Recent);
        }
        let fi = idx - 1;
        if fi < self.places.folders.len() {
            return Some(ManagerPlaceTarget::Folder(fi));
        }
        let after_folders = fi - self.places.folders.len();
        if after_folders == 0 {
            return Some(ManagerPlaceTarget::Trash);
        }
        let di = after_folders - 1;
        if di < self.places.drives.len() {
            return Some(ManagerPlaceTarget::Drive(di));
        }
        None
    }

    fn handle_file_list_key(&mut self, key: ManagerKey, mods: KeyMods) -> Vec<ManagerEffect> {
        if mods.ctrl && !mods.alt {
            match key {
                ManagerKey::Char('a') | ManagerKey::Char('A') => {
                    let pane = self.active_pane_mut();
                    pane.selected.clear();
                    for i in 0..pane.visible.len() {
                        pane.selected.insert(i);
                    }
                    return self.refresh_preview_effect();
                }
                ManagerKey::Char('c') | ManagerKey::Char('C') => {
                    return self.copy_or_cut_selected(ClipboardMode::Copy);
                }
                ManagerKey::Char('x') | ManagerKey::Char('X') => {
                    return self.copy_or_cut_selected(ClipboardMode::Cut);
                }
                ManagerKey::Char('v') | ManagerKey::Char('V') => {
                    return self.paste_into_active();
                }
                _ => {}
            }
        }

        match key {
            ManagerKey::Tab => {
                if self.is_split() {
                    self.switch_active_pane()
                } else {
                    self.focus = ManagerFocus::Places;
                    Vec::new()
                }
            }
            ManagerKey::Delete => {
                if mods.shift {
                    self.prompt_permanent_delete();
                    Vec::new()
                } else {
                    self.move_selected_to_trash()
                }
            }
            ManagerKey::Backspace => self.go_up(),
            ManagerKey::Enter => {
                if let Some(cur) = self.active_pane().cursor {
                    self.activate_row(self.current_tab().active_pane, cur)
                } else {
                    Vec::new()
                }
            }
            ManagerKey::Space => {
                let pane = self.active_pane_mut();
                if let Some(cur) = pane.cursor {
                    if !pane.selected.remove(&cur) {
                        pane.selected.insert(cur);
                    }
                    pane.selection_anchor = Some(cur);
                }
                self.refresh_preview_effect()
            }
            ManagerKey::Left if self.active_pane().view_mode == ViewMode::Grid => {
                self.move_cursor(-1, mods.shift)
            }
            ManagerKey::Right if self.active_pane().view_mode == ViewMode::Grid => {
                self.move_cursor(1, mods.shift)
            }
            ManagerKey::Left if !mods.shift => self.go_up(),
            ManagerKey::Right if !mods.shift => {
                if let Some(cur) = self.active_pane().cursor {
                    if self
                        .active_pane()
                        .visible_entry(cur)
                        .is_some_and(|e| e.is_dir)
                    {
                        return self.activate_row(self.current_tab().active_pane, cur);
                    }
                }
                Vec::new()
            }
            ManagerKey::Char(c) if !mods.ctrl && !mods.alt && !c.is_control() => {
                self.jump_by_letter(c)
            }
            ManagerKey::Up => {
                let step = if self.active_pane().view_mode == ViewMode::Grid {
                    self.active_pane().grid_cols.max(1) as isize
                } else {
                    1
                };
                self.move_cursor(-step, mods.shift)
            }
            ManagerKey::Down => {
                let step = if self.active_pane().view_mode == ViewMode::Grid {
                    self.active_pane().grid_cols.max(1) as isize
                } else {
                    1
                };
                self.move_cursor(step, mods.shift)
            }
            ManagerKey::PageUp => {
                let step = if self.active_pane().view_mode == ViewMode::Grid {
                    (self.active_pane().grid_cols.max(1) * 3) as isize
                } else {
                    10
                };
                self.move_cursor(-step, mods.shift)
            }
            ManagerKey::PageDown => {
                let step = if self.active_pane().view_mode == ViewMode::Grid {
                    (self.active_pane().grid_cols.max(1) * 3) as isize
                } else {
                    10
                };
                self.move_cursor(step, mods.shift)
            }
            ManagerKey::Home => self.jump_cursor(0, mods.shift),
            ManagerKey::End => {
                let last = self.active_pane().visible.len().saturating_sub(1);
                self.jump_cursor(last, mods.shift)
            }
            _ => Vec::new(),
        }
    }

    fn jump_by_letter(&mut self, c: char) -> Vec<ManagerEffect> {
        let pane = self.active_pane();
        let len = pane.visible.len();
        if len == 0 {
            return Vec::new();
        }
        let needle: String = c.to_lowercase().collect();
        let alt = infynitae_ui::search::cyrillic_to_latin(&needle);
        let start = pane.cursor.map_or(0, |cur| (cur + 1) % len);
        for offset in 0..len {
            let idx = (start + offset) % len;
            let Some(entry) = pane.visible_entry(idx) else {
                continue;
            };
            let lower = entry.name.to_string_lossy().to_lowercase();
            if lower.starts_with(&needle) || alt.as_deref().is_some_and(|a| lower.starts_with(a)) {
                return self.jump_cursor(idx, false);
            }
        }
        Vec::new()
    }

    fn move_cursor(&mut self, delta: isize, extend: bool) -> Vec<ManagerEffect> {
        let len = self.active_pane().visible.len();
        if len == 0 {
            return Vec::new();
        }
        let cur = self.active_pane().cursor.unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, (len - 1) as isize) as usize;
        self.jump_cursor(next, extend)
    }

    fn jump_cursor(&mut self, next: usize, extend: bool) -> Vec<ManagerEffect> {
        let pane = self.active_pane_mut();
        if next >= pane.visible.len() {
            return Vec::new();
        }
        if extend {
            let anchor = pane.selection_anchor.unwrap_or(pane.cursor.unwrap_or(next));
            pane.selection_anchor = Some(anchor);
            let (lo, hi) = if anchor <= next {
                (anchor, next)
            } else {
                (next, anchor)
            };
            pane.selected.clear();
            for i in lo..=hi {
                pane.selected.insert(i);
            }
        } else {
            pane.selected.clear();
            pane.selected.insert(next);
            pane.selection_anchor = Some(next);
        }
        pane.cursor = Some(next);
        self.refresh_preview_effect()
    }

    pub fn refresh_preview_effect(&mut self) -> Vec<ManagerEffect> {
        if !self.preview_open {
            self.preview = PreviewContent::Empty;
            return vec![ManagerEffect::ClearPreview];
        }
        let selected: Vec<FileEntry> = self
            .active_pane()
            .selected_entries()
            .into_iter()
            .cloned()
            .collect();
        if selected.is_empty() {
            self.preview = PreviewContent::Empty;
            return vec![ManagerEffect::ClearPreview];
        }
        if selected.len() > 1 {
            let total_size: u64 = selected.iter().map(|e| e.size).sum();
            self.preview = PreviewContent::Multiple {
                count: selected.len(),
                total_size,
            };
            return vec![ManagerEffect::ClearPreview];
        }
        let item = &selected[0];
        self.preview = PreviewContent::Loading {
            name: item.display_name.clone(),
        };
        vec![ManagerEffect::LoadPreview(item.path.clone())]
    }

    /// Plain status summary for the bottom bar (item count, selection count/size).
    pub fn status_summary(&self) -> String {
        let pane = self.active_pane();
        let total = pane.visible.len();
        let sel_count = pane.selected.len();
        if sel_count > 1 {
            let sel_bytes: u64 = pane
                .selected_entries()
                .iter()
                .filter(|e| !e.is_dir)
                .map(|e| e.size)
                .sum();
            if sel_bytes > 0 {
                format!("{sel_count} selected ({})", format_size(sel_bytes))
            } else {
                format!("{sel_count} selected")
            }
        } else if pane.is_global_search_active() {
            if pane.global_search_loading {
                "Searching...".to_string()
            } else if pane.global_search_truncated {
                format!("{total}+ results")
            } else if total == 1 {
                "1 result".to_string()
            } else {
                format!("{total} results")
            }
        } else if total == 1 {
            "1 item".to_string()
        } else {
            format!("{total} items")
        }
    }
}

fn trash_entry_to_file_entry(t: &TrashEntry, home: Option<&Path>, mime_db: &MimeDb) -> FileEntry {
    let display_name = t
        .original_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| t.entry_name.clone());
    let orig_parent = t
        .original_path
        .parent()
        .map(|p| shorten_home(p, home))
        .unwrap_or_else(|| "/".to_string());
    let subtitle = if t.deletion_date.is_empty() {
        Some(format!("From {orig_parent}"))
    } else {
        Some(format!(
            "From {orig_parent} ({})",
            t.deletion_date.replace('T', " ")
        ))
    };
    let mime = if t.is_dir {
        "inode/directory".to_string()
    } else {
        mime_db.guess_mime(&display_name)
    };
    FileEntry {
        name: display_name.clone().into(),
        display_name,
        path: t.files_path.clone(),
        subtitle,
        is_dir: t.is_dir,
        is_symlink: false,
        size: t.size,
        modified_secs: t.modified_secs,
        is_hidden: false,
        mime,
    }
}

fn edit_text_input(
    ti: &mut TextInput,
    key: ManagerKey,
    mods: KeyMods,
    effects: &mut Vec<ManagerEffect>,
) -> bool {
    if mods.ctrl && !mods.alt {
        match key {
            ManagerKey::Char('a') | ManagerKey::Char('A') => {
                ti.select_all();
                return false;
            }
            ManagerKey::Char('c') | ManagerKey::Char('C') => {
                if let Some(sel) = ti.selected_text() {
                    effects.push(ManagerEffect::SetTextClipboard(sel.to_string()));
                }
                return false;
            }
            ManagerKey::Char('x') | ManagerKey::Char('X') => {
                if let Some(sel) = ti.cut() {
                    effects.push(ManagerEffect::SetTextClipboard(sel));
                    return true;
                }
                return false;
            }
            _ => {}
        }
    }
    match key {
        ManagerKey::Backspace => ti.backspace(mods.ctrl),
        ManagerKey::Delete => ti.delete(mods.ctrl),
        ManagerKey::Left => {
            ti.move_left(mods.ctrl, mods.shift);
            false
        }
        ManagerKey::Right => {
            ti.move_right(mods.ctrl, mods.shift);
            false
        }
        ManagerKey::Home => {
            ti.move_home(mods.shift);
            false
        }
        ManagerKey::End => {
            ti.move_end(mods.shift);
            false
        }
        ManagerKey::Space => ti.insert(" "),
        ManagerKey::Char(c) if !mods.ctrl && !mods.alt => {
            let mut buf = [0u8; 4];
            ti.insert(c.encode_utf8(&mut buf))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_list::list_directory_sync;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_ID: AtomicUsize = AtomicUsize::new(1);

    struct TestEnv {
        root: PathBuf,
        home: PathBuf,
        docs: PathBuf,
        data_home: PathBuf,
    }

    impl TestEnv {
        fn new(label: &str) -> Self {
            let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "infynitae-files-mgr-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&root);
            let home = root.join("home");
            let docs = home.join("Documents");
            let data_home = root.join("xdg_data");
            fs::create_dir_all(&docs).unwrap();
            fs::create_dir_all(&data_home).unwrap();
            fs::write(home.join("alpha.txt"), b"alpha").unwrap();
            fs::write(docs.join("beta.txt"), b"beta").unwrap();
            Self {
                root,
                home,
                docs,
                data_home,
            }
        }

        fn make_state(&self) -> ManagerState {
            let places = Places {
                folders: vec![
                    crate::places::FolderPlace {
                        name: "Home".into(),
                        path: self.home.clone(),
                        is_home: true,
                        is_bookmark: false,
                    },
                    crate::places::FolderPlace {
                        name: "Documents".into(),
                        path: self.docs.clone(),
                        is_home: false,
                        is_bookmark: false,
                    },
                ],
                drives: Vec::new(),
            };
            let (mut st, fx) = ManagerState::new(
                self.home.clone(),
                places,
                Arc::new(MimeDb::default()),
                Some(self.home.clone()),
                Vec::new(),
                Some(self.data_home.clone()),
            );
            apply_loads_sync(&mut st, fx);
            st
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn apply_loads_sync(state: &mut ManagerState, effects: Vec<ManagerEffect>) {
        for eff in effects {
            if let ManagerEffect::LoadDir { pane, tab_idx, dir } = eff {
                let res = list_directory_sync(&dir, &state.mime_db);
                let _ = state.apply_dir_loaded(tab_idx, pane, dir, res);
            }
        }
    }

    #[test]
    fn tabs_and_split_view_state_transitions() {
        let env = TestEnv::new("tabs-split");
        let mut st = env.make_state();
        assert_eq!(st.tabs.len(), 1);
        assert_eq!(st.active_tab, 0);
        assert!(!st.is_split());

        // Ctrl+T opens a second tab.
        let fx = st.handle_key(
            ManagerKey::Char('t'),
            KeyMods {
                ctrl: true,
                ..Default::default()
            },
        );
        apply_loads_sync(&mut st, fx);
        assert_eq!(st.tabs.len(), 2);
        assert_eq!(st.active_tab, 1);

        // Navigate tab 2 into Documents while tab 1 stays in Home.
        let fx = st.navigate_to(env.docs.clone());
        apply_loads_sync(&mut st, fx);
        assert_eq!(st.tabs[0].left.current_dir, env.home);
        assert_eq!(st.tabs[1].left.current_dir, env.docs);

        // Ctrl+Tab cycles back to tab 0.
        let fx = st.handle_key(
            ManagerKey::Tab,
            KeyMods {
                ctrl: true,
                ..Default::default()
            },
        );
        apply_loads_sync(&mut st, fx);
        assert_eq!(st.active_tab, 0);

        // F3 enables split view on tab 0; right pane opens and becomes active.
        let fx = st.handle_key(ManagerKey::F3, KeyMods::default());
        apply_loads_sync(&mut st, fx);
        assert!(st.is_split());
        assert_eq!(st.current_tab().active_pane, PaneId::Right);

        // Navigate right pane to Documents; left stays on Home.
        let fx = st.navigate_to(env.docs.clone());
        apply_loads_sync(&mut st, fx);
        assert_eq!(st.current_tab().left.current_dir, env.home);
        assert_eq!(
            st.current_tab().right.as_ref().unwrap().current_dir,
            env.docs
        );

        // Tab switches active pane back to Left.
        let _ = st.handle_key(ManagerKey::Tab, KeyMods::default());
        assert_eq!(st.current_tab().active_pane, PaneId::Left);

        // Ctrl+\ disables split view cleanly.
        let _ = st.handle_key(
            ManagerKey::Char('\\'),
            KeyMods {
                ctrl: true,
                ..Default::default()
            },
        );
        assert!(!st.is_split());
        assert_eq!(st.current_tab().active_pane, PaneId::Left);

        // Ctrl+W closes tab 0, leaving 1 tab; Ctrl+Shift+T reopens it.
        let _ = st.handle_key(
            ManagerKey::Char('w'),
            KeyMods {
                ctrl: true,
                ..Default::default()
            },
        );
        assert_eq!(st.tabs.len(), 1);
        let fx = st.handle_key(
            ManagerKey::Char('t'),
            KeyMods {
                ctrl: true,
                shift: true,
                ..Default::default()
            },
        );
        apply_loads_sync(&mut st, fx);
        assert_eq!(st.tabs.len(), 2);
    }

    #[test]
    fn rename_trash_undo_new_folder_and_permanent_delete_flow() {
        let env = TestEnv::new("ops-flow");
        let mut st = env.make_state();

        // Select alpha.txt (index 1 because Documents folder sorts first).
        let alpha_vi = st
            .active_pane()
            .visible
            .iter()
            .position(|&ri| st.active_pane().raw_entries[ri].display_name == "alpha.txt")
            .unwrap();
        let _ = st.click_row(PaneId::Left, alpha_vi, KeyMods::default());

        // F2 inline rename with stem pre-selected ("alpha" in "alpha.txt").
        let _ = st.handle_key(ManagerKey::F2, KeyMods::default());
        assert!(matches!(st.inline_bar, Some(InlineBar::Rename { .. })));
        let _ = st.handle_text_paste("renamed");
        let fx = st.handle_key(ManagerKey::Enter, KeyMods::default());
        apply_loads_sync(&mut st, fx);
        assert!(env.home.join("renamed.txt").exists());
        assert!(!env.home.join("alpha.txt").exists());

        // Ctrl+Z undoes rename.
        let fx = st.handle_key(
            ManagerKey::Char('z'),
            KeyMods {
                ctrl: true,
                ..Default::default()
            },
        );
        apply_loads_sync(&mut st, fx);
        assert!(env.home.join("alpha.txt").exists());
        assert!(!env.home.join("renamed.txt").exists());

        // Delete moves alpha.txt to isolated temp Trash; browsing Trash shows it; Ctrl+Z restores it.
        let fx = st.handle_key(ManagerKey::Delete, KeyMods::default());
        apply_loads_sync(&mut st, fx);
        assert!(!env.home.join("alpha.txt").exists());
        let _ = st.open_place(ManagerPlaceTarget::Trash);
        assert!(st.active_pane().in_trash());
        assert_eq!(st.active_pane().trash_entries.len(), 1);

        let fx = st.handle_key(
            ManagerKey::Char('z'),
            KeyMods {
                ctrl: true,
                ..Default::default()
            },
        );
        apply_loads_sync(&mut st, fx);
        assert!(env.home.join("alpha.txt").exists());
        assert!(st.active_pane().trash_entries.is_empty());

        // Navigate back to Home, Shift+Delete prompts confirmation, Enter deletes permanently.
        let fx = st.navigate_to(env.home.clone());
        apply_loads_sync(&mut st, fx);
        let alpha_vi = st
            .active_pane()
            .visible
            .iter()
            .position(|&ri| st.active_pane().raw_entries[ri].display_name == "alpha.txt")
            .unwrap();
        let _ = st.click_row(PaneId::Left, alpha_vi, KeyMods::default());
        let _ = st.handle_key(
            ManagerKey::Delete,
            KeyMods {
                shift: true,
                ..Default::default()
            },
        );
        assert!(matches!(
            st.inline_bar,
            Some(InlineBar::ConfirmPermanentDelete { .. })
        ));
        let fx = st.handle_key(ManagerKey::Enter, KeyMods::default());
        apply_loads_sync(&mut st, fx);
        assert!(!env.home.join("alpha.txt").exists());
    }

    #[test]
    fn context_menu_keys_choose_items_and_never_reach_the_file_list() {
        let env = TestEnv::new("ctx-keys");
        let mut st = env.make_state();
        let alpha_vi = st
            .active_pane()
            .visible
            .iter()
            .position(|&ri| st.active_pane().raw_entries[ri].display_name == "alpha.txt")
            .unwrap();
        let _ = st.open_context_menu(PaneId::Left, Some(alpha_vi), (260.0, 180.0));
        let labels: Vec<&str> = st
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .map(|i| i.label.as_str())
            .collect();
        assert_eq!(
            labels,
            [
                "Open",
                "Open with",
                "Copy",
                "Cut",
                "Paste",
                "Rename",
                "Move to trash",
                "Properties",
                "Open terminal here"
            ]
        );
        let none = KeyMods::default();
        let key = |st: &mut ManagerState, k| {
            let _ = st.handle_key(k, none);
            st.context_menu.as_ref().map(|m| m.selected)
        };
        let cursor = st.active_pane().cursor;
        assert_eq!(key(&mut st, ManagerKey::Down), Some(Some(0)));
        assert_eq!(key(&mut st, ManagerKey::Up), Some(Some(8)));
        assert_eq!(key(&mut st, ManagerKey::Down), Some(Some(0)));
        // the arrows moved the menu's choice, not the file cursor under it
        assert_eq!(st.active_pane().cursor, cursor);
        // a letter: the next item starting with it, wrapping round
        assert_eq!(key(&mut st, ManagerKey::Char('o')), Some(Some(1)));
        assert_eq!(key(&mut st, ManagerKey::Char('O')), Some(Some(8)));
        assert_eq!(key(&mut st, ManagerKey::Char('o')), Some(Some(0)));
        // Paste is off (nothing copied): letters and arrows step over it
        assert_eq!(key(&mut st, ManagerKey::Char('p')), Some(Some(7)));
        assert_eq!(key(&mut st, ManagerKey::Char('c')), Some(Some(2)));
        assert_eq!(key(&mut st, ManagerKey::Down), Some(Some(3)));
        assert_eq!(key(&mut st, ManagerKey::Down), Some(Some(5)));
        assert_eq!(key(&mut st, ManagerKey::Char('x')), Some(Some(5)));
        assert_eq!(key(&mut st, ManagerKey::End), Some(Some(8)));
        // other keys do nothing while it is open; Enter runs the chosen item
        assert_eq!(key(&mut st, ManagerKey::Delete), Some(Some(8)));
        assert!(env.home.join("alpha.txt").exists());
        let _ = key(&mut st, ManagerKey::Char('p'));
        assert_eq!(key(&mut st, ManagerKey::Enter), None);
        assert!(st.properties.is_some());
    }

    fn assert_only(effects: Vec<ManagerEffect>, want: ManagerEffect) {
        // effects have no equality; their Debug text names every field
        assert_eq!(format!("{effects:?}"), format!("{:?}", [want]));
    }

    /// A program to add, and the runners only for Windows programs when `windows`.
    fn apps_state(env: &TestEnv, windows: bool) -> ManagerState {
        use std::os::unix::fs::PermissionsExt;
        let bin = env.root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let tools: &[&str] = if windows {
            &["infynitae-windows-run", "umu-run", "bwrap"]
        } else {
            &[]
        };
        for tool in tools {
            fs::write(bin.join(tool), "#!/bin/sh\n").unwrap();
            fs::set_permissions(bin.join(tool), fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(env.home.join("run.sh"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(env.home.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(env.home.join("setup.exe"), "MZ").unwrap();
        fs::write(env.home.join("tool.AppImage"), "x").unwrap();
        let mut st = env.make_state();
        st.apps.as_mut().unwrap().search_dirs = vec![bin];
        st
    }

    fn row_of(st: &ManagerState, name: &str) -> usize {
        let pane = st.active_pane();
        pane.visible
            .iter()
            .position(|&ri| pane.raw_entries[ri].display_name == name)
            .unwrap()
    }

    fn apps_label(st: &mut ManagerState, name: &str) -> Option<String> {
        let row = row_of(st, name);
        let _ = st.open_context_menu(PaneId::Left, Some(row), (260.0, 180.0));
        let menu = st.context_menu.take().unwrap();
        menu.items
            .into_iter()
            .map(|i| i.label)
            .find(|l| l.ends_with(" apps"))
    }

    fn choose(st: &mut ManagerState, name: &str, label: &str) -> Vec<ManagerEffect> {
        let row = row_of(st, name);
        let _ = st.open_context_menu(PaneId::Left, Some(row), (260.0, 180.0));
        let menu = st.context_menu.as_mut().unwrap();
        menu.selected = menu.items.iter().position(|i| i.label == label);
        let menu_has_it = menu.selected.is_some();
        assert!(menu_has_it, "no \"{label}\" for {name}");
        st.handle_key(ManagerKey::Enter, KeyMods::default())
    }

    #[test]
    fn the_menu_offers_apps_only_for_what_can_be_added() {
        let env = TestEnv::new("apps-menu");
        let mut st = apps_state(&env, false);
        assert_eq!(apps_label(&mut st, "alpha.txt"), None);
        assert_eq!(apps_label(&mut st, "Documents"), None);
        assert_eq!(apps_label(&mut st, "setup.exe"), None, "no Windows runner");
        assert_eq!(
            apps_label(&mut st, "run.sh").as_deref(),
            Some("Add to apps")
        );
        let file = env.home.join("run.sh");
        assert_only(
            choose(&mut st, "run.sh", "Add to apps"),
            ManagerEffect::AddToApps {
                file: file.clone(),
                move_it: false,
            },
        );
        added::add(st.apps.as_ref().unwrap(), &file, false).unwrap();
        assert_only(
            choose(&mut st, "run.sh", "Remove from apps"),
            ManagerEffect::RemoveFromApps(file),
        );
    }

    #[test]
    fn closing_while_an_app_is_added_warns_once() {
        let env = TestEnv::new("apps-close");
        let mut st = apps_state(&env, false);
        let file = env.home.join("run.sh");
        let _ = choose(&mut st, "run.sh", "Add to apps");
        assert!(st.request_quit().is_empty());
        assert!(st.notice.as_ref().unwrap().is_error);
        assert!(!st.should_quit);
        assert_only(st.request_quit(), ManagerEffect::Quit);

        let mut st = apps_state(&env, false);
        let _ = choose(&mut st, "run.sh", "Add to apps");
        let _ = st.apply_apps_finished(&file, Err("no".to_string()));
        assert_only(st.request_quit(), ManagerEffect::Quit);
    }

    #[test]
    fn an_appimage_asks_whether_to_move_it() {
        let env = TestEnv::new("apps-appimage");
        let mut st = apps_state(&env, false);
        let file = env.home.join("tool.AppImage");
        for move_it in [false, true] {
            assert!(choose(&mut st, "tool.AppImage", "Add to apps").is_empty());
            assert!(matches!(st.inline_bar, Some(InlineBar::AddAppImage { .. })));
            let fx = if move_it {
                st.alternate_inline_bar()
            } else {
                st.handle_key(ManagerKey::Enter, KeyMods::default())
            };
            assert_only(
                fx,
                ManagerEffect::AddToApps {
                    file: file.clone(),
                    move_it,
                },
            );
            assert!(st.inline_bar.is_none());
        }
    }

    #[test]
    fn opening_a_windows_program_asks_once_whether_to_run_or_add_it() {
        let env = TestEnv::new("apps-ask");
        let mut st = apps_state(&env, true);
        fs::write(env.home.join("other.exe"), "MZ").unwrap();
        let fx = st.refresh_active_tab_panes();
        apply_loads_sync(&mut st, fx);
        let open = |st: &mut ManagerState, name: &str| {
            let row = row_of(st, name);
            st.activate_row(PaneId::Left, row)
        };
        let file = env.home.join("setup.exe");

        assert!(open(&mut st, "setup.exe").is_empty());
        assert!(matches!(st.inline_bar, Some(InlineBar::RunOrAdd { .. })));
        // Escape answers nothing, so it asks again
        let _ = st.handle_key(ManagerKey::Escape, KeyMods::default());
        assert!(open(&mut st, "setup.exe").is_empty());
        let fx = st.handle_key(ManagerKey::Enter, KeyMods::default());
        assert_only(fx, ManagerEffect::OpenFile(file.clone()));
        assert_only(open(&mut st, "setup.exe"), ManagerEffect::OpenFile(file));

        assert!(open(&mut st, "other.exe").is_empty());
        assert_only(
            st.alternate_inline_bar(),
            ManagerEffect::AddToApps {
                file: env.home.join("other.exe"),
                move_it: false,
            },
        );
    }

    #[test]
    fn entries_follow_what_files_renames_moves_undoes_and_deletes() {
        let env = TestEnv::new("apps-follow");
        let mut st = apps_state(&env, false);
        added::add(st.apps.as_ref().unwrap(), &env.home.join("run.sh"), false).unwrap();
        let added_at = |st: &ManagerState, path: &Path| st.apps.as_ref().unwrap().is_added(path);
        let ctrl = |c| {
            (
                ManagerKey::Char(c),
                KeyMods {
                    ctrl: true,
                    ..Default::default()
                },
            )
        };
        let press = |st: &mut ManagerState, (key, mods)| {
            let fx = st.handle_key(key, mods);
            apply_loads_sync(st, fx.clone());
            fx
        };
        let select = |st: &mut ManagerState, name: &str| {
            let row = row_of(st, name);
            let _ = st.click_row(PaneId::Left, row, KeyMods::default());
        };

        select(&mut st, "run.sh");
        press(&mut st, (ManagerKey::F2, KeyMods::default()));
        let _ = st.handle_text_paste("go");
        press(&mut st, (ManagerKey::Enter, KeyMods::default()));
        assert!(added_at(&st, &env.home.join("go.sh")));
        press(&mut st, ctrl('z'));
        assert!(added_at(&st, &env.home.join("run.sh")));

        select(&mut st, "run.sh");
        press(&mut st, ctrl('x'));
        let fx = st.navigate_to(env.docs.clone());
        apply_loads_sync(&mut st, fx);
        let spec = press(&mut st, ctrl('v'))
            .into_iter()
            .find_map(|e| match e {
                ManagerEffect::StartJob(spec) => Some(spec),
                _ => None,
            })
            .unwrap();
        let outcome = crate::manager::ops::run_job_sync(
            spec,
            &Default::default(),
            crate::manager::ops::ConflictPolicy::Fixed(crate::manager::ops::ConflictChoice::Skip),
            |_| {},
        );
        let fx = st.apply_job_finished(outcome);
        apply_loads_sync(&mut st, fx);
        let moved = env.docs.join("run.sh");
        assert!(added_at(&st, &moved));

        select(&mut st, "run.sh");
        press(
            &mut st,
            (
                ManagerKey::Delete,
                KeyMods {
                    shift: true,
                    ..Default::default()
                },
            ),
        );
        press(&mut st, (ManagerKey::Enter, KeyMods::default()));
        assert!(!moved.exists());
        assert!(!added_at(&st, &moved));
    }

    #[test]
    fn context_menu_new_file_properties_trash_restore_and_empty() {
        let env = TestEnv::new("ctx-trash");
        let mut st = env.make_state();

        // Background context menu creates an empty file cleanly.
        let _ = st.open_context_menu(PaneId::Left, None, (220.0, 220.0));
        assert!(st.context_menu.is_some());
        let _ = st.trigger_context_action(ContextMenuAction::NewFile);
        assert!(matches!(st.inline_bar, Some(InlineBar::NewFile(_))));
        let _ = st.handle_text_paste("scratch.txt");
        let fx = st.handle_key(ManagerKey::Enter, KeyMods::default());
        apply_loads_sync(&mut st, fx);
        assert!(env.home.join("scratch.txt").exists());

        // Row context menu opens OpenTerminalHere and Properties cleanly.
        let scratch_vi = st
            .active_pane()
            .visible
            .iter()
            .position(|&ri| st.active_pane().raw_entries[ri].display_name == "scratch.txt")
            .unwrap();
        let _ = st.open_context_menu(PaneId::Left, Some(scratch_vi), (260.0, 180.0));
        let fx = st.trigger_context_action(ContextMenuAction::OpenTerminalHere);
        assert!(fx
            .iter()
            .any(|e| matches!(e, ManagerEffect::OpenTerminal(d) if *d == env.home)));

        let _ = st.open_context_menu(PaneId::Left, Some(scratch_vi), (260.0, 180.0));
        let _ = st.trigger_context_action(ContextMenuAction::Properties);
        assert_eq!(
            st.properties.as_ref().map(|p| p.name.as_str()),
            Some("scratch.txt")
        );
        // Escape closes Properties.
        let _ = st.handle_key(ManagerKey::Escape, KeyMods::default());
        assert!(st.properties.is_none());

        // Trash two files, restore one from Trash view, then empty the remaining one.
        let fx = st.move_selected_to_trash();
        apply_loads_sync(&mut st, fx);
        let alpha_vi = st
            .active_pane()
            .visible
            .iter()
            .position(|&ri| st.active_pane().raw_entries[ri].display_name == "alpha.txt")
            .unwrap();
        let _ = st.click_row(PaneId::Left, alpha_vi, KeyMods::default());
        let fx = st.move_selected_to_trash();
        apply_loads_sync(&mut st, fx);

        let _ = st.open_place(ManagerPlaceTarget::Trash);
        assert_eq!(st.active_pane().trash_entries.len(), 2);

        // Restore the first item shown in Trash.
        let _ = st.click_row(PaneId::Left, 0, KeyMods::default());
        let restored_orig = st.active_pane().selected_trash_entries()[0]
            .original_path
            .clone();
        let fx = st.restore_selected_from_trash();
        apply_loads_sync(&mut st, fx);
        assert!(restored_orig.exists());
        assert_eq!(st.active_pane().trash_entries.len(), 1);

        // Empty trash asks confirmation first, then clears the remaining item.
        st.prompt_empty_trash();
        assert!(matches!(
            st.inline_bar,
            Some(InlineBar::ConfirmEmptyTrash { count: 1, .. })
        ));
        let fx = st.confirm_inline_bar();
        apply_loads_sync(&mut st, fx);
        assert!(st.active_pane().trash_entries.is_empty());
    }

    #[test]
    fn ipc_requests_open_tabs_and_select_target_files() {
        let env = TestEnv::new("ipc-state");
        fs::write(env.docs.join(".secret"), b"hidden").unwrap();
        let mut st = env.make_state();
        assert_eq!(st.tabs.len(), 1);

        // OpenTab with a directory opens a new tab at that folder.
        let fx = st.apply_ipc_request(IpcRequest::OpenTab {
            path: Some(env.docs.clone()),
        });
        apply_loads_sync(&mut st, fx);
        assert_eq!(st.tabs.len(), 2);
        assert_eq!(st.active_tab, 1);
        assert_eq!(st.active_pane().current_dir, env.docs);

        // Select opens parent folder and selects the named file (enabling hidden for dotfiles).
        let fx = st.apply_ipc_request(IpcRequest::Select {
            path: env.docs.join(".secret"),
        });
        apply_loads_sync(&mut st, fx);
        assert_eq!(st.tabs.len(), 3);
        assert_eq!(st.active_pane().current_dir, env.docs);
        assert!(st.active_pane().show_hidden);
        let sel = st.active_pane().selected_entries();
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].display_name, ".secret");

        // OpenTab with None defaults to Home.
        let fx = st.apply_ipc_request(IpcRequest::OpenTab { path: None });
        apply_loads_sync(&mut st, fx);
        assert_eq!(st.tabs.len(), 4);
        assert_eq!(st.active_pane().current_dir, env.home);
    }

    #[test]
    fn places_drive_context_menu_and_live_mount_refresh() {
        let env = TestEnv::new("drives-menu");
        let usb_dir = env.root.join("usb_mount");
        fs::create_dir_all(&usb_dir).unwrap();
        let mut st = env.make_state();

        let root_drive = DrivePlace {
            name: "I".into(),
            mount_point: PathBuf::from("/"),
            device: "/dev/nvme0n1p1".into(),
            removable: false,
            mounted: true,
            total_bytes: 100,
            available_bytes: 50,
        };
        let usb_drive = DrivePlace {
            name: "USB Stick".into(),
            mount_point: usb_dir.clone(),
            device: "/dev/sdb1".into(),
            removable: true,
            mounted: true,
            total_bytes: 100,
            available_bytes: 50,
        };
        let _ = st.update_drives(vec![root_drive.clone(), usb_drive.clone()]);
        assert_eq!(st.places.drives.len(), 2);

        // Root drive menu offers Open and Open in new tab, never Eject or Format.
        st.open_place_context_menu(ManagerPlaceTarget::Drive(0), (40.0, 200.0));
        let root_actions: Vec<ContextMenuAction> = st
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .map(|i| i.action)
            .collect();
        assert_eq!(
            root_actions,
            vec![
                ContextMenuAction::OpenPlace,
                ContextMenuAction::OpenInNewTab
            ]
        );

        // Removable drive menu offers Open, Open in new tab, Eject, and Format.
        st.open_place_context_menu(ManagerPlaceTarget::Drive(1), (40.0, 240.0));
        let usb_actions: Vec<ContextMenuAction> = st
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .map(|i| i.action)
            .collect();
        assert_eq!(
            usb_actions,
            vec![
                ContextMenuAction::OpenPlace,
                ContextMenuAction::OpenInNewTab,
                ContextMenuAction::EjectDrive,
                ContextMenuAction::FormatDrive,
            ]
        );
        let fx = st.trigger_context_action(ContextMenuAction::EjectDrive);
        assert!(fx
            .iter()
            .any(|e| matches!(e, ManagerEffect::EjectDrive(d) if d.device == "/dev/sdb1")));

        // Open USB drive, simulate removal from mountinfo + deleted mount dir -> falls back to Home.
        let fx = st.navigate_to(usb_dir.clone());
        apply_loads_sync(&mut st, fx);
        assert_eq!(st.active_pane().current_dir, usb_dir);
        fs::remove_dir(&usb_dir).unwrap();
        let fx = st.update_drives(vec![root_drive]);
        apply_loads_sync(&mut st, fx);
        assert_eq!(st.places.drives.len(), 1);
        assert_eq!(st.active_pane().current_dir, env.home);
    }

    #[test]
    fn global_search_scope_and_sidebar_bookmarks_writeback() {
        let env = TestEnv::new("search-bm");
        let projects = env.home.join("My Projects");
        fs::create_dir_all(&projects).unwrap();
        let report = projects.join("report.txt");
        fs::write(&report, b"summary").unwrap();

        let bm_file = env.root.join("config/gtk-3.0/bookmarks");
        let mut st = env.make_state();
        st.bookmarks_path = Some(bm_file.clone());

        // Toggle global search scope and type query -> emits RunGlobalSearch.
        let _ = st.toggle_search_scope();
        assert_eq!(st.active_pane().search_scope, SearchScope::All);
        assert_eq!(st.focus, ManagerFocus::Search);
        let fx = st.handle_text_paste("report");
        assert!(st.active_pane().global_search_loading);
        assert!(fx.iter().any(|e| matches!(
            e,
            ManagerEffect::RunGlobalSearch {
                pane: PaneId::Left,
                tab_idx: 0,
                query
            } if query == "report"
        )));

        // Deliver stubbed global search result.
        let entry = crate::manager::search::entry_from_search_path(
            report.clone(),
            Some(&env.home),
            &st.mime_db,
        )
        .unwrap();
        let _ = st.apply_global_search_loaded(
            0,
            PaneId::Left,
            "report".to_string(),
            Ok(SearchResult {
                entries: vec![entry],
                truncated: true,
            }),
        );
        assert!(!st.active_pane().global_search_loading);
        assert_eq!(st.active_pane().visible.len(), 1);
        assert_eq!(
            st.active_pane().visible_entry(0).unwrap().display_name,
            "report.txt"
        );
        assert_eq!(st.status_summary(), "1+ results");

        // Toggling scope back to Folder cancels global search and restores folder entries.
        let fx = st.toggle_search_scope();
        assert!(fx
            .iter()
            .any(|e| matches!(e, ManagerEffect::CancelGlobalSearch { pane: PaneId::Left })));
        assert_eq!(st.active_pane().search_scope, SearchScope::Folder);

        // Navigate into "My Projects" and bookmark via Ctrl+D -> writes isolated bookmarks file.
        let fx = st.navigate_to(projects.clone());
        apply_loads_sync(&mut st, fx);
        let _ = st.handle_key(
            ManagerKey::Char('d'),
            KeyMods {
                ctrl: true,
                ..Default::default()
            },
        );
        assert!(st.is_bookmarked(&projects));
        let disk_text = fs::read_to_string(&bm_file).unwrap();
        assert!(disk_text.contains("My%20Projects"));

        // Right-click the new bookmark in Places -> offers Remove bookmark -> removes from sidebar & file.
        let bm_idx = st
            .places
            .folders
            .iter()
            .position(|f| f.path == projects)
            .unwrap();
        st.open_place_context_menu(ManagerPlaceTarget::Folder(bm_idx), (40.0, 120.0));
        assert!(st
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .any(|i| i.action == ContextMenuAction::RemoveBookmark));
        let _ = st.trigger_context_action(ContextMenuAction::RemoveBookmark);
        assert!(!st.is_bookmarked(&projects));
        assert!(fs::read_to_string(&bm_file).unwrap().trim().is_empty());
    }

    #[test]
    fn unmounted_drive_click_mounts_and_navigates_on_success() {
        let env = TestEnv::new("unmounted-drive");
        let mounted_target = env.root.join("run/media/alice/Photos");
        fs::create_dir_all(&mounted_target).unwrap();
        let mut st = env.make_state();

        let unmounted = DrivePlace {
            name: "Photos".into(),
            mount_point: PathBuf::new(),
            device: "/dev/sdc1".into(),
            removable: true,
            mounted: false,
            total_bytes: 32_000_000_000,
            available_bytes: 0,
        };
        let _ = st.update_drives(vec![unmounted]);

        // Context menu for an unmounted removable drive offers Mount and Format.
        st.open_place_context_menu(ManagerPlaceTarget::Drive(0), (40.0, 200.0));
        let actions: Vec<ContextMenuAction> = st
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .map(|i| i.action)
            .collect();
        assert_eq!(
            actions,
            vec![
                ContextMenuAction::MountDrive,
                ContextMenuAction::FormatDrive
            ]
        );

        // Clicking the unmounted drive emits MountDrive instead of navigating to an empty path.
        let fx = st.open_place(ManagerPlaceTarget::Drive(0));
        assert!(fx
            .iter()
            .any(|e| matches!(e, ManagerEffect::MountDrive(d) if d.device == "/dev/sdc1")));

        // Applying a successful mount result navigates the active pane to the new mount point.
        let fx = st.apply_drive_action_result(DriveActionResult {
            message: "Mounted Photos".into(),
            is_error: false,
            reload_places: true,
            navigate_to: Some(mounted_target.clone()),
        });
        apply_loads_sync(&mut st, fx);
        assert_eq!(st.active_pane().current_dir, mounted_target);
    }

    #[test]
    fn grid_view_shortcuts_and_arrow_navigation() {
        let env = TestEnv::new("grid-nav");
        let grid_dir = env.root.join("grid_items");
        fs::create_dir_all(&grid_dir).unwrap();
        for i in 0..7 {
            fs::write(grid_dir.join(format!("item-{i}.txt")), b"x").unwrap();
        }
        let mut st = env.make_state();
        let fx = st.navigate_to(grid_dir);
        apply_loads_sync(&mut st, fx);
        assert_eq!(st.active_pane().view_mode, ViewMode::List);
        assert_eq!(st.active_pane().visible.len(), 7);

        let ctrl = KeyMods {
            ctrl: true,
            ..Default::default()
        };
        let none = KeyMods::default();

        // Ctrl+2 switches to Grid view; Ctrl+1 returns to List view.
        let _ = st.handle_key(ManagerKey::Char('2'), ctrl);
        assert_eq!(st.active_pane().view_mode, ViewMode::Grid);

        // Simulate 3 columns in the pane layout.
        st.active_pane_mut().grid_cols = 3;
        st.active_pane_mut().cursor = Some(0);
        st.active_pane_mut().selected.clear();
        st.active_pane_mut().selected.insert(0);

        let _ = st.handle_key(ManagerKey::Right, none);
        assert_eq!(st.active_pane().cursor, Some(1));

        let _ = st.handle_key(ManagerKey::Down, none);
        assert_eq!(st.active_pane().cursor, Some(4));

        let _ = st.handle_key(ManagerKey::Left, none);
        assert_eq!(st.active_pane().cursor, Some(3));

        let _ = st.handle_key(ManagerKey::Up, none);
        assert_eq!(st.active_pane().cursor, Some(0));

        let _ = st.handle_key(ManagerKey::Char('1'), ctrl);
        assert_eq!(st.active_pane().view_mode, ViewMode::List);
    }

    #[test]
    fn start_drop_transfer_skips_noop_and_respects_active_job() {
        let env = TestEnv::new("drop-transfer");
        let src_dir = env.root.join("src");
        let dst_dir = env.root.join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        let file = src_dir.join("doc.txt");
        fs::write(&file, b"hello").unwrap();

        let mut st = env.make_state();

        // Empty or same-parent drops are no-ops.
        assert!(st
            .start_drop_transfer(vec![], dst_dir.clone(), false)
            .is_empty());
        assert!(st
            .start_drop_transfer(vec![file.clone()], src_dir.clone(), false)
            .is_empty());
        assert!(st.active_job.is_none());

        // Real drop emits StartJob with requested kind and sets active_job.
        let fx = st.start_drop_transfer(vec![file.clone()], dst_dir.clone(), true);
        assert_eq!(fx.len(), 1);
        match &fx[0] {
            ManagerEffect::StartJob(spec) => {
                assert_eq!(spec.kind, JobKind::Copy);
                assert_eq!(spec.sources, vec![file.clone()]);
                assert_eq!(spec.dest_dir, dst_dir);
            }
            other => panic!("expected StartJob, got {other:?}"),
        }
        assert!(st.active_job.is_some());

        // A second drop while a job is active is rejected with an error notice.
        let fx2 = st.start_drop_transfer(vec![file], dst_dir, false);
        assert!(fx2.is_empty());
        assert!(st.notice.as_ref().is_some_and(|n| n.is_error));
    }

    #[test]
    fn multiselect_open_hover_enter_menu_anchor_and_text_context_menu() {
        let env = TestEnv::new("ctx-polish");
        fs::write(env.home.join("a.txt"), b"a").unwrap();
        fs::write(env.home.join("b.txt"), b"b").unwrap();

        let mut st = env.make_state();
        let entries = crate::fs_list::list_directory_sync(&env.home, &st.mime_db);
        let _ = st.apply_dir_loaded(0, PaneId::Left, env.home.clone(), entries);

        // Select two files (skipping Documents dir at row 0), open context menu, hover Open (index 0) and press Enter: opens both!
        let idx_a = st
            .active_pane()
            .visible
            .iter()
            .position(|&ri| st.active_pane().raw_entries[ri].name == "a.txt")
            .expect("a.txt row");
        let idx_b = st
            .active_pane()
            .visible
            .iter()
            .position(|&ri| st.active_pane().raw_entries[ri].name == "b.txt")
            .expect("b.txt row");
        let _ = st.click_row(PaneId::Left, idx_a, KeyMods::default());
        let _ = st.click_row(
            PaneId::Left,
            idx_b,
            KeyMods {
                ctrl: true,
                ..KeyMods::default()
            },
        );
        let _ = st.open_context_menu(PaneId::Left, Some(idx_b), (300.0, 200.0));
        st.context_menu.as_mut().unwrap().hovered = Some(0);
        let fx = st.handle_key(ManagerKey::Enter, KeyMods::default());
        let opened: Vec<&PathBuf> = fx
            .iter()
            .filter_map(|e| match e {
                ManagerEffect::OpenFile(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(
            opened.len(),
            2,
            "multi-select Open must open every selected file"
        );

        // Menu key uses menu_anchor rather than a fixed coordinate.
        st.menu_anchor = Some((412.0, 288.0));
        let _ = st.handle_key(ManagerKey::Menu, KeyMods::default());
        assert_eq!(st.context_menu.as_ref().unwrap().pos, (412.0, 288.0));
        let _ = st.handle_key(ManagerKey::Escape, KeyMods::default());
        assert!(st.context_menu.is_none());

        // Text-field context menu on search box: Select all, Copy, Cut, Paste.
        st.active_pane_mut().search_input.set_text("notes");
        st.open_text_context_menu(ManagerFocus::Search, (500.0, 80.0));
        assert!(st.context_menu.is_some());
        let _ = st.trigger_context_action(ContextMenuAction::TextSelectAll);
        assert_eq!(st.active_pane().search_input.selected_text(), Some("notes"));
        st.open_text_context_menu(ManagerFocus::Search, (500.0, 80.0));
        let fx_copy = st.trigger_context_action(ContextMenuAction::TextCopy);
        assert!(matches!(
            fx_copy.as_slice(),
            [ManagerEffect::SetTextClipboard(s)] if s == "notes"
        ));
        st.open_text_context_menu(ManagerFocus::Search, (500.0, 80.0));
        let fx_cut = st.trigger_context_action(ContextMenuAction::TextCut);
        assert!(fx_cut
            .iter()
            .any(|e| matches!(e, ManagerEffect::SetTextClipboard(s) if s == "notes")));
        assert!(st.active_pane().search_input.is_empty());
        st.open_text_context_menu(ManagerFocus::Search, (500.0, 80.0));
        let fx_paste = st.trigger_context_action(ContextMenuAction::TextPaste);
        assert!(matches!(
            fx_paste.as_slice(),
            [ManagerEffect::RequestTextPaste]
        ));
    }

    #[test]
    fn list_view_left_right_and_typeahead_jump_work() {
        let env = TestEnv::new("files-arrows-typeahead");
        let sub = env.home.join("beta_dir");
        fs::create_dir_all(&sub).unwrap();
        fs::write(env.home.join("alpha.txt"), b"a").unwrap();
        fs::write(env.home.join("gamma.txt"), b"g").unwrap();
        fs::write(sub.join("inside.txt"), b"i").unwrap();

        let mut st = env.make_state();
        st.active_pane_mut().view_mode = ViewMode::List;
        st.focus = ManagerFocus::FileList;

        // Type-ahead 'g' jumps to gamma.txt; Cyrillic 'ф' (layout key for 'a') jumps to alpha.txt.
        let _ = st.handle_key(ManagerKey::Char('g'), KeyMods::default());
        let cur = st.active_pane().cursor.unwrap();
        assert_eq!(
            st.active_pane().visible_entry(cur).unwrap().name,
            "gamma.txt"
        );

        let _ = st.handle_key(ManagerKey::Char('ф'), KeyMods::default());
        let cur = st.active_pane().cursor.unwrap();
        assert_eq!(
            st.active_pane().visible_entry(cur).unwrap().name,
            "alpha.txt"
        );

        // Right on a regular file does not launch it; Right on a directory enters it; Left goes up.
        let fx_file = st.handle_key(ManagerKey::Right, KeyMods::default());
        assert!(fx_file.is_empty());

        let _ = st.handle_key(ManagerKey::Char('b'), KeyMods::default());
        let cur = st.active_pane().cursor.unwrap();
        assert_eq!(
            st.active_pane().visible_entry(cur).unwrap().name,
            "beta_dir"
        );
        let _ = st.handle_key(ManagerKey::Right, KeyMods::default());
        assert_eq!(st.active_pane().current_dir, sub);

        let _ = st.handle_key(ManagerKey::Left, KeyMods::default());
        assert_eq!(st.active_pane().current_dir, env.home);
    }
}
