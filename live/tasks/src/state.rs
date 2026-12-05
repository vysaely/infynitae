//! What the window shows and what a key or click does to it. No Wayland and no signals here: a
//! change that reaches past the window is returned as an [`Effect`].

use crate::apps::{Group, Key, Kind};
use crate::history::History;
use crate::lists::{Service, Startup, Verb};
use crate::procs::Proc;
use crate::system::Series;
use std::cmp::Ordering;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Processes,
    Performance,
    Startup,
    Services,
    History,
}

pub const TABS: [Tab; 5] = [
    Tab::Processes,
    Tab::Performance,
    Tab::Startup,
    Tab::Services,
    Tab::History,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Name,
    Cpu,
    Memory,
    Gpu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Head(Kind),
    /// an index into [`State::groups`]
    Group(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    End,
    Kill,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// the signal, the app's name, and each process as (pid, start)
    Signal(Signal, String, Vec<(u32, u64)>),
    OpenFolder(u32),
    /// read the list of the tab just opened
    Load(Tab),
    /// an index into the startup list: turn it the other way
    Toggle(usize),
    /// an index into the services
    Service(usize, Verb),
    Log(usize),
}

/// What a click lands on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Tab(Tab),
    Sort(Column),
    /// an index into [`State::rows`]
    Row(usize),
    OpenFolder,
    End,
    Kill,
    ConfirmKill,
    Cancel,
    Toggle(usize),
    Service(usize, Verb),
    Log(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    Up,
    Down,
    PageUp,
    PageDown,
    Enter,
    Escape,
    Backspace,
    Delete { shift: bool },
    NextTab,
    TabNumber(usize),
    Char(char),
}

pub struct State {
    pub tab: Tab,
    pub sort: Column,
    pub search: String,
    pub selected: Option<Key>,
    /// the first row shown of the tab's list
    pub scroll: usize,
    /// the app a Kill is waiting to be confirmed for
    pub confirm: Option<Key>,
    /// what failed last, until the next key or click
    pub message: Option<String>,
    pub groups: Vec<Group>,
    pub rows: Vec<Row>,
    /// each group's CPU over the last minute
    pub lines: HashMap<Key, Series>,
    pub startup: Option<Startup>,
    pub services: Option<Vec<Service>>,
    pub history: Option<History>,
    pub uid: u32,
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

fn contains(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(needle)
}

impl State {
    pub fn new(uid: u32) -> Self {
        Self {
            tab: Tab::Processes,
            sort: Column::Cpu,
            search: String::new(),
            selected: None,
            scroll: 0,
            confirm: None,
            message: None,
            groups: Vec::new(),
            rows: Vec::new(),
            lines: HashMap::new(),
            startup: None,
            services: None,
            history: None,
            uid,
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
        self.arrange(procs);
    }

    /// The rows: apps, then background, each sorted, only those the search finds (by the
    /// group's name or a process's).
    pub fn arrange(&mut self, procs: &[Proc]) {
        let needle = self.search.to_lowercase();
        self.rows.clear();
        for kind in [Kind::App, Kind::Background] {
            let mut found: Vec<usize> = (0..self.groups.len())
                .filter(|&i| {
                    let g = &self.groups[i];
                    g.kind == kind
                        && (needle.is_empty()
                            || contains(&g.name, &needle)
                            || g.procs.iter().any(|&p| contains(&procs[p].name, &needle)))
                })
                .collect();
            if found.is_empty() {
                continue;
            }
            found.sort_by(|&a, &b| by(self.sort, &self.groups[a], &self.groups[b]));
            self.rows.push(Row::Head(kind));
            self.rows.extend(found.into_iter().map(Row::Group));
        }
        if self.selected_row().is_none() {
            self.selected = self.rows.iter().find_map(|r| match r {
                Row::Group(i) => Some(self.groups[*i].key.clone()),
                Row::Head(_) => None,
            });
        }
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

    fn open_tab(&mut self, tab: Tab) -> Vec<Effect> {
        if tab == self.tab {
            return Vec::new();
        }
        self.tab = tab;
        self.scroll = 0;
        self.confirm = None;
        match tab {
            Tab::Startup | Tab::Services | Tab::History => vec![Effect::Load(tab)],
            Tab::Processes | Tab::Performance => Vec::new(),
        }
    }

    pub fn list_len(&self) -> usize {
        match self.tab {
            Tab::Processes => self.rows.len(),
            Tab::Performance => 0,
            Tab::Startup => self.startup.as_ref().map_or(0, |s| s.items.len()),
            Tab::Services => self.services.as_ref().map_or(0, Vec::len),
            Tab::History => self.history.as_ref().map_or(0, |h| h.apps.len()),
        }
    }

    pub fn scroll_by(&mut self, rows: isize, page: usize) {
        let max = self.list_len().saturating_sub(page);
        self.scroll = self.scroll.saturating_add_signed(rows).min(max);
    }

    fn move_selection(&mut self, by: isize, page: usize) {
        if self.tab != Tab::Processes {
            self.scroll_by(by, page);
            return;
        }
        let groups: Vec<usize> = (0..self.rows.len())
            .filter(|&i| matches!(self.rows[i], Row::Group(_)))
            .collect();
        if groups.is_empty() {
            return;
        }
        let at = self
            .selected_row()
            .and_then(|r| groups.iter().position(|&i| i == r))
            .unwrap_or(0);
        let row = groups[at.saturating_add_signed(by).min(groups.len() - 1)];
        if let Row::Group(i) = self.rows[row] {
            self.selected = Some(self.groups[i].key.clone());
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

    pub fn press(&mut self, press: Press, page: usize, procs: &[Proc]) -> Vec<Effect> {
        self.message = None;
        let processes = self.tab == Tab::Processes;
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
            Press::Up => self.move_selection(-1, page),
            Press::Down => self.move_selection(1, page),
            Press::PageUp => self.move_selection(-(page as isize), page),
            Press::PageDown => self.move_selection(page as isize, page),
            Press::Delete { shift: true } if processes => self.ask_kill(),
            Press::Delete { shift: false } if processes => {
                return self
                    .selected
                    .as_ref()
                    .and_then(|k| self.signal(Signal::End, k, procs))
                    .into_iter()
                    .collect();
            }
            Press::Char(c) if processes => {
                self.search.push(c);
                self.scroll = 0;
                self.arrange(procs);
            }
            Press::Backspace if processes => {
                self.search.pop();
                self.scroll = 0;
                self.arrange(procs);
            }
            Press::Escape if processes => {
                self.search.clear();
                self.scroll = 0;
                self.arrange(procs);
            }
            Press::NextTab => {
                let at = TABS.iter().position(|t| *t == self.tab).unwrap_or(0);
                return self.open_tab(TABS[(at + 1) % TABS.len()]);
            }
            Press::TabNumber(n) => {
                if let Some(&t) = TABS.get(n) {
                    return self.open_tab(t);
                }
            }
            Press::Delete { .. }
            | Press::Char(_)
            | Press::Backspace
            | Press::Escape
            | Press::Enter => {}
        }
        Vec::new()
    }

    pub fn click(&mut self, hit: Hit, procs: &[Proc]) -> Vec<Effect> {
        self.message = None;
        let confirm = self.confirm.take();
        let effect = match hit {
            Hit::Tab(t) => return self.open_tab(t),
            Hit::Sort(c) => {
                self.sort = c;
                self.scroll = 0;
                self.arrange(procs);
                None
            }
            Hit::Row(r) => {
                if let Some(Row::Group(i)) = self.rows.get(r) {
                    self.selected = Some(self.groups[*i].key.clone());
                }
                None
            }
            Hit::OpenFolder => self
                .selected_group()
                .and_then(|g| g.procs.first())
                .map(|&i| Effect::OpenFolder(procs[i].pid)),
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
        };
        effect.into_iter().collect()
    }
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
            })
            .collect()
    }

    #[test]
    fn lists_apps_then_background_sorted_and_searched() {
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
        for c in "content".chars() {
            s.press(Press::Char(c), 10, &procs);
        }
        assert_eq!(names(&s), ["[apps]", "Firefox"]);
        assert_eq!(s.selected_group().unwrap().name.as_ref(), "Firefox");
        s.press(Press::Escape, 10, &procs);
        assert_eq!(s.rows.len(), 6);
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
        // the compositor's group is the session: never ended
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
            s.press(Press::TabNumber(3), 10, &procs),
            [Effect::Load(Tab::Services)]
        );
        assert!(s.press(Press::TabNumber(3), 10, &procs).is_empty());
        assert_eq!(
            s.press(Press::NextTab, 10, &procs),
            [Effect::Load(Tab::History)]
        );
        assert!(s.click(Hit::Tab(Tab::Performance), &procs).is_empty());
    }
}
