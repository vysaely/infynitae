//! The prefix's Start menu shortcuts as launcher entries: each .lnk under ProgramData's and each
//! user's Start Menu\Programs becomes ~/.local/share/applications/infynitae-winapp-<name>.desktop,
//! and an entry whose shortcut is gone is removed. Only entries carrying the
//! X-Infynitae-Winapp-Link line are ever changed or removed.

use crate::{icon, lnk};
use std::path::{Path, PathBuf};

pub const ID_PREFIX: &str = "infynitae-winapp-";
const MARK: &str = "X-Infynitae-Winapp-Link=";
pub const START_MENU_PATH: &str = "Microsoft/Windows/Start Menu/Programs";

/// A shortcut that will be an entry.
#[derive(Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub lnk: PathBuf,
    /// the shortcut's file name without .lnk, as the Start menu shows it
    pub name: String,
    pub comment: Option<String>,
    pub target: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// the file the icon is in and the icon's index there
    pub icon_from: PathBuf,
    pub icon_index: i32,
}

/// The Start menu folders of a prefix that exist: ProgramData's (for all users) and each user's.
pub fn start_menus(prefix: &Path) -> Vec<PathBuf> {
    let c = prefix.join("drive_c");
    let mut dirs = vec![c.join("ProgramData").join(START_MENU_PATH)];
    if let Ok(rd) = std::fs::read_dir(c.join("users")) {
        let mut users: Vec<PathBuf> = rd
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        users.sort();
        dirs.extend(
            users
                .into_iter()
                .map(|u| u.join("AppData/Roaming").join(START_MENU_PATH)),
        );
    }
    dirs.retain(|d| d.is_dir());
    dirs
}

/// Every .lnk file under `dirs`, sorted; links (to elsewhere) are not followed.
pub fn find_links(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo: Vec<PathBuf> = dirs.to_vec();
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let p = e.path();
            if t.is_dir() {
                todo.push(p);
            } else if t.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// Why a shortcut is left out of the launcher, or None to keep it: only programs (.exe, .bat,
/// .cmd, .com) are kept, so readme files, web links and manuals go; uninstallers go by their
/// program's name (Inno Setup's unins000.exe, NSIS's uninstall.exe, msiexec for .msi) or the
/// shortcut's; readme and website shortcuts by the shortcut's name.
pub fn skip_reason(name: &str, target: &Path) -> Option<&'static str> {
    let lower = |s: &std::ffi::OsStr| s.to_string_lossy().to_lowercase();
    let ext = target.extension().map(lower).unwrap_or_default();
    if !matches!(ext.as_str(), "exe" | "bat" | "cmd" | "com") {
        return Some("not a program");
    }
    let stem = target.file_stem().map(lower).unwrap_or_default();
    if stem.starts_with("unins") || stem.contains("uninstall") || stem == "msiexec" {
        return Some("an uninstaller");
    }
    let words: String = name
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    if words.contains("uninst") {
        Some("an uninstaller")
    } else if words.contains("readme") {
        Some("a readme")
    } else if words.contains("website") || words.contains("homepage") {
        Some("a website")
    } else {
        None
    }
}

/// A shortcut file read and checked; Err says why it is left out.
pub fn read_shortcut(lnk_path: &Path, prefix: &Path) -> Result<Shortcut, String> {
    let bytes = std::fs::read(lnk_path).map_err(|e| format!("cannot be read: {e}"))?;
    let link = lnk::parse(&bytes).ok_or("not a shortcut file")?;
    let target = link
        .target
        .as_deref()
        .and_then(|t| lnk::to_unix(t, prefix))
        .or_else(|| {
            link.relative_path
                .as_deref()
                .and_then(|r| lnk::relative_to(lnk_path, r))
        })
        .ok_or("no target path on a drive")?;
    let name = lnk_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(why) = skip_reason(&name, &target) {
        return Err(why.to_string());
    }
    if !target.is_file() {
        return Err(format!("its program {} is not there", target.display()));
    }
    let cwd = link
        .working_dir
        .as_deref()
        .and_then(|w| lnk::to_unix(w, prefix))
        .filter(|w| w.is_dir());
    let args = link
        .arguments
        .as_deref()
        .map(lnk::split_arguments)
        .unwrap_or_default();
    // the shortcut's own icon when it names an .exe, .dll or .ico that is there; else the target's
    let (icon_from, icon_index) = match link
        .icon_location
        .as_deref()
        .and_then(|i| lnk::to_unix(i, prefix))
        .filter(|p| p.is_file())
    {
        Some(p) => (p, link.icon_index),
        None => (target.clone(), 0),
    };
    Ok(Shortcut {
        lnk: lnk_path.to_path_buf(),
        name,
        comment: link.description,
        target,
        args,
        cwd,
        icon_from,
        icon_index,
    })
}

/// The entry id for a shortcut name: letters and digits in lower case, the rest as single dashes.
pub fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            s.push(c);
        } else if !s.ends_with('-') {
            s.push('-');
        }
    }
    let s = s.trim_matches('-');
    if s.is_empty() {
        "app".into()
    } else {
        s.into()
    }
}

/// One Exec argument: as it is when it has only plain characters, else in double quotes. None
/// when it has a character that a launcher running Exec through a shell (the edge) and one
/// following the desktop entry rules (GLib) would read differently: `"`, `` ` ``, `$`, `\` or a
/// control character. `%` is doubled: a single one starts a field code.
fn exec_arg(a: &str) -> Option<String> {
    if a.chars()
        .any(|c| c.is_control() || matches!(c, '"' | '`' | '$' | '\\'))
    {
        return None;
    }
    let a = a.replace('%', "%%");
    let plain = !a.is_empty()
        && a.chars()
            .all(|c| c.is_alphanumeric() || "_-./:=+,@%".contains(c));
    Some(if plain { a } else { format!("\"{a}\"") })
}

/// The Exec line: the runner, the working folder, the program and its arguments. Windows paths in
/// the arguments get `/` for `\` (Windows reads both in paths, and a `\` cannot be written the same
/// for every launcher). None when an argument cannot be written.
pub fn exec_line(runner: &Path, s: &Shortcut) -> Option<String> {
    let mut parts = vec![exec_arg(&runner.to_string_lossy())?, "run".into()];
    if let Some(cwd) = &s.cwd {
        parts.push("--cwd".into());
        parts.push(exec_arg(&cwd.to_string_lossy())?);
    }
    parts.push(exec_arg(&s.target.to_string_lossy())?);
    for a in &s.args {
        parts.push(exec_arg(&a.replace('\\', "/"))?);
    }
    Some(parts.join(" "))
}

/// A desktop entry string value: `\` written as `\\`, control characters as spaces.
fn value(v: &str) -> String {
    v.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .replace('\\', "\\\\")
}

pub fn entry_text(exec: &str, s: &Shortcut, icon: Option<&Path>) -> String {
    let mut t = format!(
        "[Desktop Entry]\nType=Application\nName={}\n",
        value(&s.name)
    );
    if let Some(c) = &s.comment {
        t += &format!("Comment={}\n", value(c));
    }
    t += &format!("Exec={exec}\n");
    if let Some(cwd) = &s.cwd {
        t += &format!("Path={}\n", value(&cwd.to_string_lossy()));
    }
    if let Some(i) = icon {
        t += &format!("Icon={}\n", value(&i.to_string_lossy()));
    }
    t += &format!(
        "Terminal=false\n{MARK}{}\n",
        value(&s.lnk.to_string_lossy())
    );
    t
}

/// What a sync did, for the log.
#[derive(Debug, Default)]
pub struct Report {
    pub written: Vec<String>,
    pub removed: Vec<String>,
    pub skipped: Vec<(PathBuf, String)>,
}

/// Writes `bytes` to `path` through a temporary file, unless it holds them already. True when
/// written.
fn write_if_changed(path: &Path, bytes: &[u8]) -> std::io::Result<bool> {
    if std::fs::read(path).is_ok_and(|old| old == bytes) {
        return Ok(false);
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

/// The icon PNG for an entry, made again when its program changed since; None when the program
/// has no icon the launcher could show.
fn icon_for(s: &Shortcut, png: &Path) -> Option<PathBuf> {
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    if let (Some(made), Some(src)) = (mtime(png), mtime(&s.icon_from)) {
        if made >= src {
            return Some(png.to_path_buf());
        }
    }
    let bytes = std::fs::read(&s.icon_from).ok()?;
    let data = icon::png_from(&bytes, s.icon_index)?;
    match write_if_changed(png, &data) {
        Ok(_) => Some(png.to_path_buf()),
        Err(e) => {
            eprintln!("infynitae-winapp: cannot write {}: {e}", png.display());
            None
        }
    }
}

/// Makes the entries in `apps` match the shortcuts in the prefix's Start menus; icons go to
/// `icons`. `runner` is the path Exec starts.
pub fn sync(prefix: &Path, apps: &Path, icons: &Path, runner: &Path) -> std::io::Result<Report> {
    let mut report = Report::default();
    let mut keep: Vec<String> = Vec::new();
    let links = find_links(&start_menus(prefix));
    if !links.is_empty() {
        std::fs::create_dir_all(apps)?;
        std::fs::create_dir_all(icons)?;
    }
    for path in links {
        let s = match read_shortcut(&path, prefix) {
            Ok(s) => s,
            Err(why) => {
                report.skipped.push((path, why));
                continue;
            }
        };
        let Some(exec) = exec_line(runner, &s) else {
            report.skipped.push((
                path,
                "an argument has a \", `, $ or control character".into(),
            ));
            continue;
        };
        // two shortcuts of one name (in two Start menus): the second gets -2
        let base = format!("{ID_PREFIX}{}", slug(&s.name));
        let mut id = base.clone();
        let mut n = 2;
        while keep.contains(&id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        let png = icons.join(format!("{id}.png"));
        let icon = icon_for(&s, &png);
        if icon.is_none() {
            let _ = std::fs::remove_file(&png);
        }
        let text = entry_text(&exec, &s, icon.as_deref());
        if write_if_changed(&apps.join(format!("{id}.desktop")), text.as_bytes())? {
            report.written.push(id.clone());
        }
        keep.push(id);
    }
    // entries of shortcuts that are gone (or now skipped)
    if let Ok(rd) = std::fs::read_dir(apps) {
        for e in rd.flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            let Some(id) = file
                .strip_suffix(".desktop")
                .filter(|i| i.starts_with(ID_PREFIX))
            else {
                continue;
            };
            if keep.iter().any(|k| k == id) {
                continue;
            }
            let ours = std::fs::read_to_string(e.path())
                .is_ok_and(|t| t.lines().any(|l| l.starts_with(MARK)));
            if ours {
                std::fs::remove_file(e.path())?;
                let _ = std::fs::remove_file(icons.join(format!("{id}.png")));
                report.removed.push(id.to_string());
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lnk::tests::wine_link;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("winapp-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn skip_rules() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(skip_reason("Game", &p("/c/Game/game.exe")), None);
        assert_eq!(skip_reason("Tool", &p("/c/Tool/run.BAT")), None);
        assert_eq!(
            skip_reason("Uninstall Game", &p("/c/Game/x.exe")),
            Some("an uninstaller")
        );
        assert_eq!(
            skip_reason("Удалить Game", &p("/c/Game/unins000.exe")),
            Some("an uninstaller")
        );
        assert_eq!(
            skip_reason("Game", &p("/c/Game/Uninstall.exe")),
            Some("an uninstaller")
        );
        assert_eq!(
            skip_reason("Remove", &p("/c/windows/system32/msiexec.exe")),
            Some("an uninstaller")
        );
        assert_eq!(
            skip_reason("Read Me", &p("/c/Game/viewer.exe")),
            Some("a readme")
        );
        assert_eq!(
            skip_reason("README", &p("/c/Game/readme.txt")),
            Some("not a program")
        );
        assert_eq!(
            skip_reason("Game Website", &p("/c/Game/site.url")),
            Some("not a program")
        );
        assert_eq!(
            skip_reason("Visit the web-site", &p("/c/Game/open.exe")),
            Some("a website")
        );
        assert_eq!(
            skip_reason("Manual", &p("/c/Game/manual.pdf")),
            Some("not a program")
        );
        assert_eq!(skip_reason("Folder", &p("/c/Game")), Some("not a program"));
    }

    #[test]
    fn exec_quoting() {
        assert_eq!(exec_arg("-windowed").as_deref(), Some("-windowed"));
        assert_eq!(exec_arg("a b").as_deref(), Some("\"a b\""));
        assert_eq!(exec_arg("").as_deref(), Some("\"\""));
        assert_eq!(exec_arg("50%").as_deref(), Some("50%%"));
        assert_eq!(exec_arg("it's").as_deref(), Some("\"it's\""));
        for bad in ["a\"b", "$HOME", "a`b`", "a\\b", "a\nb"] {
            assert_eq!(exec_arg(bad), None, "{bad}");
        }
        let s = Shortcut {
            lnk: "/p/x.lnk".into(),
            name: "Game".into(),
            comment: None,
            target: "/p/drive_c/Program Files/Game/game.exe".into(),
            args: vec!["-config".into(), "C:\\Game\\my cfg.ini".into()],
            cwd: Some("/p/drive_c/Program Files/Game".into()),
            icon_from: "/p/drive_c/Program Files/Game/game.exe".into(),
            icon_index: 0,
        };
        assert_eq!(
            exec_line(Path::new("/home/u/.local/bin/infynitae-winapp"), &s).unwrap(),
            "/home/u/.local/bin/infynitae-winapp run --cwd \"/p/drive_c/Program Files/Game\" \"/p/drive_c/Program Files/Game/game.exe\" -config \"C:/Game/my cfg.ini\""
        );
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("My Game: Deluxe!"), "my-game-deluxe");
        assert_eq!(slug("Мир Танков"), "мир-танков");
        assert_eq!(slug("..."), "app");
    }

    /// A prefix with a game (an icon inside), its uninstaller and readme, in both Start menus.
    fn prefix_with_shortcuts(root: &Path) -> PathBuf {
        let prefix = root.join("Windows");
        let game = prefix.join("drive_c/Program Files/Game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(
            game.join("game.exe"),
            crate::icon::tests::program(&[(2, 32, crate::icon::tests::dib32())]),
        )
        .unwrap();
        std::fs::write(game.join("unins000.exe"), b"MZ").unwrap();
        std::fs::write(game.join("readme.txt"), b"text").unwrap();
        let all = prefix
            .join("drive_c/ProgramData")
            .join(START_MENU_PATH)
            .join("Game");
        let mine = prefix
            .join("drive_c/users/steamuser/AppData/Roaming")
            .join(START_MENU_PATH);
        std::fs::create_dir_all(&all).unwrap();
        std::fs::create_dir_all(&mine).unwrap();
        let w = |dir: &Path, name: &str, target: &str, args: &str| {
            std::fs::write(
                dir.join(name),
                wine_link(target, "C:\\Program Files\\Game", args, "The game"),
            )
            .unwrap()
        };
        w(
            &all,
            "Game.lnk",
            "C:\\Program Files\\Game\\game.exe",
            "-windowed",
        );
        w(
            &all,
            "Uninstall Game.lnk",
            "C:\\Program Files\\Game\\unins000.exe",
            "",
        );
        w(
            &all,
            "Readme.lnk",
            "C:\\Program Files\\Game\\readme.txt",
            "",
        );
        w(&mine, "Game.lnk", "C:\\Program Files\\Game\\game.exe", "");
        prefix
    }

    #[test]
    fn entries_written_and_removed_with_their_shortcuts() {
        let t = Tmp::new("sync");
        let prefix = prefix_with_shortcuts(&t.0);
        let apps = t.0.join("applications");
        let icons = t.0.join("icons");
        let runner = Path::new("/bin/infynitae-winapp");
        std::fs::create_dir_all(&apps).unwrap();
        // an entry of someone else's with our prefix but no mark: never touched
        std::fs::write(
            apps.join("infynitae-winapp-other.desktop"),
            "[Desktop Entry]\n",
        )
        .unwrap();

        let r = sync(&prefix, &apps, &icons, runner).unwrap();
        assert_eq!(
            r.written,
            ["infynitae-winapp-game", "infynitae-winapp-game-2"]
        );
        let mut why: Vec<String> = r.skipped.iter().map(|s| s.1.clone()).collect();
        why.sort();
        assert_eq!(why, ["an uninstaller", "not a program"]);

        let game = std::fs::read_to_string(apps.join("infynitae-winapp-game.desktop")).unwrap();
        let dir = prefix.join("drive_c/Program Files/Game");
        let icon = icons.join("infynitae-winapp-game.png");
        assert_eq!(
            game,
            format!(
                "[Desktop Entry]\nType=Application\nName=Game\nComment=The game\nExec=/bin/infynitae-winapp run --cwd \"{d}\" \"{d}/game.exe\" -windowed\nPath={d}\nIcon={i}\nTerminal=false\nX-Infynitae-Winapp-Link={l}\n",
                d = dir.display(),
                i = icon.display(),
                l = prefix
                    .join("drive_c/ProgramData")
                    .join(START_MENU_PATH)
                    .join("Game/Game.lnk")
                    .display()
            )
        );
        assert!(std::fs::read(&icon).unwrap().starts_with(b"\x89PNG"));

        // nothing changed: nothing written
        let r = sync(&prefix, &apps, &icons, runner).unwrap();
        assert!(r.written.is_empty() && r.removed.is_empty());

        // the uninstaller removed the program's shortcuts
        std::fs::remove_dir_all(
            prefix
                .join("drive_c/ProgramData")
                .join(START_MENU_PATH)
                .join("Game"),
        )
        .unwrap();
        let r = sync(&prefix, &apps, &icons, runner).unwrap();
        // the user's own shortcut keeps the first id now: its entry is rewritten under it
        assert_eq!(r.written, ["infynitae-winapp-game"]);
        assert_eq!(r.removed, ["infynitae-winapp-game-2"]);
        assert!(!icons.join("infynitae-winapp-game-2.png").exists());

        std::fs::remove_dir_all(prefix.join("drive_c/users")).unwrap();
        let r = sync(&prefix, &apps, &icons, runner).unwrap();
        assert_eq!(r.removed, ["infynitae-winapp-game"]);
        assert!(!icon.exists());
        let left: Vec<String> = std::fs::read_dir(&apps)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["infynitae-winapp-other.desktop"]);
    }

    #[test]
    fn a_shortcut_whose_program_is_missing_waits() {
        let t = Tmp::new("missing");
        let prefix = prefix_with_shortcuts(&t.0);
        std::fs::remove_file(prefix.join("drive_c/Program Files/Game/game.exe")).unwrap();
        let r = sync(&prefix, &t.0.join("a"), &t.0.join("i"), Path::new("/x")).unwrap();
        assert!(r.written.is_empty());
        assert!(r.skipped.iter().any(|(_, w)| w.contains("is not there")));
    }
}
