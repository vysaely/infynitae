//! Installed apps from their desktop entries (docs/EDGE_APPS.md section 4), as today's edge reads them
//! (`live/edge-rs/src/modules/apps.rs` 84-250), plus the categories and the terminal flag that the
//! providers' claims and `Action::Launch` need.

use std::path::{Path, PathBuf};

/// An installed program, from its desktop entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct App {
    /// the entry's file name without ".desktop": "steam", "org.qbittorrent.qBittorrent"
    pub id: String,
    pub name: String,
    pub icon: String,
    /// Exec= with the field codes taken out
    pub exec: String,
    /// Categories= split on ';'
    pub categories: Vec<String>,
    pub wm_class: Option<String>,
    /// Terminal=true: started inside the terminal
    pub terminal: bool,
}

/// Takes `%f`, `%u`, `%F`, `%U` and the other field codes out of an Exec line; `%%` is `%`.
pub fn clean_exec(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some('%') => out.push('%'),
                Some(_) => {
                    while out.ends_with(' ') {
                        out.pop();
                    }
                }
                None => break,
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// The file an entry from Files' "Add to apps" runs (live/files/src/added).
fn added_file(line: &str) -> Option<&Path> {
    line.strip_prefix("X-Infynitae-File=").map(Path::new)
}

/// One desktop entry's text as an app; None when it is hidden (NoDisplay, Hidden), has no name or
/// command, or runs an added file that is not there. `id` is its file name without ".desktop".
pub fn parse_entry(id: &str, text: &str) -> Option<App> {
    let mut in_entry = false;
    let (mut hidden, mut terminal) = (false, false);
    let mut app = App {
        id: id.to_string(),
        ..Default::default()
    };
    let mut exec = String::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        // moved or deleted outside Files: shown again if it comes back
        if added_file(line).is_some_and(|f| !f.is_file()) {
            hidden = true;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "NoDisplay" | "Hidden" if v == "true" => hidden = true,
            "Name" if app.name.is_empty() => app.name = v.to_string(),
            "Exec" if exec.is_empty() => exec = v.to_string(),
            "Icon" if app.icon.is_empty() => app.icon = v.to_string(),
            "Categories" if app.categories.is_empty() => {
                app.categories = v
                    .split(';')
                    .filter(|c| !c.is_empty())
                    .map(str::to_string)
                    .collect()
            }
            "StartupWMClass" if app.wm_class.is_none() && !v.is_empty() => {
                app.wm_class = Some(v.to_string())
            }
            "Terminal" => terminal = v == "true",
            _ => {}
        }
    }
    app.exec = clean_exec(&exec);
    app.terminal = terminal;
    (!hidden && !app.name.is_empty() && !app.exec.is_empty()).then_some(app)
}

/// Modification time of each folder in `dirs` (`None` when a folder does not exist or cannot be
/// statted), then of each file that an added entry in them runs: deleting or moving that file
/// changes no folder in `dirs`.
pub fn dir_mtimes(dirs: &[PathBuf]) -> Vec<Option<std::time::SystemTime>> {
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut times: Vec<_> = dirs.iter().map(|d| mtime(d)).collect();
    for dir in dirs {
        // a folder that cannot be listed has no entries to load either
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut added: Vec<_> = rd
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("infynitae-added-")
            })
            .map(|e| e.path())
            .collect();
        added.sort();
        for entry in added {
            let Ok(text) = std::fs::read_to_string(entry) else {
                continue;
            };
            times.extend(text.lines().find_map(added_file).map(mtime));
        }
    }
    times
}

/// The desktop entries in `dirs`, first folder first: a file name seen once (even hidden) hides the
/// same name in later folders. Sorted by name.
pub fn load(dirs: &[PathBuf]) -> Vec<App> {
    let mut apps: Vec<App> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let fname = e.file_name();
            let Some(file) = fname.to_str() else {
                continue;
            };
            let Some(id) = file.strip_suffix(".desktop").filter(|i| !i.is_empty()) else {
                continue;
            };
            if !seen.insert(id.to_string()) {
                continue;
            }
            if let Some(app) = std::fs::read_to_string(e.path())
                .ok()
                .and_then(|t| parse_entry(id, &t))
            {
                apps.push(app);
            }
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

/// The folders desktop entries are found in, in the order they are read.
pub fn dirs() -> Vec<PathBuf> {
    let home = crate::paths::home();
    let mut d = Vec::new();
    match std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
    {
        Some(dh) => d.push(PathBuf::from(dh).join("applications")),
        None => {
            if let Some(h) = &home {
                d.push(h.join(".local/share/applications"))
            }
        }
    }
    if let Some(h) = &home {
        d.push(h.join(".local/share/flatpak/exports/share/applications"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    for p in data_dirs.split(':').filter(|p| !p.is_empty()) {
        d.push(Path::new(p).join("applications"));
    }
    d.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
    d
}

/// Checks whether a window's `app_id` matches `app` (by desktop id, `StartupWMClass`, name, or `Exec` binary).
pub fn app_matches_window_id(app: &App, window_app_id: &str) -> bool {
    let w_stem = window_app_id
        .trim()
        .strip_suffix(".desktop")
        .unwrap_or(window_app_id.trim());
    if w_stem.is_empty() {
        return false;
    }
    let w_last = w_stem.rsplit('.').next().unwrap_or(w_stem);
    let matches_token = |cand: &str| {
        let stem = cand.strip_suffix(".desktop").unwrap_or(cand);
        let last = stem.rsplit('.').next().unwrap_or(stem);
        (!stem.is_empty() && w_stem.eq_ignore_ascii_case(stem))
            || (!last.is_empty() && !w_last.is_empty() && w_last.eq_ignore_ascii_case(last))
    };

    if matches_token(&app.id) {
        return true;
    }
    if app.wm_class.as_deref().is_some_and(matches_token) {
        return true;
    }
    if !app.name.is_empty()
        && (w_stem.eq_ignore_ascii_case(&app.name) || w_last.eq_ignore_ascii_case(&app.name))
    {
        return true;
    }
    let cmd_bin = app
        .exec
        .split_whitespace()
        .next()
        .unwrap_or("")
        .rsplit('/')
        .next()
        .unwrap_or("");
    !cmd_bin.is_empty()
        && (w_stem.eq_ignore_ascii_case(cmd_bin) || w_last.eq_ignore_ascii_case(cmd_bin))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_gives_its_name_command_categories_and_terminal_flag() {
        let a = parse_entry(
            "btop",
            "[Desktop Entry]\nName=btop++\nExec=btop %f\nIcon=btop\nCategories=System;Monitor;ConsoleOnly;\nTerminal=true\n[Desktop Action x]\nName=Other\n",
        )
        .unwrap();
        assert_eq!(a.name, "btop++");
        assert_eq!(a.exec, "btop");
        assert_eq!(a.categories, vec!["System", "Monitor", "ConsoleOnly"]);
        assert!(a.terminal);
        assert!(parse_entry("x", "[Desktop Entry]\nName=X\nExec=x\nNoDisplay=true\n").is_none());
        assert!(parse_entry("x", "[Desktop Entry]\nName=X\n").is_none());
    }

    #[test]
    fn an_added_entry_is_there_only_while_its_file_is() {
        let t = std::env::temp_dir().join(format!("edge-added-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let apps = t.join("applications");
        std::fs::create_dir_all(&apps).unwrap();
        let file = t.join("Tool.AppImage");
        std::fs::write(&file, "").unwrap();
        std::fs::write(
            apps.join("infynitae-added-tool.desktop"),
            format!(
                "[Desktop Entry]\nName=Tool\nExec=tool\nX-Infynitae-File={}\n",
                file.display()
            ),
        )
        .unwrap();
        let dirs = [apps];
        let there = dir_mtimes(&dirs);
        assert_eq!(load(&dirs).len(), 1);

        std::fs::rename(&file, t.join("elsewhere")).unwrap();
        assert_ne!(dir_mtimes(&dirs), there, "the next opening reloads");
        assert!(load(&dirs).is_empty());

        std::fs::rename(t.join("elsewhere"), &file).unwrap();
        assert_eq!(dir_mtimes(&dirs), there);
        assert_eq!(load(&dirs).len(), 1);
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn the_first_folder_hides_the_same_entry_later() {
        let t = std::env::temp_dir().join(format!("edge-apps-test-{}", std::process::id()));
        let (a, b) = (t.join("a"), t.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(
            a.join("steam.desktop"),
            "[Desktop Entry]\nName=Steam\nExec=steam\nNoDisplay=true\n",
        )
        .unwrap();
        std::fs::write(
            b.join("steam.desktop"),
            "[Desktop Entry]\nName=Steam\nExec=steam\n",
        )
        .unwrap();
        std::fs::write(
            b.join("mpv.desktop"),
            "[Desktop Entry]\nName=mpv\nExec=mpv %U\nCategories=AudioVideo;Player;\n",
        )
        .unwrap();
        let apps = load(&[a, b]);
        let _ = std::fs::remove_dir_all(&t);
        assert_eq!(
            apps.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            vec!["mpv"]
        );
    }
}
