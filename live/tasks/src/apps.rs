//! Processes grouped as the list shows them. An app is an installed app (a `.desktop` entry whose
//! program a process runs) with every process under it; the rest is background, one group per
//! name, the kernel's own threads one group.

use crate::procs::Proc;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Programs a `.desktop` entry may start through that say nothing about the app's own process.
const LAUNCHERS: &[&str] = &[
    "env",
    "sh",
    "bash",
    "flatpak",
    "python",
    "python3",
    "java",
    "gtk-launch",
    "dex",
];

/// The installed apps, found by the names of the programs they run.
#[derive(Debug, Default)]
pub struct Desktop {
    pub names: Vec<String>,
    by_program: HashMap<String, u16>,
}

/// From one `.desktop` file: its Name and the program names its process may have (the Exec's
/// program, StartupWMClass, the last part of the file's id), in lower case.
pub fn parse_entry(id: &str, text: &str) -> Option<(String, Vec<String>)> {
    let mut in_entry = false;
    let (mut name, mut exec, mut class) = (None, None, None);
    let (mut app, mut hidden) = (false, false);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "Name" => name = name.or(Some(v.trim().to_string())),
            "Exec" => exec = exec.or(Some(v.trim().to_string())),
            "StartupWMClass" => class = class.or(Some(v.trim().to_ascii_lowercase())),
            "Type" => app = v.trim() == "Application",
            // NoDisplay entries are handlers ("URL Launcher") that run another app's program
            "Hidden" | "NoDisplay" => hidden |= v.trim() == "true",
            _ => {}
        }
    }
    if !app || hidden {
        return None;
    }
    let mut programs = Vec::new();
    let program = exec.as_deref().and_then(|e| {
        e.split_ascii_whitespace()
            .find(|w| !w.contains('='))
            .and_then(|w| w.trim_matches('"').rsplit('/').next())
            .map(str::to_ascii_lowercase)
    });
    if let Some(p) = program.filter(|p| !LAUNCHERS.contains(&p.as_str())) {
        programs.push(p);
    }
    if let Some(c) = class.filter(|c| !programs.contains(c)) {
        programs.push(c);
    }
    if let Some(last) = id.rsplit('.').next().map(str::to_ascii_lowercase) {
        if !last.is_empty() && !programs.contains(&last) {
            programs.push(last);
        }
    }
    Some((name?, programs))
}

/// `$XDG_DATA_HOME/applications` then each `$XDG_DATA_DIRS/applications`, the order a desktop
/// looks them up in (the first entry with an id wins).
pub fn application_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".local/share")));
    let dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
    data_home
        .into_iter()
        .chain(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from))
        .map(|d| d.join("applications"))
        .collect()
}

impl Desktop {
    pub fn load(dirs: &[PathBuf]) -> Self {
        let mut d = Desktop::default();
        let mut ids = std::collections::HashSet::new();
        for dir in dirs {
            let mut files = Vec::new();
            collect_desktop_files(dir, dir, &mut files);
            for (id, path) in files {
                if !ids.insert(id.clone()) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                if let Some((name, programs)) = parse_entry(&id, &text) {
                    d.add(name, programs);
                }
            }
        }
        d
    }

    fn add(&mut self, name: String, programs: Vec<String>) {
        let Ok(i) = u16::try_from(self.names.len()) else {
            return;
        };
        self.names.push(name);
        for p in programs {
            self.by_program.entry(p).or_insert(i);
        }
    }

    /// The installed app whose program `process_name` is.
    pub fn find(&self, process_name: &str) -> Option<u16> {
        self.by_program
            .get(&process_name.to_ascii_lowercase())
            .copied()
    }
}

/// The `.desktop` files under `dir` with their ids (`sub/dir/x.desktop` is `sub-dir-x`).
fn collect_desktop_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_desktop_files(root, &path, out);
        } else if path.extension().is_some_and(|e| e == "desktop") {
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let id = rel.with_extension("").to_string_lossy().replace('/', "-");
            out.push((id, path));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    App,
    Background,
}

/// What a group is, across reads: the list keeps its selection and the graphs their lines by it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// an installed app, by the pid and start of the process it started as
    App(u32, u64),
    /// background processes of one name
    Name(Rc<str>),
    /// the kernel's own threads
    Kernel,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub key: Key,
    pub kind: Kind,
    pub name: Rc<str>,
    /// indexes into the process list, the one it started as first
    pub procs: Vec<usize>,
    pub cpu: Option<f32>,
    pub mem: u64,
    pub gpu: Option<f32>,
    pub vram: Option<u64>,
    pub gpu_ns: Option<u64>,
    pub disk: Option<u64>,
    /// one of its processes is the user's own: it may be ended
    pub own: bool,
    /// it holds the compositor: ending it ends the session
    pub session: bool,
}

fn add(a: Option<f32>, b: Option<f32>) -> Option<f32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x + y),
        (x, y) => x.or(y),
    }
}

fn add_u(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.saturating_add(y)),
        (x, y) => x.or(y),
    }
}

/// The compositor and the user's service manager, by process name: ending either ends the
/// session, so their groups are never ended from the list.
const SESSION: [&str; 2] = ["infynitae", "systemd"];

/// Groups `procs` (sorted by pid, as [`crate::procs::ProcReader`] reads them) into apps and
/// background groups. `app_names` are the installed apps' names; `uid` the user's.
pub fn group(procs: &[Proc], app_names: &[String], uid: u32) -> Vec<Group> {
    let index_of = |pid: u32| procs.binary_search_by_key(&pid, |p| p.pid).ok();
    // per process: the nearest process at or above it that is an installed app's program
    let mut app_of: Vec<Option<Option<usize>>> = vec![None; procs.len()];
    let mut chain = Vec::new();
    for i in 0..procs.len() {
        chain.clear();
        let mut cur = Some(i);
        let found = loop {
            let Some(c) = cur else { break None };
            if let Some(known) = app_of[c] {
                break known;
            }
            let p = &procs[c];
            if p.uid == uid && p.desktop.is_some() {
                break Some(c);
            }
            chain.push(c);
            // a parent list is a tree; the bound only keeps a list read across a pid reuse finite
            if chain.len() > 64 || p.ppid <= 1 {
                break None;
            }
            cur = index_of(p.ppid);
        };
        for &c in &chain {
            app_of[c] = Some(found);
        }
        if app_of[i].is_none() {
            app_of[i] = Some(found);
        }
    }

    // a process of an app that its own program started (a browser's second window) belongs to
    // the first one: up to the topmost of a run of the same app
    let top = |mut r: usize| {
        for _ in 0..64 {
            let parent = index_of(procs[r].ppid).and_then(|pi| app_of[pi].flatten());
            match parent {
                Some(up) if up != r && procs[up].desktop == procs[r].desktop => r = up,
                _ => break,
            }
        }
        r
    };

    let mut groups: Vec<Group> = Vec::new();
    let mut index: HashMap<Key, usize> = HashMap::new();
    for (i, p) in procs.iter().enumerate() {
        let root = app_of[i].flatten().filter(|_| p.uid == uid).map(top);
        let (key, kind, name) = if p.pid == 2 || p.ppid == 2 {
            (Key::Kernel, Kind::Background, Rc::from("Kernel"))
        } else if let Some(r) = root {
            let rp = &procs[r];
            let name = rp
                .desktop
                .and_then(|d| app_names.get(d as usize))
                .map_or_else(|| rp.name.clone(), |n| Rc::from(n.as_str()));
            (Key::App(rp.pid, rp.start), Kind::App, name)
        } else {
            (Key::Name(p.name.clone()), Kind::Background, p.name.clone())
        };
        let gi = *index.entry(key.clone()).or_insert_with(|| {
            groups.push(Group {
                key,
                kind,
                name,
                procs: Vec::new(),
                cpu: None,
                mem: 0,
                gpu: None,
                vram: None,
                gpu_ns: None,
                disk: None,
                own: false,
                session: false,
            });
            groups.len() - 1
        });
        let g = &mut groups[gi];
        if root == Some(i) {
            g.procs.insert(0, i);
        } else {
            g.procs.push(i);
        }
        g.cpu = add(g.cpu, p.cpu);
        g.mem = g.mem.saturating_add(p.mem);
        g.gpu = add(g.gpu, p.gpu);
        g.vram = add_u(g.vram, p.vram);
        g.gpu_ns = add_u(g.gpu_ns, p.gpu_ns);
        g.disk = add_u(g.disk, p.disk);
        g.own |= p.uid == uid;
        g.session |= p.uid == uid && SESSION.contains(&&*p.name);
    }
    for g in &mut groups {
        // a GPU is one device: several processes' shares of it add up to at most all of it
        g.gpu = g.gpu.map(|v| v.min(100.0));
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "infynitae_tasks_apps_{tag}_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reads_the_programs_an_entry_runs_and_skips_launchers_and_hidden_ones() {
        let firefox = "[Desktop Entry]\nType=Application\nName=Firefox\nName[de]=Feuerfuchs\n\
Exec=/usr/lib/firefox/firefox %u\nStartupWMClass=firefox\n\n[Desktop Action new-window]\n\
Name=New Window\nExec=/usr/lib/firefox/firefox --new-window %u\n";
        assert_eq!(
            parse_entry("firefox", firefox),
            Some(("Firefox".into(), vec!["firefox".into()]))
        );
        let flatpak = "[Desktop Entry]\nType=Application\nName=Discord\n\
Exec=/usr/bin/flatpak run --branch=stable --command=discord com.discordapp.Discord\n";
        assert_eq!(
            parse_entry("com.discordapp.Discord", flatpak),
            Some(("Discord".into(), vec!["discord".into()]))
        );
        let env =
            "[Desktop Entry]\nType=Application\nName=Steam\nExec=env STEAM_RUNTIME=1 steam %U\n";
        assert_eq!(
            parse_entry("steam", env).unwrap().1,
            vec!["steam".to_string()]
        );
        assert_eq!(
            parse_entry(
                "x",
                "[Desktop Entry]\nType=Link\nName=Docs\nURL=https://x\n"
            ),
            None
        );
        assert_eq!(
            parse_entry(
                "y",
                "[Desktop Entry]\nType=Application\nName=Y\nExec=y\nHidden=true\n"
            ),
            None
        );
    }

    #[test]
    fn the_first_folder_with_an_id_wins_and_subfolders_give_dashed_ids() {
        let dir = temp_dir("load");
        let (user, sys) = (dir.join("user"), dir.join("sys"));
        std::fs::create_dir_all(sys.join("kde")).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(
            sys.join("kitty.desktop"),
            "[Desktop Entry]\nType=Application\nName=kitty\nExec=kitty\n",
        )
        .unwrap();
        std::fs::write(
            user.join("kitty.desktop"),
            "[Desktop Entry]\nType=Application\nName=Terminal\nExec=kitty --single-instance\n",
        )
        .unwrap();
        std::fs::write(
            sys.join("kde/dolphin.desktop"),
            "[Desktop Entry]\nType=Application\nName=Dolphin\nExec=dolphin %u\n",
        )
        .unwrap();
        std::fs::write(
            sys.join("kitty-open.desktop"),
            "[Desktop Entry]\nType=Application\nName=kitty URL Launcher\nExec=kitty +open %U\nNoDisplay=true\n",
        )
        .unwrap();
        let d = Desktop::load(&[user, sys]);
        assert_eq!(d.names, vec!["Terminal".to_string(), "Dolphin".to_string()]);
        assert_eq!(d.find("kitty"), Some(0));
        assert_eq!(d.find("Dolphin"), Some(1));
        assert_eq!(d.find("kde-dolphin"), Some(1));
        assert_eq!(d.find("zsh"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn proc(pid: u32, ppid: u32, name: &str, uid: u32, desktop: Option<u16>) -> Proc {
        Proc {
            pid,
            ppid,
            start: pid as u64 * 10,
            name: Rc::from(name),
            uid,
            state: 'S',
            desktop,
            cpu_ticks: 0,
            cpu: Some(1.0),
            mem: 100,
            gpu_ns: None,
            gpu: None,
            vram: None,
            io: None,
            disk: None,
            drm_fds: Vec::new(),
        }
    }

    #[test]
    fn groups_an_app_with_its_children_and_the_rest_by_name() {
        let names = vec!["Firefox".to_string(), "kitty".to_string()];
        let mut procs = vec![
            proc(1, 0, "systemd", 0, None),
            proc(2, 0, "kthreadd", 0, None),
            proc(3, 2, "kworker/0:1", 0, None),
            proc(500, 1, "NetworkManager", 0, None),
            proc(900, 1, "systemd", 1000, None),
            proc(950, 900, "pipewire", 1000, None),
            proc(1100, 1, "infynitae", 1000, None),
            proc(1200, 1100, "kitty", 1000, Some(1)),
            proc(1201, 1200, "zsh", 1000, None),
            proc(1202, 1201, "cargo", 1000, None),
            proc(1300, 1100, "firefox", 1000, Some(0)),
            proc(1301, 1300, "Isolated Web Co", 1000, None),
            proc(1302, 1300, "Isolated Web Co", 1000, None),
            // a second window's process started by the first one is the same app
            proc(1303, 1300, "firefox", 1000, Some(0)),
            // the same program under a session service: another app of the same name
            proc(1400, 900, "firefox", 1000, Some(0)),
            // its parent ended
            proc(1500, 777, "pipewire", 1000, None),
        ];
        procs[11].gpu = Some(70.0);
        procs[12].gpu = Some(50.0);
        let groups = group(&procs, &names, 1000);
        let shown: Vec<(&str, Kind, Vec<u32>)> = groups
            .iter()
            .map(|g| {
                (
                    &*g.name,
                    g.kind,
                    g.procs.iter().map(|&i| procs[i].pid).collect(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            vec![
                ("systemd", Kind::Background, vec![1, 900]),
                ("Kernel", Kind::Background, vec![2, 3]),
                ("NetworkManager", Kind::Background, vec![500]),
                ("pipewire", Kind::Background, vec![950, 1500]),
                ("infynitae", Kind::Background, vec![1100]),
                ("kitty", Kind::App, vec![1200, 1201, 1202]),
                ("Firefox", Kind::App, vec![1300, 1301, 1302, 1303]),
                ("Firefox", Kind::App, vec![1400]),
            ]
        );
        let firefox = &groups[6];
        assert_eq!(firefox.key, Key::App(1300, 13000));
        assert_eq!(firefox.cpu, Some(4.0));
        assert_eq!(firefox.mem, 400);
        assert_eq!(firefox.gpu, Some(100.0));
        assert!(groups[4].session && !groups[5].session);
        // the user's service manager holds the session too
        assert!(groups[0].session);
        assert!(!groups[2].own && groups[3].own);
    }
}
