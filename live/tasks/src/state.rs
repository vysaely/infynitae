//! What the window shows and what a key or click does to it. No Wayland and no signals here: a
//! change that reaches past the window is returned as an [`Effect`].

use crate::about::About;
use crate::apps::{Group, Key, Kind};
use crate::history::History;
use crate::instance::WindowMode;
use crate::lists::{Service, Startup, Verb};
use crate::procs::Proc;
use crate::screens::{Field, Screen};
use crate::settings::{self, Change};
use crate::system::Series;
use infynitae_settings::config::{ConfigData, FileEntry};
use infynitae_settings::pages::{self, keys, Page};
use infynitae_settings::search::{self, Doc, Found, Group as Heading, Static};
use infynitae_settings::After;
use std::cmp::Ordering;
use std::collections::HashMap;

/// The System Monitor pages, Ctrl+1 to Ctrl+4.
pub const TABS: [Page; 4] = [
    Page::Processes,
    Page::Performance,
    Page::Startup,
    Page::History,
];

/// What a search result opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// a Settings row, by its page and key
    Setting(Page, &'static str),
    Page(Page),
    /// an index into [`State::file_keys`]: opened in the config file
    File(usize),
    App(Key),
    /// an index into the services
    Service(usize),
    /// an index into the startup list
    Start(usize),
}

/// A line of a Settings page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Heading(&'static str),
    /// an index into [`State::shown`]
    Setting(usize),
    /// a choice of the open pick: the row, then the choice
    Choice(usize, usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Name,
    Cpu,
    Memory,
    Gpu,
}

/// A column of the Details table, which lists every process on its own row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    Name,
    Pid,
    Parent,
    User,
    State,
    Cpu,
    Memory,
    Gpu,
    Vram,
}

impl Detail {
    /// The columns the chooser offers, in the order they stand; the name is always shown.
    pub const CHOICES: [Detail; 8] = [
        Detail::Pid,
        Detail::Parent,
        Detail::User,
        Detail::State,
        Detail::Cpu,
        Detail::Memory,
        Detail::Gpu,
        Detail::Vram,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Detail::Name => "Name",
            Detail::Pid => "PID",
            Detail::Parent => "Parent",
            Detail::User => "User",
            Detail::State => "State",
            Detail::Cpu => "CPU",
            Detail::Memory => "Memory",
            Detail::Gpu => "GPU",
            Detail::Vram => "Video memory",
        }
    }
}

/// Names and numbers from A up, amounts from the largest down; the same, by PID.
fn by_detail(column: Detail, a: &Proc, b: &Proc) -> Ordering {
    let most = |a: Option<f32>, b: Option<f32>| b.unwrap_or(-1.0).total_cmp(&a.unwrap_or(-1.0));
    let order = match column {
        Detail::Name => {
            let lower = |s: &'_ str| s.chars().flat_map(char::to_lowercase).collect::<String>();
            lower(&a.name).cmp(&lower(&b.name))
        }
        Detail::Pid => Ordering::Equal,
        Detail::Parent => a.ppid.cmp(&b.ppid),
        Detail::User => a.uid.cmp(&b.uid),
        Detail::State => a.state.cmp(&b.state),
        Detail::Cpu => most(a.cpu, b.cpu),
        Detail::Memory => b.mem.cmp(&a.mem),
        Detail::Gpu => most(a.gpu, b.gpu),
        Detail::Vram => b.vram.cmp(&a.vram),
    };
    order.then(a.pid.cmp(&b.pid))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Head(Kind),
    /// an index into [`State::groups`]
    Group(usize),
    /// a process of the open group: an index into the processes
    Proc(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    End,
    Kill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextAction {
    ToggleExpand,
    OpenFolder,
    CopyCommand,
    End,
    Kill,
    TextCopy,
    TextPaste,
    TextClear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextTarget {
    Search,
    Setting(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextItem {
    pub label: &'static str,
    pub action: ContextAction,
    pub enabled: bool,
    pub danger: bool,
    pub separator_before: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextMenu {
    pub pos: (f64, f64),
    pub items: Vec<ContextItem>,
    pub selected: Option<usize>,
    pub hovered: Option<usize>,
    pub text_target: Option<TextTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// the signal, the app's name, and each process as (pid, start)
    Signal(Signal, String, Vec<(u32, u64)>),
    OpenFolder(u32),
    /// give the process (pid, start) this nice value
    Lower(u32, u64, i32),
    /// copy plain text to the clipboard
    Copy(String),
    /// copy the chosen process's command line to the clipboard
    CopyCommand,
    /// paste plain text from the clipboard into the active search or setting text box
    PasteText(TextTarget),
    /// read the list of the tab just opened
    Load(Page),
    /// read the config, for a Settings page or the search
    ReadConfig,
    /// written one after the other: a swap frees the keys before it takes them
    Change(Vec<Change>),
    /// wait for the next keys pressed, for the shortcut being changed
    Capture,
    /// open the config file at this key's line
    OpenFile(String),
    /// an index into the startup list: turn it the other way
    Toggle(usize),
    /// an index into the services
    Service(usize, Verb),
    Log(usize),
    Run(Act),
    /// a screen's change as a shell line, and the config key it writes
    Screen(String, String),
}

/// One-shot window actions (About page & History log actions).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Update,
    OpenConfig,
    Save,
    /// the last Settings change, back to the value before it
    Undo,
    /// export History app usage to ~/infynitae-history.csv
    ExportHistory,
    /// clear saved History and monitor.log
    ClearHistory,
}

/// What a click lands on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Tab(Page),
    Sort(Column),
    /// an index into [`State::rows`]
    Row(usize),
    /// the Processes page between its apps and the Details table
    Table,
    /// the Details table's column chooser, open or put away
    Columns,
    /// a column of the Details table, shown or hidden
    Column(Detail),
    SortTable(Detail),
    /// an index into [`State::table`]
    TableRow(usize),
    OpenFolder,
    End,
    Kill,
    ConfirmKill,
    /// the chosen process's parent
    Parent,
    /// the chosen process's unit, on the Services page: the window knows its name
    Unit,
    /// the chosen process's command line, to the clipboard: the window knows it
    CopyCommand,
    /// lower the chosen process's priority from this nice value
    Lower(i32),
    Cancel,
    Toggle(usize),
    Service(usize, Verb),
    Log(usize),
    /// an index into [`State::found`]
    Found(usize),
    /// a Settings row's control, by the row's key
    Switch(&'static str),
    Pick(&'static str),
    Choice(&'static str, usize),
    /// where along the slider the window works out from the pointer: [`State::slide`]
    Slide(&'static str),
    Step(&'static str, i64),
    Type(&'static str),
    /// a shortcut's keys: take the next ones pressed
    Capture(&'static str),
    /// give the shortcut in [`State::conflict`] its keys, and the other one this one's
    Swap,
    Run(Act),
    /// the sidebar search box (for right-click text context menu)
    Search,
    /// context menu backdrop and card background (prevent click bleed-through)
    MenuBackdrop,
    MenuBg,
    MenuItem(usize, ContextAction),
    /// an index into [`State::screens`], the field, and an index into its choices
    Screen(usize, Field, usize),
}

/// Keys just taken for a shortcut that another shortcut uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub key: &'static str,
    pub chord: String,
    pub other: keys::KeyRow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Tab { shift: bool },
    Menu,
    PageUp,
    PageDown,
    Enter,
    Escape,
    Backspace,
    BackspaceWord,
    ClearInput,
    Delete { shift: bool },
    NextTab,
    PrevTab,
    TabNumber(usize),
    Char(char),
}

pub struct State {
    pub mode: WindowMode,
    pub tab: Page,
    pub sort: Column,
    /// the sidebar's search; while it holds a word the results show in place of the page
    pub search: String,
    pub found: Vec<Found<Answer>>,
    /// the result Enter opens
    pub found_at: usize,
    pub selected: Option<Key>,
    /// the app whose processes are listed under it
    pub open: Option<Key>,
    /// the process (pid, start) whose details the right card shows
    pub chosen: Option<(u32, u64)>,
    /// the first row shown of the tab's list
    pub scroll: usize,
    /// the app a Kill is waiting to be confirmed for
    pub confirm: Option<Key>,
    /// what failed last, until the next key or click
    pub message: Option<String>,
    pub groups: Vec<Group>,
    pub rows: Vec<Row>,
    /// the Details table in place of the apps: one row per process, off until asked for
    pub table_on: bool,
    /// its rows, as indices into the processes, sorted
    pub table: Vec<usize>,
    pub table_sort: Detail,
    /// its columns after the name, in the order of [`Detail::CHOICES`]
    pub columns: Vec<Detail>,
    pub choosing_columns: bool,
    /// each group's CPU over the last minute
    pub lines: HashMap<Key, Series>,
    pub startup: Option<Startup>,
    pub services: Option<Vec<Service>>,
    pub history: Option<History>,
    pub uid: u32,
    /// read when a Settings page or the search first needs it
    pub config: Option<ConfigData>,
    /// the Settings rows this machine shows, of every page
    pub shown: Vec<pages::Row>,
    /// the config file's keys no page shows
    pub file_keys: Vec<FileEntry>,
    /// the row a search result opened
    pub marked: Option<&'static str>,
    /// keyboard-selected row on list tabs (`Services`, `Startup`)
    pub list_sel: Option<usize>,
    /// the text row being typed in, and what is typed
    pub typing: Option<(&'static str, String)>,
    pub open_pick: Option<&'static str>,
    /// keyboard-highlighted choice index inside `open_pick`
    pub pick_sel: Option<usize>,
    /// rows changed here that take effect at the next start or login
    pub waiting: Vec<&'static str>,
    /// the shortcut waiting for the next keys pressed
    pub capturing: Option<&'static str>,
    pub conflict: Option<Conflict>,
    /// the About page's facts, read each time it opens
    pub about: Option<About>,
    /// the Display page's screens, read each time it opens
    pub screens: Option<Vec<Screen>>,
    /// the unit the Services page scrolls to once its list is read
    pub wanted_unit: Option<String>,
    /// right-click or Menu-key context menu (process row or text field)
    pub menu: Option<ContextMenu>,
    /// layout anchor for Menu / Shift+F10
    pub menu_anchor: Option<(f64, f64)>,
}

fn by(column: Column, a: &Group, b: &Group) -> Ordering {
    let order = match column {
        Column::Name => Ordering::Equal,
        Column::Cpu => b.cpu.unwrap_or(-1.0).total_cmp(&a.cpu.unwrap_or(-1.0)),
        Column::Memory => b.mem.cmp(&a.mem),
        Column::Gpu => b.gpu.unwrap_or(-1.0).total_cmp(&a.gpu.unwrap_or(-1.0)),
    };
    order.then_with(|| {
        let lower = |s: &'_ str| s.chars().flat_map(char::to_lowercase).collect::<String>();
        match column {
            Column::Name => lower(&a.name).cmp(&lower(&b.name)),
            _ => b.mem.cmp(&a.mem),
        }
    })
}

/// The next lower priority from `nice`: normal, below normal (10), lowest (19). Raising it back
/// needs root, which this window does not ask for.
pub fn lower(nice: i32) -> Option<i32> {
    match nice {
        n if n < 10 => Some(10),
        n if n < 19 => Some(19),
        _ => None,
    }
}

impl State {
    #[cfg(test)]
    pub fn new(uid: u32) -> Self {
        Self::new_in_mode(uid, WindowMode::Tasks)
    }

    pub fn new_in_mode(uid: u32, mode: WindowMode) -> Self {
        Self {
            mode,
            tab: mode.default_page(),
            sort: Column::Cpu,
            search: String::new(),
            found: Vec::new(),
            found_at: 0,
            selected: None,
            open: None,
            chosen: None,
            scroll: 0,
            confirm: None,
            message: None,
            groups: Vec::new(),
            rows: Vec::new(),
            table_on: false,
            table: Vec::new(),
            table_sort: Detail::Cpu,
            columns: vec![Detail::Pid, Detail::User, Detail::Cpu, Detail::Memory],
            choosing_columns: false,
            lines: HashMap::new(),
            startup: None,
            services: None,
            history: None,
            uid,
            config: None,
            shown: Vec::new(),
            file_keys: Vec::new(),
            marked: None,
            list_sel: None,
            typing: None,
            open_pick: None,
            pick_sel: None,
            waiting: Vec::new(),
            capturing: None,
            conflict: None,
            about: None,
            screens: None,
            wanted_unit: None,
            menu: None,
            menu_anchor: None,
        }
    }

    /// A new read of the processes.
    pub fn set_groups(&mut self, groups: Vec<Group>, procs: &[Proc]) {
        for g in &groups {
            self.lines.entry(g.key.clone()).or_default().push(g.cpu);
        }
        if self.lines.len() > groups.len() {
            let live: std::collections::HashSet<&Key> = groups.iter().map(|g| &g.key).collect();
            self.lines.retain(|k, _| live.contains(k));
        }
        self.groups = groups;
        if self
            .confirm
            .as_ref()
            .is_some_and(|k| self.group_of(k).is_none())
        {
            self.confirm = None;
        }
        let target = (self.selected.clone(), self.chosen);
        if !procs.iter().any(|p| Some((p.pid, p.start)) == self.chosen) {
            self.chosen = None;
        }
        self.arrange();
        // A process menu acts on the selection, so it closes when what it was opened on ends.
        if self.menu.as_ref().is_some_and(|m| m.text_target.is_none())
            && target != (self.selected.clone(), self.chosen)
        {
            self.menu = None;
        }
        self.sort_table(procs);
        if !self.search.is_empty() {
            self.find(procs);
        }
    }

    /// The rows: apps, then background, each sorted.
    pub fn arrange(&mut self) {
        self.rows.clear();
        for kind in [Kind::App, Kind::Background] {
            let mut found: Vec<usize> = (0..self.groups.len())
                .filter(|&i| self.groups[i].kind == kind)
                .collect();
            if found.is_empty() {
                continue;
            }
            found.sort_by(|&a, &b| by(self.sort, &self.groups[a], &self.groups[b]));
            self.rows.push(Row::Head(kind));
            for i in found {
                self.rows.push(Row::Group(i));
                if self.open.as_ref() == Some(&self.groups[i].key) {
                    self.rows
                        .extend(self.groups[i].procs.iter().map(|&p| Row::Proc(p)));
                }
            }
        }
        if self.selected_row().is_none() {
            self.selected = self.rows.iter().find_map(|r| match r {
                Row::Group(i) => Some(self.groups[*i].key.clone()),
                Row::Head(_) | Row::Proc(_) => None,
            });
        }
    }

    /// The Details table's rows; kept empty while it is not shown.
    fn sort_table(&mut self, procs: &[Proc]) {
        self.table.clear();
        if !self.table_on {
            return;
        }
        self.table.extend(0..procs.len());
        let column = self.table_sort;
        self.table
            .sort_by(|&a, &b| by_detail(column, &procs[a], &procs[b]));
    }

    pub fn group_of(&self, key: &Key) -> Option<&Group> {
        self.groups.iter().find(|g| &g.key == key)
    }

    pub fn selected_group(&self) -> Option<&Group> {
        self.group_of(self.selected.as_ref()?)
    }

    pub fn selected_row(&self) -> Option<usize> {
        let key = self.selected.as_ref()?;
        self.rows
            .iter()
            .position(|r| matches!(r, Row::Group(i) if &self.groups[*i].key == key))
    }

    /// Whether the app may be ended from here: it has a process of the user's, and it is not
    /// the session itself.
    pub fn may_end(g: &Group) -> bool {
        g.own && !g.session
    }

    fn signal(&self, signal: Signal, key: &Key, procs: &[Proc]) -> Option<Effect> {
        let g = self.group_of(key).filter(|g| Self::may_end(g))?;
        let targets = g
            .procs
            .iter()
            .map(|&i| &procs[i])
            .filter(|p| p.uid == self.uid)
            .map(|p| (p.pid, p.start))
            .collect();
        Some(Effect::Signal(signal, g.name.to_string(), targets))
    }

    fn ask_kill(&mut self) {
        self.confirm = self
            .selected_group()
            .filter(|g| Self::may_end(g))
            .map(|g| g.key.clone());
    }

    /// Lists the app's processes under it, or puts them away.
    fn open_or_close(&mut self, key: Key) {
        self.open = (self.open.as_ref() != Some(&key)).then_some(key);
        self.chosen = None;
        self.arrange();
    }

    /// Chooses the chosen process's parent, opening the app it belongs to.
    fn choose_parent(&mut self, procs: &[Proc]) {
        let Some(child) = procs.iter().find(|p| Some((p.pid, p.start)) == self.chosen) else {
            return;
        };
        if let Some(at) = procs.iter().position(|p| p.pid == child.ppid) {
            self.choose(at, procs);
        }
    }

    /// Chooses the process at `at` in the processes, opening the app it belongs to.
    fn choose(&mut self, at: usize, procs: &[Proc]) {
        let Some(g) = self.groups.iter().find(|g| g.procs.contains(&at)) else {
            return;
        };
        self.selected = Some(g.key.clone());
        self.open = Some(g.key.clone());
        self.chosen = Some((procs[at].pid, procs[at].start));
        self.arrange();
    }

    /// Opens the Services page at `unit`: at once on the list read before, and again on the new
    /// read the page asks for, which may have it in another place.
    pub fn open_unit(&mut self, unit: String) -> Vec<Effect> {
        let fx = self.open_page(Page::Services);
        self.wanted_unit = Some(unit);
        self.scroll_to_unit();
        fx
    }

    /// A new read of the services; a unit asked for is shown once, so later reads leave the
    /// list where the person scrolled it.
    pub fn set_services(&mut self, services: Vec<Service>) {
        self.services = Some(services);
        self.scroll_to_unit();
        self.wanted_unit = None;
    }

    fn scroll_to_unit(&mut self) {
        let (Some(unit), Some(list)) = (&self.wanted_unit, &self.services) else {
            return;
        };
        if let Some(at) = list.iter().position(|s| &s.unit == unit) {
            self.list_sel = Some(at);
            self.scroll = at;
        }
    }

    /// Opens a page from the sidebar, a key or `--page`: the search, if any, is put away.
    pub fn open_page(&mut self, page: Page) -> Vec<Effect> {
        self.put_search_away();
        self.open_tab(page)
    }

    fn put_search_away(&mut self) {
        self.search.clear();
        self.found.clear();
        self.found_at = 0;
        self.scroll = 0;
    }

    /// The command for a screen's new choice; none for the choice already in effect.
    fn screen_change(&self, i: usize, field: Field, c: usize) -> Option<Effect> {
        let (screens, cfg) = (self.screens.as_ref()?, self.config.as_ref()?);
        let s = screens.get(i)?;
        let choices = s.choices(field, cfg, screens.len() == 1)?;
        let (value, _) = choices.words.get(c).filter(|_| choices.on != Some(c))?;
        let old = cfg.now.get(&choices.key).map(String::as_str);
        let line = s.command(field, &choices.key, old, value);
        Some(Effect::Screen(line, choices.key))
    }

    fn open_tab(&mut self, tab: Page) -> Vec<Effect> {
        if tab == self.tab {
            return Vec::new();
        }
        self.tab = tab;
        self.scroll = 0;
        self.confirm = None;
        self.conflict = None;
        self.menu = None;
        self.capturing = None;
        self.marked = None;
        self.list_sel = None;
        self.typing = None;
        self.open_pick = None;
        self.pick_sel = None;
        match tab {
            Page::Startup | Page::Services | Page::History => vec![Effect::Load(tab)],
            Page::Processes | Page::Performance => Vec::new(),
            Page::About | Page::Display if self.config.is_none() => {
                vec![Effect::Load(tab), Effect::ReadConfig]
            }
            Page::About | Page::Display => vec![Effect::Load(tab)],
            _ if self.config.is_none() => vec![Effect::ReadConfig],
            _ => Vec::new(),
        }
    }

    /// Number of scrollable monitor header/field rows shown above settings on the Display page.
    pub fn display_header_rows(&self) -> usize {
        if self.tab != Page::Display {
            return 0;
        }
        let (Some(screens), Some(cfg)) = (&self.screens, &self.config) else {
            return 1;
        };
        let alone = screens.len() == 1;
        screens
            .iter()
            .map(|s| {
                1 + Field::ALL
                    .iter()
                    .filter(|&&f| s.choices(f, cfg, alone).is_some())
                    .count()
            })
            .sum()
    }

    pub fn list_len(&self) -> usize {
        if !self.search.is_empty() {
            return self.found.len();
        }
        match self.tab {
            Page::Processes if self.table_on => self.table.len(),
            Page::Processes => self.rows.len(),
            Page::Performance => 0,
            Page::Startup => self.startup.as_ref().map_or(0, |s| s.items.len()),
            Page::Services => self.services.as_ref().map_or(0, Vec::len),
            Page::History => self.history.as_ref().map_or(0, |h| h.apps.len()),
            _ => self.display_header_rows() + self.lines().len(),
        }
    }

    /// The config just read, the rows this machine shows of it, and the keys only the file has.
    pub fn set_config(
        &mut self,
        config: ConfigData,
        shown: Vec<pages::Row>,
        file_keys: Vec<FileEntry>,
        procs: &[Proc],
    ) {
        self.config = Some(config);
        self.shown = shown;
        self.file_keys = file_keys;
        self.find(procs);
    }

    /// The open Settings page's lines: its rows under their headings, then those the table
    /// marks as more under "More", each open pick followed by its choices.
    pub fn lines(&self) -> Vec<Line> {
        let mut out = Vec::new();
        for more in [false, true] {
            let rows = self
                .shown
                .iter()
                .enumerate()
                .filter(|(_, r)| r.page == self.tab && r.more == more);
            for (i, r) in rows {
                // a table's rows come in heading order, the unheaded ones first
                let h = if more { "More" } else { r.heading };
                if !h.is_empty() && !out.contains(&Line::Heading(h)) {
                    out.push(Line::Heading(h));
                }
                out.push(Line::Setting(i));
                if self.open_pick == Some(r.key) {
                    out.extend((0..r.choices().len()).map(|c| Line::Choice(i, c)));
                }
            }
        }
        out
    }

    /// Pages belonging to the current window mode, in sidebar order.
    pub fn mode_pages(&self) -> Vec<Page> {
        Page::ALL
            .into_iter()
            .filter(|&p| self.mode.includes(p))
            .collect()
    }

    fn step_tab(&mut self, forward: bool) -> Vec<Effect> {
        let pages = self.mode_pages();
        if pages.is_empty() {
            return Vec::new();
        }
        let at = pages.iter().position(|t| *t == self.tab).unwrap_or(0);
        let next = if forward {
            (at + 1) % pages.len()
        } else {
            (at + pages.len() - 1) % pages.len()
        };
        self.open_page(pages[next])
    }

    /// The results for the words typed, scoped to this window's mode (`Tasks` or `Settings`).
    fn find(&mut self, procs: &[Proc]) {
        let typed = search::words(&self.search);
        let names: Vec<Vec<&str>> = self
            .groups
            .iter()
            .map(|g| g.procs.iter().map(|&i| &*procs[i].name).collect())
            .collect();
        let units: Vec<[&str; 1]> = self
            .services
            .iter()
            .flatten()
            .map(|s| [s.unit.as_str()])
            .collect();
        let mut docs: Vec<(Heading, (Answer, Doc))> = Vec::new();
        for (heading, item) in search::index() {
            let answer = match item {
                Static::Setting(r)
                    if self.mode == WindowMode::Settings
                        && self.shown.iter().any(|s| s.key == r.key) =>
                {
                    Answer::Setting(r.page, r.key)
                }
                Static::Setting(_) => continue,
                Static::Page(p) if self.mode.includes(p) => Answer::Page(p),
                Static::Page(_) => continue,
            };
            docs.push((heading, (answer, item.doc())));
        }
        if self.mode == WindowMode::Settings {
            for (i, e) in self.file_keys.iter().enumerate() {
                let label = if e.comment.is_empty() {
                    &e.key
                } else {
                    &e.comment
                };
                let doc = Doc {
                    label,
                    key: &e.key,
                    ..Doc::default()
                };
                docs.push((Heading::Settings, (Answer::File(i), doc)));
            }
            for (i, (s, unit)) in self.services.iter().flatten().zip(&units).enumerate() {
                let doc = Doc {
                    label: &s.name,
                    also: unit,
                    ..Doc::default()
                };
                docs.push((Heading::Running, (Answer::Service(i), doc)));
            }
        } else {
            for (g, names) in self.groups.iter().zip(&names) {
                let doc = Doc {
                    label: &g.name,
                    also: names,
                    ..Doc::default()
                };
                docs.push((Heading::Running, (Answer::App(g.key.clone()), doc)));
            }
            for (i, item) in self.startup.iter().flat_map(|s| &s.items).enumerate() {
                let doc = Doc {
                    label: &item.name,
                    ..Doc::default()
                };
                docs.push((Heading::Running, (Answer::Start(i), doc)));
            }
        }
        let mut ranked = search::rank(&typed, docs.clone(), |(_, doc)| *doc);
        if ranked.is_empty() {
            if let Some(mapped) = infynitae_ui::search::cyrillic_to_latin(&self.search) {
                let alt = search::words(&mapped);
                if !alt.is_empty() {
                    ranked = search::rank(&alt, docs, |(_, doc)| *doc);
                }
            }
        }
        let found = ranked
            .into_iter()
            .map(|f| Found {
                group: f.group,
                score: f.score,
                item: f.item.0,
            })
            .collect();
        self.found = found;
        self.found_at = self.found_at.min(self.found.len().saturating_sub(1));
    }

    fn searched(&mut self, procs: &[Proc]) -> Vec<Effect> {
        self.found_at = 0;
        self.scroll = 0;
        self.find(procs);
        if self.mode == WindowMode::Settings && self.config.is_none() && !self.search.is_empty() {
            vec![Effect::ReadConfig]
        } else {
            Vec::new()
        }
    }

    fn keep_found_visible(&mut self, page: usize) {
        let vis = page.max(1);
        if self.found_at < self.scroll {
            self.scroll = self.found_at;
        } else if self.found_at >= self.scroll + vis {
            self.scroll = self.found_at + 1 - vis;
        }
    }

    /// Opens a result's page, with its row marked and in sight, and empties the search.
    fn open_answer(&mut self, at: usize) -> Vec<Effect> {
        let Some(answer) = self.found.get(at).map(|f| f.item.clone()) else {
            return Vec::new();
        };
        self.put_search_away();
        match answer {
            Answer::Setting(page, key) => {
                let fx = self.open_tab(page);
                self.marked = Some(key);
                let offset = self.display_header_rows();
                self.scroll = self
                    .lines()
                    .iter()
                    .position(|l| matches!(l, Line::Setting(i) if self.shown[*i].key == key))
                    .map_or(0, |n| (offset + n).saturating_sub(1));
                fx
            }
            Answer::Page(page) => self.open_tab(page),
            Answer::File(i) => vec![Effect::OpenFile(self.file_keys[i].key.clone())],
            Answer::App(key) => {
                let fx = self.open_tab(Page::Processes);
                self.table_on = false;
                self.selected = Some(key);
                self.scroll = self.selected_row().map_or(0, |r| r.saturating_sub(1));
                fx
            }
            Answer::Service(i) => {
                let fx = self.open_tab(Page::Services);
                self.list_sel = Some(i);
                self.scroll = i;
                fx
            }
            Answer::Start(i) => {
                let fx = self.open_tab(Page::Startup);
                self.list_sel = Some(i);
                self.scroll = i;
                fx
            }
        }
    }

    /// A Settings row changed as `make` changes it: shown at once, written by the window.
    fn write(
        &mut self,
        key: &str,
        make: impl Fn(&pages::Row, &ConfigData) -> Option<Change>,
    ) -> Option<Effect> {
        let r = *self.shown.iter().find(|r| r.key == key)?;
        let config = self.config.as_mut()?;
        let change = make(&r, config)?;
        config.now.insert(r.key.to_string(), change.new.clone());
        if matches!(change.after, After::Restart | After::Login) && !self.waiting.contains(&r.key) {
            self.waiting.push(r.key);
        }
        Some(Effect::Change(vec![change]))
    }

    /// The keys pressed for the shortcut waiting for them: written when no other shortcut uses
    /// them, else offered as a swap. `None` when the capture was cancelled.
    pub fn captured(&mut self, got: Result<Option<String>, String>) -> Vec<Effect> {
        let Some(key) = self.capturing.take() else {
            return Vec::new();
        };
        let chord = match got {
            Ok(Some(c)) => {
                let norm = keys::normalize_chord(&c);
                if norm.is_empty() {
                    self.message = Some(format!("Unsupported shortcut key: {}", c.trim()));
                    return Vec::new();
                }
                norm
            }
            Ok(None) => return Vec::new(),
            Err(e) => {
                self.message = Some(e);
                return Vec::new();
            }
        };
        let Some(config) = &self.config else {
            return Vec::new();
        };
        let other = keys::shortcut_rows(&config.now)
            .into_iter()
            .find(|o| o.key != key && o.chords.contains(&chord));
        if let Some(other) = other {
            self.conflict = Some(Conflict { key, chord, other });
            return Vec::new();
        }
        self.write(key, |r, c| settings::chorded(r, c, &chord))
            .into_iter()
            .collect()
    }

    /// The conflict's keys taken, and the other shortcut given this one's first keys.
    fn swap(&mut self, c: Conflict) -> Option<Effect> {
        let config = self.config.as_mut()?;
        let mine = keys::shortcut_rows(&config.now)
            .into_iter()
            .find(|r| r.key == c.key)?;
        let replacement = mine.chords.first().map_or("", String::as_str);
        if c.other.exec_command.is_some() && replacement.is_empty() {
            self.message = Some(format!(
                "Cannot swap with {}: {} has no shortcut to give it",
                c.other.name, mine.name
            ));
            return None;
        }
        let freed = Change {
            key: c.other.key.clone(),
            old: config.now.get(&c.other.key).cloned(),
            new: keys::swap_target_value(&c.other, &c.chord, replacement),
            after: After::Save,
        };
        config.now.insert(freed.key.clone(), freed.new.clone());
        let mut changes = vec![freed];
        if let Some(Effect::Change(taken)) =
            self.write(c.key, |r, cfg| settings::chorded(r, cfg, &c.chord))
        {
            changes.extend(taken);
        }
        Some(Effect::Change(changes))
    }

    /// A click on a slider, `part` of the way along it.
    pub fn slide(&mut self, key: &str, part: f64) -> Vec<Effect> {
        self.message = None;
        self.write(key, |r, c| settings::slid(r, c, part))
            .into_iter()
            .collect()
    }

    /// Updates a slider's displayed value while dragging without writing the config file yet.
    /// Returns the pending `Change` to commit once the pointer button is released.
    pub fn slide_preview(&mut self, key: &str, part: f64) -> Option<Change> {
        self.message = None;
        let r = *self.shown.iter().find(|r| r.key == key)?;
        let config = self.config.as_mut()?;
        let change = settings::slid(&r, config, part)?;
        config.now.insert(r.key.to_string(), change.new.clone());
        Some(change)
    }

    /// Records a committed slider change in `self.waiting` when it requires a restart or re-login.
    pub fn note_slider_committed(&mut self, key: &'static str, after: After) {
        if matches!(after, After::Restart | After::Login) && !self.waiting.contains(&key) {
            self.waiting.push(key);
        }
    }

    /// Keeps the currently open `Pick` (and its highlighted choice or expanded choices) in view.
    pub fn ensure_pick_visible(&mut self, page: usize) {
        let Some(key) = self.open_pick else {
            return;
        };
        let lines = self.lines();
        let offset = self.display_header_rows();
        let Some(first) = lines
            .iter()
            .position(|l| matches!(l, Line::Setting(i) if self.shown[*i].key == key))
        else {
            return;
        };
        let last = lines
            .iter()
            .rposition(|l| matches!(l, Line::Choice(i, _) if self.shown[*i].key == key))
            .unwrap_or(first);
        let focus = self
            .pick_sel
            .and_then(|sel| {
                lines.iter().position(
                    |l| matches!(l, Line::Choice(i, c) if self.shown[*i].key == key && *c == sel),
                )
            })
            .unwrap_or(last);
        let vis = page.max(1);
        let top = offset + first;
        let bot = offset + focus;
        if top < self.scroll {
            self.scroll = top;
        } else if bot >= self.scroll + vis {
            self.scroll = (bot + 1 - vis).min(top);
        }
    }

    pub fn scroll_by(&mut self, rows: isize, page: usize) {
        let max = self.list_len().saturating_sub(page);
        self.scroll = self.scroll.saturating_add_signed(rows).min(max);
    }

    fn move_setting(&mut self, by: isize, page: usize) -> bool {
        let lines = self.lines();
        let rows: Vec<(usize, &'static str)> = lines
            .iter()
            .enumerate()
            .filter_map(|(li, l)| match *l {
                Line::Setting(i) => Some((li, self.shown[i].key)),
                _ => None,
            })
            .collect();
        if rows.is_empty() {
            return false;
        }
        let next = match self
            .marked
            .and_then(|k| rows.iter().position(|(_, rk)| *rk == k))
        {
            Some(at) => at.saturating_add_signed(by).min(rows.len() - 1),
            None => {
                if by < 0 {
                    rows.len() - 1
                } else {
                    0
                }
            }
        };
        let (line_idx, key) = rows[next];
        self.marked = Some(key);
        let offset = self.display_header_rows();
        let top = offset + line_idx
            - usize::from(line_idx > 0 && matches!(lines[line_idx - 1], Line::Heading(_)));
        let abs = offset + line_idx;
        let vis = page.max(1);
        if top < self.scroll {
            self.scroll = top;
        } else if abs >= self.scroll + vis {
            self.scroll = abs + 1 - vis;
        }
        true
    }

    fn activate_marked_setting(&mut self, procs: &[Proc]) -> Vec<Effect> {
        let Some(key) = self.marked else {
            return Vec::new();
        };
        let Some(row) = self
            .shown
            .iter()
            .find(|r| r.key == key && r.page == self.tab)
        else {
            return Vec::new();
        };
        let hit = match settings::edit(row) {
            settings::Edit::Switch { .. } => Hit::Switch(key),
            settings::Edit::Pick(_) => Hit::Pick(key),
            settings::Edit::Text => Hit::Type(key),
            settings::Edit::Chord(_) => Hit::Capture(key),
            settings::Edit::Slide { .. } | settings::Edit::Step { .. } => return Vec::new(),
        };
        self.click(hit, procs)
    }

    fn nudge_marked_setting(&mut self, dir: i64) -> Vec<Effect> {
        let Some(key) = self.marked else {
            return Vec::new();
        };
        if !self
            .shown
            .iter()
            .any(|r| r.key == key && r.page == self.tab)
        {
            return Vec::new();
        }
        self.write(key, |r, c| settings::nudged(r, c, dir))
            .into_iter()
            .collect()
    }

    fn move_list_sel(&mut self, by: isize, page: usize) -> bool {
        if !matches!(self.tab, Page::Services | Page::Startup) {
            return false;
        }
        let len = self.list_len();
        if len == 0 {
            self.list_sel = None;
            return true;
        }
        let next = match self.list_sel {
            Some(at) => at.saturating_add_signed(by).min(len - 1),
            None => {
                if by < 0 {
                    len - 1
                } else {
                    0
                }
            }
        };
        self.list_sel = Some(next);
        let vis = page.max(1);
        if next < self.scroll {
            self.scroll = next;
        } else if next >= self.scroll + vis {
            self.scroll = next + 1 - vis;
        }
        true
    }

    fn activate_list_sel(&self) -> Vec<Effect> {
        let Some(i) = self.list_sel else {
            return Vec::new();
        };
        match self.tab {
            Page::Startup => self
                .startup
                .as_ref()
                .filter(|s| i < s.items.len())
                .map(|_| vec![Effect::Toggle(i)])
                .unwrap_or_default(),
            Page::Services => self
                .services
                .as_ref()
                .and_then(|list| list.get(i))
                .map(|s| {
                    let verb = if s.running() {
                        Verb::Stop
                    } else if s.failed() {
                        Verb::Restart
                    } else {
                        Verb::Start
                    };
                    vec![Effect::Service(i, verb)]
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn move_selection(&mut self, by: isize, page: usize, procs: &[Proc]) {
        if self.tab != Page::Processes {
            if self.move_setting(by, page) || self.move_list_sel(by, page) {
                return;
            }
            self.scroll_by(by, page);
            return;
        }
        if self.table_on {
            self.move_in_table(by, page, procs);
            return;
        }
        let selectable: Vec<usize> = (0..self.rows.len())
            .filter(|&i| matches!(self.rows[i], Row::Group(_) | Row::Proc(_)))
            .collect();
        if selectable.is_empty() {
            return;
        }
        let cur_row = self
            .chosen
            .and_then(|chosen| {
                self.rows.iter().position(|r| {
                    matches!(r, Row::Proc(i) if procs.get(*i).is_some_and(|p| (p.pid, p.start) == chosen))
                })
            })
            .or_else(|| self.selected_row());
        let at = cur_row
            .and_then(|r| selectable.iter().position(|&i| i == r))
            .unwrap_or(0);
        let row = selectable[at.saturating_add_signed(by).min(selectable.len() - 1)];
        match self.rows[row] {
            Row::Group(i) => {
                self.selected = Some(self.groups[i].key.clone());
                self.chosen = None;
            }
            Row::Proc(i) => {
                self.selected = self.open.clone();
                self.chosen = procs.get(i).map(|p| (p.pid, p.start));
            }
            Row::Head(_) => {}
        }
        self.confirm = None;
        // the selected row stays in sight, with its heading when it is the first of its list
        let top = row - usize::from(row > 0 && matches!(self.rows[row - 1], Row::Head(_)));
        if top < self.scroll {
            self.scroll = top;
        } else if row >= self.scroll + page.max(1) {
            self.scroll = row + 1 - page.max(1);
        }
    }

    fn move_in_table(&mut self, by: isize, page: usize, procs: &[Proc]) {
        if self.table.is_empty() {
            return;
        }
        let row = self
            .table
            .iter()
            .position(|&i| Some((procs[i].pid, procs[i].start)) == self.chosen)
            .map_or(0, |r| r.saturating_add_signed(by).min(self.table.len() - 1));
        self.choose(self.table[row], procs);
        if row < self.scroll {
            self.scroll = row;
        } else if row >= self.scroll + page.max(1) {
            self.scroll = row + 1 - page.max(1);
        }
    }

    /// The control the Menu key opens a menu on.
    pub fn menu_key_hit(&self, procs: &[Proc]) -> Option<Hit> {
        let chosen = |i: usize| {
            procs
                .get(i)
                .is_some_and(|p| Some((p.pid, p.start)) == self.chosen)
        };
        if let Some((key, _)) = self.typing {
            Some(Hit::Type(key))
        } else if !self.search.is_empty() {
            Some(Hit::Search)
        } else if self.table_on {
            let at = self.table.iter().position(|&i| chosen(i))?;
            Some(Hit::TableRow(at))
        } else {
            self.rows
                .iter()
                .position(|r| matches!(r, Row::Proc(i) if chosen(*i)))
                .or_else(|| self.selected_row())
                .map(Hit::Row)
        }
    }

    /// Opens a context menu for a right-click at `pos` on `hit`.
    pub fn right_click(&mut self, hit: Option<Hit>, pos: (f64, f64), procs: &[Proc]) {
        self.message = None;
        self.confirm = None;
        match hit {
            Some(Hit::Row(r)) => match self.rows.get(r).copied() {
                Some(Row::Group(i)) => self.open_group_menu(i, pos),
                Some(Row::Proc(i)) => {
                    self.selected = self.open.clone();
                    self.chosen = procs.get(i).map(|p| (p.pid, p.start));
                    self.open_proc_menu(pos);
                }
                Some(Row::Head(_)) | None => self.menu = None,
            },
            Some(Hit::TableRow(r)) => {
                if let Some(&at) = self.table.get(r) {
                    self.choose(at, procs);
                    self.open_proc_menu(pos);
                } else {
                    self.menu = None;
                }
            }
            Some(Hit::Search) => self.open_text_menu(TextTarget::Search, pos),
            Some(Hit::Type(key)) => {
                if self.typing.as_ref().is_none_or(|(k, _)| *k != key) {
                    let now = self.config.as_ref().map(|c| c.value(key).to_string());
                    self.typing = now.map(|v| (key, v));
                }
                if self.typing.is_some() {
                    self.open_text_menu(TextTarget::Setting(key), pos);
                }
            }
            _ => self.menu = None,
        }
    }

    fn open_group_menu(&mut self, i: usize, pos: (f64, f64)) {
        let Some(g) = self.groups.get(i) else {
            self.menu = None;
            return;
        };
        let key = g.key.clone();
        let multi = g.procs.len() > 1;
        let own = g.own;
        let can_end = Self::may_end(g);
        let has_procs = !g.procs.is_empty();
        let expanded = self.open.as_ref() == Some(&key);
        self.selected = Some(key);
        self.chosen = None;
        let mut items = Vec::new();
        if multi {
            items.push(ContextItem {
                label: if expanded {
                    "Hide processes"
                } else {
                    "Show processes"
                },
                action: ContextAction::ToggleExpand,
                enabled: true,
                danger: false,
                separator_before: false,
            });
        }
        items.push(ContextItem {
            label: "Open folder",
            action: ContextAction::OpenFolder,
            enabled: own && has_procs,
            danger: false,
            separator_before: false,
        });
        items.push(ContextItem {
            label: "End",
            action: ContextAction::End,
            enabled: can_end,
            danger: false,
            separator_before: true,
        });
        items.push(ContextItem {
            label: "Kill",
            action: ContextAction::Kill,
            enabled: can_end,
            danger: true,
            separator_before: false,
        });
        self.menu = Some(ContextMenu {
            pos,
            items,
            selected: None,
            hovered: None,
            text_target: None,
        });
    }

    fn open_proc_menu(&mut self, pos: (f64, f64)) {
        let own = self.selected_group().is_some_and(|g| g.own);
        let can_end = self.selected_group().is_some_and(Self::may_end);
        self.menu = Some(ContextMenu {
            pos,
            items: vec![
                ContextItem {
                    label: "Open folder",
                    action: ContextAction::OpenFolder,
                    enabled: own && (self.chosen.is_some() || self.selected_group().is_some()),
                    danger: false,
                    separator_before: false,
                },
                ContextItem {
                    label: "Copy command",
                    action: ContextAction::CopyCommand,
                    enabled: self.chosen.is_some(),
                    danger: false,
                    separator_before: false,
                },
                ContextItem {
                    label: "End",
                    action: ContextAction::End,
                    enabled: can_end,
                    danger: false,
                    separator_before: true,
                },
                ContextItem {
                    label: "Kill",
                    action: ContextAction::Kill,
                    enabled: can_end,
                    danger: true,
                    separator_before: false,
                },
            ],
            selected: None,
            hovered: None,
            text_target: None,
        });
    }

    fn open_text_menu(&mut self, target: TextTarget, pos: (f64, f64)) {
        let has_text = match target {
            TextTarget::Search => !self.search.is_empty(),
            TextTarget::Setting(key) => self
                .typing
                .as_ref()
                .is_some_and(|(k, v)| *k == key && !v.is_empty()),
        };
        self.menu = Some(ContextMenu {
            pos,
            items: vec![
                ContextItem {
                    label: "Copy",
                    action: ContextAction::TextCopy,
                    enabled: has_text,
                    danger: false,
                    separator_before: false,
                },
                ContextItem {
                    label: "Paste",
                    action: ContextAction::TextPaste,
                    enabled: true,
                    danger: false,
                    separator_before: false,
                },
                ContextItem {
                    label: "Clear",
                    action: ContextAction::TextClear,
                    enabled: has_text,
                    danger: false,
                    separator_before: true,
                },
            ],
            selected: None,
            hovered: None,
            text_target: Some(target),
        });
    }

    pub fn apply_paste(&mut self, target: TextTarget, text: &str, procs: &[Proc]) -> Vec<Effect> {
        let clean: String = text.chars().filter(|c| !c.is_control()).take(256).collect();
        if clean.is_empty() {
            return Vec::new();
        }
        match target {
            TextTarget::Search => {
                self.search.push_str(&clean);
                self.searched(procs)
            }
            TextTarget::Setting(key) => {
                if let Some((k, v)) = &mut self.typing {
                    if *k == key {
                        v.push_str(&clean);
                    }
                }
                Vec::new()
            }
        }
    }

    fn run_menu_action(&mut self, action: ContextAction, procs: &[Proc]) -> Vec<Effect> {
        let target = self.menu.take().and_then(|m| m.text_target);
        match action {
            ContextAction::ToggleExpand => {
                if let Some(key) = self.selected.clone() {
                    self.open_or_close(key);
                }
                Vec::new()
            }
            ContextAction::OpenFolder => self
                .folder_pid(procs)
                .map(Effect::OpenFolder)
                .into_iter()
                .collect(),
            ContextAction::CopyCommand => vec![Effect::CopyCommand],
            ContextAction::End => self
                .selected
                .as_ref()
                .and_then(|k| self.signal(Signal::End, k, procs))
                .into_iter()
                .collect(),
            ContextAction::Kill => {
                self.ask_kill();
                Vec::new()
            }
            ContextAction::TextCopy => match target {
                Some(TextTarget::Search) if !self.search.is_empty() => {
                    vec![Effect::Copy(self.search.clone())]
                }
                Some(TextTarget::Setting(key)) => self
                    .typing
                    .as_ref()
                    .filter(|(k, v)| *k == key && !v.is_empty())
                    .map(|(_, v)| Effect::Copy(v.clone()))
                    .into_iter()
                    .collect(),
                _ => Vec::new(),
            },
            ContextAction::TextPaste => target.map(Effect::PasteText).into_iter().collect(),
            ContextAction::TextClear => match target {
                Some(TextTarget::Search) => {
                    self.search.clear();
                    self.searched(procs)
                }
                Some(TextTarget::Setting(key)) => {
                    if let Some((k, v)) = &mut self.typing {
                        if *k == key {
                            v.clear();
                        }
                    }
                    Vec::new()
                }
                None => Vec::new(),
            },
        }
    }

    fn folder_pid(&self, procs: &[Proc]) -> Option<u32> {
        self.chosen.map(|(pid, _)| pid).or_else(|| {
            self.selected_group().and_then(|g| {
                g.procs
                    .iter()
                    .map(|&i| &procs[i])
                    .find(|p| p.uid == self.uid)
                    .or_else(|| g.procs.first().map(|&i| &procs[i]))
                    .map(|p| p.pid)
            })
        })
    }

    fn menu_key(&mut self, press: Press, procs: &[Proc]) -> Vec<Effect> {
        let Some(menu) = self.menu.as_mut() else {
            return Vec::new();
        };
        if press == Press::Escape {
            self.menu = None;
            return Vec::new();
        }
        let usable: Vec<usize> = (0..menu.items.len())
            .filter(|&i| menu.items[i].enabled)
            .collect();
        let Some((&first, &last)) = usable.first().zip(usable.last()) else {
            return Vec::new();
        };
        let at = menu
            .selected
            .and_then(|s| usable.iter().position(|&i| i == s));
        match press {
            Press::Home => menu.selected = Some(first),
            Press::End => menu.selected = Some(last),
            Press::Up | Press::Down | Press::Tab { .. } => {
                let back = matches!(press, Press::Up | Press::Tab { shift: true });
                menu.selected = Some(match (at, back) {
                    (None, false) => first,
                    (None, true) => last,
                    (Some(k), false) => usable[(k + 1) % usable.len()],
                    (Some(k), true) => usable[(k + usable.len() - 1) % usable.len()],
                });
            }
            Press::Enter | Press::Char(' ') => {
                if let Some(i) = menu.selected.or(menu.hovered) {
                    if menu.items.get(i).is_some_and(|it| it.enabled) {
                        let act = menu.items[i].action;
                        return self.run_menu_action(act, procs);
                    }
                }
            }
            Press::Char(c) => {
                let c = c.to_lowercase().next();
                let n = usable.len();
                let start = at.map_or(0, |k| k + 1);
                if let Some(i) = (0..n).map(|k| usable[(start + k) % n]).find(|&i| {
                    menu.items[i]
                        .label
                        .chars()
                        .next()
                        .and_then(|f| f.to_lowercase().next())
                        == c
                }) {
                    menu.selected = Some(i);
                }
            }
            _ => {}
        }
        Vec::new()
    }

    pub fn press(&mut self, press: Press, page: usize, procs: &[Proc]) -> Vec<Effect> {
        self.message = None;
        if self.menu.is_some() {
            return self.menu_key(press, procs);
        }
        if press == Press::Menu {
            let anchor = self.menu_anchor.unwrap_or((300.0, 140.0));
            if let Some((key, _)) = self.typing {
                self.open_text_menu(TextTarget::Setting(key), anchor);
            } else if !self.search.is_empty() {
                self.open_text_menu(TextTarget::Search, anchor);
            } else if self.tab == Page::Processes {
                if self.chosen.is_some() {
                    self.open_proc_menu(anchor);
                } else if let Some(sel) = &self.selected {
                    if let Some(i) = self.groups.iter().position(|g| &g.key == sel) {
                        self.open_group_menu(i, anchor);
                    }
                }
            }
            return Vec::new();
        }
        if let Some((key, text)) = &mut self.typing {
            let key = *key;
            match press {
                Press::Char(c) => text.push(c),
                Press::Backspace => {
                    text.pop();
                }
                Press::BackspaceWord => {
                    pop_word(text);
                }
                Press::ClearInput => text.clear(),
                Press::Enter => {
                    let text = std::mem::take(text);
                    self.typing = None;
                    return self
                        .write(key, |r, c| settings::typed(r, c, &text))
                        .into_iter()
                        .collect();
                }
                Press::Escape => self.typing = None,
                _ => {}
            }
            return Vec::new();
        }
        let searching = !self.search.is_empty();
        if searching {
            match press {
                Press::Char(c) => {
                    self.search.push(c);
                    return self.searched(procs);
                }
                Press::Backspace => {
                    self.search.pop();
                    return self.searched(procs);
                }
                Press::BackspaceWord => {
                    if pop_word(&mut self.search) {
                        return self.searched(procs);
                    }
                }
                Press::ClearInput | Press::Escape => {
                    self.search.clear();
                    return self.searched(procs);
                }
                Press::Up => {
                    self.found_at = self.found_at.saturating_sub(1);
                    self.keep_found_visible(page);
                }
                Press::Down => {
                    self.found_at = (self.found_at + 1).min(self.found.len().saturating_sub(1));
                    self.keep_found_visible(page);
                }
                Press::PageUp => {
                    self.found_at = self.found_at.saturating_sub(page.max(1));
                    self.keep_found_visible(page);
                }
                Press::PageDown => {
                    self.found_at =
                        (self.found_at + page.max(1)).min(self.found.len().saturating_sub(1));
                    self.keep_found_visible(page);
                }
                Press::Home => {
                    self.found_at = 0;
                    self.scroll = 0;
                }
                Press::End => {
                    self.found_at = self.found.len().saturating_sub(1);
                    self.keep_found_visible(page);
                }
                Press::Enter => return self.open_answer(self.found_at),
                Press::NextTab => return self.step_tab(true),
                Press::PrevTab => return self.step_tab(false),
                Press::TabNumber(n) => {
                    let pages = self.mode_pages();
                    if let Some(&t) = pages.get(n) {
                        return self.open_page(t);
                    }
                }
                _ => {}
            }
            return Vec::new();
        }
        let processes = self.tab == Page::Processes;
        if let Some(pick_key) = self.open_pick {
            let count = self
                .shown
                .iter()
                .find(|r| r.key == pick_key)
                .map_or(0, |r| r.choices().len());
            match press {
                Press::Up if count > 0 => {
                    let next = self.pick_sel.map_or(count - 1, |i| i.saturating_sub(1));
                    self.pick_sel = Some(next);
                    self.ensure_pick_visible(page);
                    return Vec::new();
                }
                Press::Down if count > 0 => {
                    let next = self.pick_sel.map_or(0, |i| (i + 1).min(count - 1));
                    self.pick_sel = Some(next);
                    self.ensure_pick_visible(page);
                    return Vec::new();
                }
                Press::Enter => {
                    if let Some(sel) = self.pick_sel.filter(|&i| i < count) {
                        return self.click(Hit::Choice(pick_key, sel), procs);
                    }
                    self.open_pick = None;
                    self.pick_sel = None;
                    return Vec::new();
                }
                Press::Escape => {
                    self.open_pick = None;
                    self.pick_sel = None;
                    return Vec::new();
                }
                _ => {}
            }
        }
        if let Some(key) = self.confirm.clone() {
            match press {
                Press::Enter => {
                    self.confirm = None;
                    return self.signal(Signal::Kill, &key, procs).into_iter().collect();
                }
                Press::Escape => {
                    self.confirm = None;
                    return Vec::new();
                }
                _ => self.confirm = None,
            }
        }
        match press {
            Press::Char(c) => {
                self.search.push(c);
                return self.searched(procs);
            }
            Press::Enter if processes && !self.table_on => {
                if let Some(key) = self.selected.clone() {
                    self.open_or_close(key);
                }
            }
            Press::Enter if self.conflict.is_some() => {
                return self
                    .conflict
                    .take()
                    .and_then(|c| self.swap(c))
                    .into_iter()
                    .collect();
            }
            Press::Enter if self.marked.is_some() => {
                let fx = self.activate_marked_setting(procs);
                if self.open_pick.is_some() {
                    self.ensure_pick_visible(page);
                }
                return fx;
            }
            Press::Enter if self.list_sel.is_some() => return self.activate_list_sel(),
            Press::Right if self.tab == Page::Services => {
                if let Some(i) = self.list_sel {
                    if self.services.as_ref().is_some_and(|list| i < list.len()) {
                        return vec![Effect::Log(i)];
                    }
                }
            }
            Press::Left if processes && !self.table_on => {
                if let Some(key) = self.selected.clone() {
                    if self.open.as_ref() == Some(&key) {
                        self.open_or_close(key);
                    }
                }
            }
            Press::Right if processes && !self.table_on => {
                if let Some(key) = self.selected.clone() {
                    if self.open.as_ref() != Some(&key) {
                        self.open_or_close(key);
                    }
                }
            }
            Press::Left => return self.nudge_marked_setting(-1),
            Press::Right => return self.nudge_marked_setting(1),
            Press::Escape if self.open_pick.is_some() => {
                self.open_pick = None;
                self.pick_sel = None;
            }
            Press::Escape if self.conflict.is_some() => self.conflict = None,
            Press::Up => self.move_selection(-1, page, procs),
            Press::Down => self.move_selection(1, page, procs),
            Press::Home => {
                let n = self.list_len().max(self.rows.len()).max(1) as isize;
                self.move_selection(-n, page, procs);
            }
            Press::End => {
                let n = self.list_len().max(self.rows.len()).max(1) as isize;
                self.move_selection(n, page, procs);
            }
            Press::Tab { shift } => {
                let _ = self.move_setting(if shift { -1 } else { 1 }, page);
            }
            Press::PageUp => self.move_selection(-(page as isize), page, procs),
            Press::PageDown => self.move_selection(page as isize, page, procs),
            Press::Delete { shift: true } if processes => self.ask_kill(),
            Press::Delete { shift: false } if processes => {
                return self
                    .selected
                    .as_ref()
                    .and_then(|k| self.signal(Signal::End, k, procs))
                    .into_iter()
                    .collect();
            }
            Press::NextTab => return self.step_tab(true),
            Press::PrevTab => return self.step_tab(false),
            Press::TabNumber(n) => {
                let pages = self.mode_pages();
                if let Some(&t) = pages.get(n) {
                    return self.open_page(t);
                }
            }
            Press::Delete { .. }
            | Press::Backspace
            | Press::BackspaceWord
            | Press::ClearInput
            | Press::Escape
            | Press::Enter
            | Press::Menu => {}
        }
        Vec::new()
    }

    pub fn click(&mut self, hit: Hit, procs: &[Proc]) -> Vec<Effect> {
        self.message = None;
        if self.menu.is_some() {
            return match hit {
                Hit::MenuItem(_, act) => self.run_menu_action(act, procs),
                Hit::MenuBg => Vec::new(),
                _ => {
                    self.menu = None;
                    Vec::new()
                }
            };
        }
        let confirm = self.confirm.take();
        let conflict = self.conflict.take();
        if !matches!(hit, Hit::Type(_)) {
            self.typing = None;
        }
        if !matches!(hit, Hit::Pick(_) | Hit::Choice(_, _)) {
            self.open_pick = None;
            self.pick_sel = None;
        }
        let effect = match hit {
            Hit::Tab(t) => return self.open_page(t),
            Hit::Sort(c) => {
                self.sort = c;
                self.scroll = 0;
                self.arrange();
                None
            }
            Hit::Row(r) => {
                match self.rows.get(r) {
                    Some(&Row::Group(i)) => {
                        let key = self.groups[i].key.clone();
                        if self.selected.as_ref() == Some(&key) {
                            self.open_or_close(key);
                        } else {
                            self.selected = Some(key);
                            self.chosen = None;
                        }
                    }
                    Some(&Row::Proc(i)) => {
                        // the row lies under the open app, which the selection may have left
                        self.selected = self.open.clone();
                        self.chosen = procs.get(i).map(|p| (p.pid, p.start));
                    }
                    Some(Row::Head(_)) | None => {}
                }
                None
            }
            Hit::Parent => {
                self.choose_parent(procs);
                None
            }
            Hit::Table => {
                self.table_on = !self.table_on;
                self.choosing_columns = false;
                self.scroll = 0;
                self.sort_table(procs);
                None
            }
            Hit::Columns => {
                self.choosing_columns = !self.choosing_columns;
                None
            }
            Hit::Column(d) => {
                if self.columns.contains(&d) {
                    self.columns.retain(|&c| c != d);
                } else {
                    self.columns.push(d);
                    self.columns
                        .sort_by_key(|c| Detail::CHOICES.iter().position(|x| x == c));
                }
                None
            }
            Hit::SortTable(d) => {
                self.table_sort = d;
                self.scroll = 0;
                self.sort_table(procs);
                None
            }
            Hit::TableRow(r) => {
                if let Some(&at) = self.table.get(r) {
                    self.choose(at, procs);
                }
                None
            }
            Hit::Lower(nice) => self
                .chosen
                .zip(lower(nice))
                .map(|((pid, start), to)| Effect::Lower(pid, start, to)),
            // the window takes these to `open_unit` and the clipboard
            Hit::Unit | Hit::CopyCommand | Hit::Search | Hit::MenuBackdrop | Hit::MenuBg => None,
            Hit::MenuItem(_, act) => return self.run_menu_action(act, procs),
            Hit::Run(act) => Some(Effect::Run(act)),
            Hit::Screen(i, field, c) => self.screen_change(i, field, c),
            Hit::OpenFolder => self.folder_pid(procs).map(Effect::OpenFolder),
            Hit::End => self
                .selected
                .as_ref()
                .and_then(|k| self.signal(Signal::End, k, procs)),
            Hit::Kill => {
                self.ask_kill();
                None
            }
            Hit::ConfirmKill => confirm.and_then(|k| self.signal(Signal::Kill, &k, procs)),
            Hit::Cancel => None,
            Hit::Toggle(i) => Some(Effect::Toggle(i)),
            Hit::Service(i, v) => Some(Effect::Service(i, v)),
            Hit::Log(i) => Some(Effect::Log(i)),
            Hit::Found(i) => return self.open_answer(i),
            Hit::Switch(key) => self.write(key, settings::toggled),
            Hit::Pick(key) => {
                if self.open_pick == Some(key) {
                    self.open_pick = None;
                    self.pick_sel = None;
                } else {
                    self.open_pick = Some(key);
                    self.pick_sel = self
                        .shown
                        .iter()
                        .find(|r| r.key == key)
                        .and_then(|r| {
                            let cur = self.config.as_ref()?.value(r.key);
                            r.choices().iter().position(|(v, _)| *v == cur)
                        })
                        .or(Some(0));
                }
                None
            }
            Hit::Choice(key, i) => {
                self.open_pick = None;
                self.pick_sel = None;
                self.write(key, |r, c| settings::picked(r, c, i))
            }
            Hit::Step(key, by) => self.write(key, |r, c| settings::stepped(r, c, by)),
            // the window takes it to `slide`, with where the pointer is
            Hit::Slide(_) => None,
            Hit::Type(key) => {
                if self.typing.as_ref().is_none_or(|(k, _)| *k != key) {
                    let now = self.config.as_ref().map(|c| c.value(key).to_string());
                    self.typing = now.map(|v| (key, v));
                }
                None
            }
            Hit::Capture(key) => {
                if self.capturing.is_some() {
                    return Vec::new();
                }
                self.capturing = Some(key);
                Some(Effect::Capture)
            }
            Hit::Swap => conflict.and_then(|c| self.swap(c)),
        };
        effect.into_iter().collect()
    }
}

fn pop_word(s: &mut String) -> bool {
    let orig = s.len();
    while s.chars().last().is_some_and(char::is_whitespace) {
        s.pop();
    }
    while s.chars().last().is_some_and(|c| !c.is_whitespace()) {
        s.pop();
    }
    s.len() != orig
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::apps::group;
    use std::rc::Rc;

    pub fn proc(pid: u32, ppid: u32, name: &str, desktop: Option<u16>, cpu: f32, mem: u64) -> Proc {
        Proc {
            pid,
            ppid,
            start: u64::from(pid),
            name: Rc::from(name),
            uid: 1000,
            state: 'S',
            desktop,
            cpu_ticks: 0,
            cpu: Some(cpu),
            mem,
            gpu_ns: None,
            gpu: None,
            vram: None,
            io: None,
            disk: None,
            drm_fds: Vec::new(),
        }
    }

    pub fn sample() -> (State, Vec<Proc>) {
        let procs = vec![
            proc(10, 1, "infynitae", None, 1.0, 400 << 20),
            proc(20, 10, "firefox", Some(0), 4.0, 900 << 20),
            proc(21, 20, "Web Content", None, 2.0, 300 << 20),
            proc(30, 10, "kitty", Some(1), 9.0, 80 << 20),
            proc(40, 1, "pipewire", None, 0.5, 40 << 20),
        ];
        let names = vec!["Firefox".to_string(), "kitty".to_string()];
        let mut s = State::new(1000);
        s.set_groups(group(&procs, &names, 1000), &procs);
        (s, procs)
    }

    fn names(s: &State) -> Vec<&str> {
        s.rows
            .iter()
            .map(|r| match r {
                Row::Head(Kind::App) => "[apps]",
                Row::Head(Kind::Background) => "[background]",
                Row::Group(i) => &s.groups[*i].name,
                Row::Proc(_) => "[process]",
            })
            .collect()
    }

    #[test]
    fn lists_apps_then_background_sorted() {
        let (mut s, procs) = sample();
        assert_eq!(
            names(&s),
            [
                "[apps]",
                "kitty",
                "Firefox",
                "[background]",
                "infynitae",
                "pipewire"
            ]
        );
        s.click(Hit::Sort(Column::Memory), &procs);
        assert_eq!(names(&s)[1..3], ["Firefox", "kitty"]);
    }

    fn typed(s: &mut State, text: &str, procs: &[Proc]) -> Vec<Effect> {
        text.chars()
            .flat_map(|c| s.press(Press::Char(c), 10, procs))
            .collect()
    }

    /// The state in Settings mode with the shipped defaults read and every table's rows shown.
    pub fn with_config() -> (State, Vec<Proc>) {
        let (mut s, procs) = sample();
        s.mode = WindowMode::Settings;
        s.tab = Page::Appearance;
        let defaults = include_str!("../../../config/config");
        let shown: Vec<pages::Row> = pages::rows().collect();
        let file_keys = infynitae_settings::config::file_entries(defaults, |k| {
            !shown.iter().any(|r| r.key == k)
        });
        let config = ConfigData {
            default: infynitae_settings::config::parse_config(defaults),
            ..ConfigData::default()
        };
        s.set_config(config, shown, file_keys, &procs);
        (s, procs)
    }

    #[test]
    fn a_process_name_finds_its_app_under_running_now() {
        let (mut s, procs) = sample();
        typed(&mut s, "content", &procs);
        let at = s
            .found
            .iter()
            .position(|f| f.group == Heading::Running)
            .unwrap();
        assert!(
            matches!(&s.found[at].item, Answer::App(k) if s.group_of(k).unwrap().name.as_ref() == "Firefox")
        );
        s.tab = Page::Display;
        s.found_at = at;
        s.press(Press::Enter, 10, &procs);
        assert_eq!(s.tab, Page::Processes);
        assert_eq!(s.selected_group().unwrap().name.as_ref(), "Firefox");
        assert!(s.search.is_empty() && s.found.is_empty());
    }

    #[test]
    fn the_first_word_typed_asks_for_the_config_once() {
        // Tasks mode never loads Settings config on search.
        let (mut s_tasks, procs) = sample();
        assert!(s_tasks.press(Press::Char('n'), 10, &procs).is_empty());
        // Settings mode asks for the config once on the first word typed.
        let mut s_set = State::new_in_mode(1000, WindowMode::Settings);
        assert_eq!(
            s_set.press(Press::Char('n'), 10, &procs),
            [Effect::ReadConfig]
        );
        let (mut s, procs) = with_config();
        assert!(typed(&mut s, "n", &procs).is_empty());
    }

    #[test]
    fn escape_empties_the_search_and_backspace_takes_a_letter() {
        let (mut s, procs) = with_config();
        typed(&mut s, "nigt", &procs);
        assert!(!s.found.is_empty());
        s.press(Press::Backspace, 10, &procs);
        assert_eq!(s.search, "nig");
        s.press(Press::Escape, 10, &procs);
        assert!(s.search.is_empty() && s.found.is_empty());
        assert_eq!(s.list_len(), s.lines().len());
    }

    #[test]
    fn enter_on_a_setting_opens_its_page_with_the_row_marked() {
        let (mut s, procs) = with_config();
        typed(&mut s, "wallpaer", &procs);
        assert_eq!(
            s.found[0].item,
            Answer::Setting(Page::Appearance, "WALLPAPER")
        );
        s.press(Press::Enter, 10, &procs);
        assert_eq!(s.tab, Page::Appearance);
        assert_eq!(s.marked, Some("WALLPAPER"));
        let line = s.lines()[s.scroll + 1];
        assert!(matches!(line, Line::Setting(i) if s.shown[i].key == "WALLPAPER"));
    }

    #[test]
    fn down_moves_through_the_results_and_stops_at_the_last() {
        let (mut s, procs) = with_config();
        typed(&mut s, "light", &procs);
        let n = s.found.len();
        assert!(n > 1);
        for _ in 0..n + 3 {
            s.press(Press::Down, 10, &procs);
        }
        assert_eq!(s.found_at, n - 1);
        s.press(Press::Up, 10, &procs);
        assert_eq!(s.found_at, n - 2);
    }

    #[test]
    fn a_key_no_page_shows_opens_the_config_file() {
        let (mut s, procs) = with_config();
        let key = s.file_keys[0].key.clone();
        typed(&mut s, &key, &procs);
        let at = s
            .found
            .iter()
            .position(|f| matches!(f.item, Answer::File(i) if s.file_keys[i].key == key))
            .unwrap();
        assert_eq!(s.click(Hit::Found(at), &procs), [Effect::OpenFile(key)]);
    }

    #[test]
    fn a_page_opened_while_searching_shows_instead_of_the_results() {
        let (mut s, procs) = with_config();
        typed(&mut s, "wallpaper", &procs);
        s.click(Hit::Tab(Page::Processes), &procs);
        assert!(s.search.is_empty() && s.found.is_empty());
        typed(&mut s, "wallpaper", &procs);
        s.click(Hit::Tab(Page::Windows), &procs);
        assert_eq!((s.tab, s.search.as_str()), (Page::Windows, ""));
    }

    #[test]
    fn a_settings_page_lists_its_rows_under_their_headings_and_more_last() {
        let (mut s, procs) = with_config();
        s.click(Hit::Tab(Page::Appearance), &procs);
        let lines = s.lines();
        let more = lines.iter().position(|l| *l == Line::Heading("More"));
        let wallpaper = lines.iter().position(|l| *l == Line::Heading("Wallpaper"));
        assert!(wallpaper.is_some());
        if let Some(more) = more {
            assert!(lines[more + 1..]
                .iter()
                .all(|l| matches!(l, Line::Setting(i) if s.shown[*i].more)));
        }
        let rows = lines
            .iter()
            .filter(|l| matches!(l, Line::Setting(_)))
            .count();
        assert_eq!(rows, pages::rows_of(Page::Appearance).count());
    }

    fn changes(fx: &[Effect]) -> Vec<Change> {
        match fx {
            [Effect::Change(c)] => c.clone(),
            _ => panic!("{fx:?}"),
        }
    }

    #[test]
    fn keys_no_other_shortcut_uses_are_written() {
        let (mut s, procs) = with_config();
        s.click(Hit::Tab(Page::Shortcuts), &procs);
        let fx = s.click(Hit::Capture("BIND_TERMINAL"), &procs);
        assert!(matches!(&fx[..], [Effect::Capture]));
        let fx = s.captured(Ok(Some("super+f12".into())));
        let [c] = &changes(&fx)[..] else {
            panic!("{fx:?}");
        };
        assert_eq!(
            (c.key.as_str(), c.new.as_str()),
            ("BIND_TERMINAL", "SUPER+F12")
        );
        assert_eq!(s.capturing, None);
    }

    #[test]
    fn keys_another_shortcut_uses_are_swapped_only_when_asked() {
        let (mut s, procs) = with_config();
        s.click(Hit::Capture("BIND_TERMINAL"), &procs);
        assert!(s.captured(Ok(Some("SUPER+SHIFT+L".into()))).is_empty());
        assert_eq!(s.conflict.as_ref().unwrap().other.key, "BIND_LOCK");
        let fx = s.click(Hit::Swap, &procs);
        let written: Vec<(String, String)> =
            changes(&fx).into_iter().map(|c| (c.key, c.new)).collect();
        assert_eq!(
            written,
            [
                ("BIND_LOCK".to_string(), "SUPER+Q".to_string()),
                ("BIND_TERMINAL".to_string(), "SUPER+SHIFT+L".to_string())
            ]
        );
        assert_eq!(s.conflict, None);
    }

    #[test]
    fn a_switch_writes_the_other_value_and_shows_it_at_once() {
        let (mut s, procs) = with_config();
        let was = s
            .config
            .as_ref()
            .unwrap()
            .value("FOCUS_CYCLE_NAVIGATE")
            .to_string();
        let fx = s.click(Hit::Switch("FOCUS_CYCLE_NAVIGATE"), &procs);
        let [c] = &changes(&fx)[..] else {
            panic!("{fx:?}");
        };
        assert_eq!(c.key, "FOCUS_CYCLE_NAVIGATE");
        assert_ne!(c.new, was);
        assert_eq!(
            s.config.as_ref().unwrap().value("FOCUS_CYCLE_NAVIGATE"),
            c.new
        );
    }

    #[test]
    fn a_pick_opens_its_choices_and_a_choice_writes_it() {
        let (mut s, procs) = with_config();
        s.click(Hit::Tab(Page::Windows), &procs);
        assert!(s.click(Hit::Pick("FOCUS_FOLLOWS_MOUSE"), &procs).is_empty());
        let choices = s
            .lines()
            .iter()
            .filter(|l| matches!(l, Line::Choice(..)))
            .count();
        let row = pages::rows()
            .find(|r| r.key == "FOCUS_FOLLOWS_MOUSE")
            .unwrap();
        assert_eq!(choices, row.choices().len());
        let other = row
            .choices()
            .iter()
            .position(|(v, _)| *v != s.config.as_ref().unwrap().value(row.key))
            .unwrap();
        let fx = s.click(Hit::Choice("FOCUS_FOLLOWS_MOUSE", other), &procs);
        assert!(matches!(&changes(&fx)[..], [c] if c.new == row.choices()[other].0));
        assert_eq!(s.open_pick, None);
    }

    #[test]
    fn a_text_row_takes_the_keys_until_enter_writes_it() {
        let (mut s, procs) = with_config();
        s.click(Hit::Tab(Page::Input), &procs);
        s.click(Hit::Type("XKB_DEFAULT_LAYOUT"), &procs);
        s.typing.as_mut().unwrap().1.clear();
        typed(&mut s, "us,de", &procs);
        assert!(s.search.is_empty());
        let fx = s.press(Press::Enter, 10, &procs);
        assert!(
            matches!(&changes(&fx)[..], [c] if c.key == "XKB_DEFAULT_LAYOUT" && c.new == "us,de")
        );
        assert_eq!(s.typing, None);
    }

    #[test]
    fn a_row_that_waits_for_a_restart_is_remembered() {
        let (mut s, procs) = with_config();
        let row = s
            .shown
            .iter()
            .find(|r| {
                r.after == After::Restart
                    && matches!(settings::edit(r), settings::Edit::Switch { .. })
            })
            .copied()
            .unwrap();
        s.click(Hit::Switch(row.key), &procs);
        assert_eq!(s.waiting, [row.key]);
    }

    #[test]
    fn delete_ends_and_shift_delete_kills_only_after_a_confirm() {
        let (mut s, procs) = sample();
        s.click(Hit::Row(2), &procs);
        assert_eq!(
            s.press(Press::Delete { shift: false }, 10, &procs),
            [Effect::Signal(
                Signal::End,
                "Firefox".into(),
                vec![(20, 20), (21, 21)]
            )]
        );
        assert!(s
            .press(Press::Delete { shift: true }, 10, &procs)
            .is_empty());
        assert!(s.confirm.is_some());
        s.press(Press::Escape, 10, &procs);
        assert!(s.press(Press::Enter, 10, &procs).is_empty());
        s.press(Press::Delete { shift: true }, 10, &procs);
        assert!(matches!(
            s.press(Press::Enter, 10, &procs)[..],
            [Effect::Signal(Signal::Kill, ..)]
        ));
        // the compositor's group is the session: never ended (collapse Firefox first after Enter expanded it)
        s.press(Press::Left, 10, &procs);
        s.press(Press::Down, 10, &procs);
        assert_eq!(s.selected_group().unwrap().name.as_ref(), "infynitae");
        assert!(s
            .press(Press::Delete { shift: false }, 10, &procs)
            .is_empty());
    }

    #[test]
    fn a_list_tab_asks_for_its_list_when_opened() {
        let (mut s, procs) = sample();
        assert_eq!(
            s.press(Press::TabNumber(2), 10, &procs),
            [Effect::Load(Page::Startup)]
        );
        assert!(s.press(Press::TabNumber(2), 10, &procs).is_empty());
        assert_eq!(
            s.press(Press::NextTab, 10, &procs),
            [Effect::Load(Page::History)]
        );
        assert!(s.click(Hit::Tab(Page::Performance), &procs).is_empty());
    }

    #[test]
    fn about_reads_its_facts_each_time_it_opens_and_its_buttons_run() {
        let (mut s, procs) = sample();
        assert_eq!(
            s.click(Hit::Tab(Page::About), &procs),
            [Effect::Load(Page::About), Effect::ReadConfig]
        );
        let (mut s, procs) = with_config();
        for _ in 0..2 {
            assert_eq!(
                s.click(Hit::Tab(Page::About), &procs),
                [Effect::Load(Page::About)]
            );
            s.click(Hit::Tab(Page::Processes), &procs);
        }
        assert_eq!(
            s.click(Hit::Run(Act::Undo), &procs),
            [Effect::Run(Act::Undo)]
        );
    }

    #[test]
    fn display_reads_its_screens_and_a_new_choice_changes_the_screen() {
        let (mut s, procs) = with_config();
        assert_eq!(
            s.click(Hit::Tab(Page::Display), &procs),
            [Effect::Load(Page::Display)]
        );
        let snapshot =
            r#"{"outputs":[{"name":"HDMI-A-1","mode":[1920,1080],"refresh_mhz":60000}]}"#;
        let wlr = r#"[{"name":"HDMI-A-1","modes":[{"width":1920,"height":1080,"refresh":60.0},
            {"width":1280,"height":720,"refresh":60.0}]}]"#;
        s.screens = crate::screens::parse(snapshot, wlr);
        // the resolution in effect is no change
        assert_eq!(s.click(Hit::Screen(0, Field::Resolution, 0), &procs), []);
        match &s.click(Hit::Screen(0, Field::Resolution, 1), &procs)[..] {
            [Effect::Screen(line, key)] => {
                assert_eq!(key, "OUTPUT_HDMI_A_1_MODE");
                assert!(line.contains("--mode '1280x720'"), "{line}");
            }
            other => panic!("{other:?}"),
        }
        // one screen: its scale is OUTPUT_SCALE
        match &s.click(Hit::Screen(0, Field::Scale, 3), &procs)[..] {
            [Effect::Screen(_, key)] => assert_eq!(key, "OUTPUT_SCALE"),
            other => panic!("{other:?}"),
        }
    }

    fn row_of(s: &State, name: &str) -> usize {
        s.rows
            .iter()
            .position(|r| matches!(r, Row::Group(i) if &*s.groups[*i].name == name))
            .unwrap()
    }

    #[test]
    fn a_second_click_on_an_app_lists_its_processes_and_one_of_them_is_chosen() {
        let (mut s, procs) = sample();
        let firefox = row_of(&s, "Firefox");
        s.click(Hit::Row(firefox), &procs);
        assert!(!names(&s).contains(&"[process]"));
        s.click(Hit::Row(firefox), &procs);
        assert_eq!(
            names(&s)[firefox..firefox + 3],
            ["Firefox", "[process]", "[process]"]
        );
        assert_eq!(s.rows[firefox + 2], Row::Proc(2));
        s.click(Hit::Row(firefox + 2), &procs);
        assert_eq!(s.chosen, Some((21, 21)));
        assert_eq!(s.selected_group().unwrap().name.as_ref(), "Firefox");
        s.click(Hit::Row(firefox), &procs);
        assert!(!names(&s).contains(&"[process]"));
        assert_eq!(s.chosen, None);
    }

    #[test]
    fn enter_lists_the_selected_app_processes() {
        let (mut s, procs) = sample();
        let kitty = s.selected_row().unwrap();
        s.press(Press::Enter, 10, &procs);
        assert_eq!(s.rows[kitty + 1], Row::Proc(3));
        s.press(Press::Enter, 10, &procs);
        assert!(!names(&s).contains(&"[process]"));
    }

    #[test]
    fn the_parent_click_chooses_the_parent_in_its_own_app() {
        let (mut s, procs) = sample();
        let firefox = row_of(&s, "Firefox");
        s.click(Hit::Row(firefox), &procs);
        s.click(Hit::Row(firefox), &procs);
        s.click(Hit::Row(firefox + 2), &procs);
        s.click(Hit::Parent, &procs);
        assert_eq!(s.chosen, Some((20, 20)));
        // firefox's parent is the compositor, a background group
        s.click(Hit::Parent, &procs);
        assert_eq!(s.chosen, Some((10, 10)));
        assert_eq!(s.selected_group().unwrap().name.as_ref(), "infynitae");
        let at = row_of(&s, "infynitae");
        assert_eq!(s.rows[at + 1], Row::Proc(0));
    }

    #[test]
    fn a_chosen_process_that_ended_is_let_go() {
        let (mut s, mut procs) = sample();
        let firefox = row_of(&s, "Firefox");
        s.click(Hit::Row(firefox), &procs);
        s.click(Hit::Row(firefox), &procs);
        s.click(Hit::Row(firefox + 2), &procs);
        procs.remove(2);
        let names = vec!["Firefox".to_string(), "kitty".to_string()];
        s.set_groups(group(&procs, &names, 1000), &procs);
        assert_eq!(s.chosen, None);
    }
    #[test]
    fn lower_priority_asks_for_the_next_step_down() {
        let (mut s, procs) = sample();
        let firefox = row_of(&s, "Firefox");
        s.click(Hit::Row(firefox), &procs);
        s.click(Hit::Row(firefox), &procs);
        s.click(Hit::Row(firefox + 2), &procs);
        assert_eq!(
            s.click(Hit::Lower(0), &procs),
            vec![Effect::Lower(21, 21, 10)]
        );
        assert_eq!(
            s.click(Hit::Lower(10), &procs),
            vec![Effect::Lower(21, 21, 19)]
        );
        assert_eq!(s.click(Hit::Lower(19), &procs), vec![]);
    }

    fn service(unit: &str) -> Service {
        Service {
            unit: unit.into(),
            name: unit.into(),
            system: false,
            active: "active".into(),
            sub: "running".into(),
            cgroup: None,
        }
    }

    #[test]
    fn a_unit_link_shows_its_service_once_the_list_is_read() {
        let (mut s, _) = sample();
        assert_eq!(
            s.open_unit("b.service".into()),
            vec![Effect::Load(Page::Services)]
        );
        s.set_services(vec![service("a.service"), service("b.service")]);
        assert_eq!(s.tab, Page::Services);
        assert_eq!(s.scroll, 1);
        // a later read leaves the list where the person scrolled it
        s.scroll = 0;
        s.set_services(vec![service("a.service"), service("b.service")]);
        assert_eq!(s.scroll, 0);
    }

    fn table_pids(s: &State, procs: &[Proc]) -> Vec<u32> {
        s.table.iter().map(|&i| procs[i].pid).collect()
    }

    #[test]
    fn the_details_table_is_off_until_asked_for() {
        let (s, procs) = sample();
        assert!(!s.table_on);
        assert!(table_pids(&s, &procs).is_empty());
    }

    #[test]
    fn the_details_table_lists_every_process_by_cpu() {
        let (mut s, procs) = sample();
        s.click(Hit::Table, &procs);
        assert_eq!(table_pids(&s, &procs), vec![30, 20, 21, 10, 40]);
    }

    #[test]
    fn the_details_table_sorts_by_the_column_clicked() {
        let (mut s, procs) = sample();
        s.click(Hit::Table, &procs);
        s.click(Hit::SortTable(Detail::Pid), &procs);
        assert_eq!(table_pids(&s, &procs), vec![10, 20, 21, 30, 40]);
    }

    #[test]
    fn a_table_row_chooses_its_process_in_its_app() {
        let (mut s, procs) = sample();
        s.click(Hit::Table, &procs);
        s.click(Hit::TableRow(2), &procs);
        assert_eq!(s.chosen, Some((21, 21)));
        assert_eq!(s.selected_group().unwrap().name.as_ref(), "Firefox");
    }

    #[test]
    fn down_in_the_table_chooses_the_next_process() {
        let (mut s, procs) = sample();
        s.click(Hit::Table, &procs);
        s.click(Hit::TableRow(0), &procs);
        s.press(Press::Down, 10, &procs);
        assert_eq!(s.chosen, Some((20, 20)));
    }

    #[test]
    fn the_column_chooser_keeps_the_columns_in_their_order() {
        let (mut s, procs) = sample();
        s.click(Hit::Column(Detail::User), &procs);
        s.click(Hit::Column(Detail::Parent), &procs);
        assert_eq!(
            s.columns,
            vec![Detail::Pid, Detail::Parent, Detail::Cpu, Detail::Memory]
        );
    }

    #[test]
    fn process_and_text_context_menus_work_with_keys_and_clicks() {
        let (mut s, procs) = sample();
        let firefox = s
            .rows
            .iter()
            .position(|r| matches!(r, Row::Group(i) if s.groups[*i].name.as_ref() == "Firefox"))
            .unwrap();
        s.right_click(Some(Hit::Row(firefox)), (320.0, 240.0), &procs);
        assert!(s.menu.is_some());
        // First-letter jump + Space activates "End"
        let _ = s.press(Press::Char('e'), 10, &procs);
        let fx = s.press(Press::Char(' '), 10, &procs);
        assert!(s.menu.is_none());
        assert!(
            matches!(fx.as_slice(), [Effect::Signal(Signal::End, name, _)] if name == "Firefox")
        );

        // Clicking MenuBackdrop closes without activating anything underneath
        s.right_click(Some(Hit::Row(firefox)), (320.0, 240.0), &procs);
        assert!(s.click(Hit::MenuBackdrop, &procs).is_empty());
        assert!(s.menu.is_none());

        // Search box right-click menu: Copy, Paste, Clear
        s.search = "kitty".into();
        s.right_click(Some(Hit::Search), (80.0, 30.0), &procs);
        let _ = s.press(Press::Char('c'), 10, &procs);
        let fx = s.press(Press::Enter, 10, &procs);
        assert_eq!(fx, vec![Effect::Copy("kitty".into())]);
        s.right_click(Some(Hit::Search), (80.0, 30.0), &procs);
        let _ = s.press(Press::End, 10, &procs); // Clear
        let _ = s.press(Press::Enter, 10, &procs);
        assert!(s.search.is_empty());
        let _ = s.apply_paste(TextTarget::Search, "fire\n", &procs);
        assert_eq!(s.search, "fire");
    }

    #[test]
    fn a_process_menu_closes_when_its_app_ends() {
        let (mut s, procs) = sample();
        let firefox = s
            .rows
            .iter()
            .position(|r| matches!(r, Row::Group(i) if s.groups[*i].name.as_ref() == "Firefox"))
            .unwrap();
        s.right_click(Some(Hit::Row(firefox)), (320.0, 240.0), &procs);
        assert_eq!(s.menu_key_hit(&procs), Some(Hit::Row(firefox)));
        let groups = s.groups.clone();
        s.set_groups(groups.clone(), &procs);
        assert!(s.menu.is_some(), "a new read with the app still there");
        let without: Vec<Group> = groups
            .into_iter()
            .filter(|g| g.name.as_ref() != "Firefox")
            .collect();
        s.set_groups(without.clone(), &procs);
        assert!(s.menu.is_none(), "End would reach another app");

        s.search = "kitty".into();
        s.right_click(Some(Hit::Search), (80.0, 30.0), &procs);
        s.set_groups(without, &procs);
        assert!(
            s.menu.is_some(),
            "a text menu does not follow the processes"
        );
        assert_eq!(s.menu_key_hit(&procs), Some(Hit::Search));
    }

    #[test]
    fn protected_and_foreign_groups_disable_end_and_kill_in_menu() {
        let (mut s, procs) = sample();
        let firefox_row = s
            .rows
            .iter()
            .position(|r| matches!(r, Row::Group(i) if s.groups[*i].name.as_ref() == "Firefox"))
            .unwrap();
        let Row::Group(gi) = s.rows[firefox_row] else {
            unreachable!();
        };
        s.groups[gi].session = true;
        s.right_click(Some(Hit::Row(firefox_row)), (320.0, 240.0), &procs);
        let menu = s.menu.as_ref().expect("menu open");
        let end = menu
            .items
            .iter()
            .find(|it| it.action == ContextAction::End)
            .unwrap();
        let kill = menu
            .items
            .iter()
            .find(|it| it.action == ContextAction::Kill)
            .unwrap();
        let folder = menu
            .items
            .iter()
            .find(|it| it.action == ContextAction::OpenFolder)
            .unwrap();
        assert!(!end.enabled, "session group must disable End");
        assert!(!kill.enabled, "session group must disable Kill");
        assert!(
            folder.enabled,
            "own session group keeps Open folder enabled"
        );

        s.groups[gi].session = false;
        s.groups[gi].own = false;
        s.right_click(Some(Hit::Row(firefox_row)), (320.0, 240.0), &procs);
        let menu = s.menu.as_ref().expect("menu open");
        let end = menu
            .items
            .iter()
            .find(|it| it.action == ContextAction::End)
            .unwrap();
        let kill = menu
            .items
            .iter()
            .find(|it| it.action == ContextAction::Kill)
            .unwrap();
        let folder = menu
            .items
            .iter()
            .find(|it| it.action == ContextAction::OpenFolder)
            .unwrap();
        assert!(!end.enabled, "foreign group must disable End");
        assert!(!kill.enabled, "foreign group must disable Kill");
        assert!(!folder.enabled, "foreign group must disable Open folder");
    }

    #[test]
    fn ctrl_backspace_and_ctrl_u_edit_search_and_setting_text() {
        let mut s = State::new(1000);
        let procs = Vec::new();
        for c in "wallpaper dark  ".chars() {
            s.press(Press::Char(c), 10, &procs);
        }
        assert_eq!(s.search, "wallpaper dark  ");
        s.press(Press::BackspaceWord, 10, &procs);
        assert_eq!(s.search, "wallpaper ");
        s.press(Press::ClearInput, 10, &procs);
        assert!(s.search.is_empty());

        s.typing = Some(("CLIPS_DIR", "/mnt/II/Clips ".into()));
        s.press(Press::BackspaceWord, 10, &procs);
        assert_eq!(s.typing.as_ref().unwrap().1, "");
        s.typing = Some(("CLIPS_DIR", "one two".into()));
        s.press(Press::BackspaceWord, 10, &procs);
        assert_eq!(s.typing.as_ref().unwrap().1, "one ");
        s.press(Press::ClearInput, 10, &procs);
        assert_eq!(s.typing.as_ref().unwrap().1, "");
    }

    #[test]
    fn settings_arrows_navigate_and_nudge_controls() {
        let (mut s, procs) = sample();
        let cfg = ConfigData::default();
        let shown: Vec<pages::Row> = pages::rows().collect();
        s.set_config(cfg, shown, Vec::new(), &procs);
        s.open_page(Page::Windows);

        // Down selects the first setting row; Home/End jump to ends; Tab advances.
        s.press(Press::Down, 10, &procs);
        let first = s.marked.expect("first setting marked");
        s.press(Press::Down, 10, &procs);
        let second = s.marked.expect("second setting marked");
        assert_ne!(first, second);
        s.press(Press::Home, 10, &procs);
        assert_eq!(s.marked, Some(first));
        s.press(Press::End, 10, &procs);
        let last = s.marked.expect("last setting marked");
        assert_ne!(first, last);
        s.press(Press::Home, 10, &procs);
        s.press(Press::Tab { shift: false }, 10, &procs);
        assert_eq!(s.marked, Some(second));

        // Left/Right on a switch sets off/on and emits a Write effect.
        s.marked = Some("FOCUS_CYCLE_NAVIGATE");
        let fx = s.press(Press::Left, 10, &procs);
        let fx2 = s.press(Press::Right, 10, &procs);
        assert!(
            !fx.is_empty() || !fx2.is_empty(),
            "Left/Right should toggle a switch setting"
        );

        // Enter on a pick opens its choice list.
        s.marked = Some("FOCUS_FOLLOWS_MOUSE");
        s.press(Press::Enter, 10, &procs);
        assert_eq!(s.open_pick, Some("FOCUS_FOLLOWS_MOUSE"));
        // Arrow keys and Enter navigate and choose inside the open pick.
        s.press(Press::Down, 10, &procs);
        let fx = s.press(Press::Enter, 10, &procs);
        assert_eq!(s.open_pick, None);
        assert!(
            !fx.is_empty(),
            "Enter inside open pick should commit choice"
        );
    }

    #[test]
    fn search_swallows_navigation_keys_without_leaking_to_hidden_tabs() {
        let (mut s, procs) = with_config();
        s.open_page(Page::Windows);
        s.marked = Some("FOCUS_CYCLE_NAVIGATE");
        typed(&mut s, "dark", &procs);
        assert!(!s.found.is_empty());
        // Left/Right/Tab/Delete must NOT mutate hidden settings while searching.
        assert!(s.press(Press::Left, 10, &procs).is_empty());
        assert!(s.press(Press::Right, 10, &procs).is_empty());
        assert!(s.press(Press::Tab { shift: false }, 10, &procs).is_empty());
        assert!(s
            .press(Press::Delete { shift: false }, 10, &procs)
            .is_empty());
        // PageDown / PageUp move within search results.
        s.press(Press::PageDown, 2, &procs);
        assert!(s.found_at < s.found.len());
    }

    #[test]
    fn clicking_active_text_field_preserves_edits_and_capture_guards_races() {
        let (mut s, procs) = with_config();
        s.open_page(Page::Appearance);
        s.click(Hit::Type("FONT_NAME"), &procs);
        s.press(Press::Char('X'), 10, &procs);
        let edited = s.typing.as_ref().unwrap().1.clone();
        // Clicking the same active text field must NOT wipe edits.
        s.click(Hit::Type("FONT_NAME"), &procs);
        assert_eq!(s.typing.as_ref().unwrap().1, edited);

        // Second capture click while capturing is ignored; empty normalized chord is rejected.
        s.open_page(Page::Shortcuts);
        assert_eq!(
            s.click(Hit::Capture("BIND_LOCK"), &procs),
            [Effect::Capture]
        );
        assert!(s.click(Hit::Capture("BIND_TERMINAL"), &procs).is_empty());
        assert_eq!(s.capturing, Some("BIND_LOCK"));
        assert!(s.captured(Ok(Some("SUPER+UNKNOWN_KEY".into()))).is_empty());
        assert!(s.message.is_some());

        // Switching tabs clears conflict, menu, and capturing.
        s.capturing = Some("BIND_LOCK");
        s.open_page(Page::Windows);
        assert_eq!(s.capturing, None);
        assert_eq!(s.conflict, None);
        assert_eq!(s.menu, None);
    }

    #[test]
    fn details_table_enter_noop_and_expanded_process_keyboard_nav_and_menu() {
        let (mut s, procs) = sample();
        let firefox = row_of(&s, "Firefox");
        s.click(Hit::Row(firefox), &procs);
        // Menu key on a group row shows the group menu with "Show processes".
        s.press(Press::Menu, 10, &procs);
        assert!(
            s.menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .any(|i| i.action == ContextAction::ToggleExpand),
            "Menu key on group row should open group menu"
        );
        s.press(Press::Escape, 10, &procs);

        // Expand Firefox and step down into its child processes with Down.
        s.press(Press::Enter, 10, &procs);
        s.press(Press::Down, 10, &procs);
        assert_eq!(s.chosen, Some((20, 20)));
        s.press(Press::Down, 10, &procs);
        assert_eq!(s.chosen, Some((21, 21)));
        // OpenFolder prefers the chosen process PID.
        assert_eq!(s.click(Hit::OpenFolder, &procs), [Effect::OpenFolder(21)]);

        // Enter in Details table does NOT clear chosen or toggle hidden groups.
        s.click(Hit::Table, &procs);
        s.click(Hit::TableRow(0), &procs);
        let chosen_before = s.chosen;
        s.press(Press::Enter, 10, &procs);
        assert_eq!(s.chosen, chosen_before);
    }

    #[test]
    fn processes_left_right_expand_collapse_and_home_end_jump() {
        let (mut s, procs) = sample();
        assert_eq!(s.tab, Page::Processes);
        s.press(Press::Home, 10, &procs);
        let first = s.selected.clone().unwrap();
        s.press(Press::End, 10, &procs);
        let last = s.selected.clone().unwrap();
        assert_ne!(first, last);

        // Right expands the selected app group; Left collapses it.
        s.press(Press::Home, 10, &procs);
        assert_eq!(s.open, None);
        s.press(Press::Right, 10, &procs);
        assert_eq!(s.open, s.selected);
        s.press(Press::Left, 10, &procs);
        assert_eq!(s.open, None);
    }
}
