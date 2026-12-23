//! The About and updates page: what this PC runs, the updates waiting, and the last Settings
//! change, read off the window's thread when the page opens.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use infynitae_settings::config::{sq, RESOLVE_CHECKOUT_SH};
use infynitae_settings::{pages, After};

/// The page's facts; None where the file or command gave nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct About {
    /// the distribution's name and the kernel
    pub system: Option<String>,
    /// the checkout's last commit and its date
    pub version: Option<String>,
    pub time_zone: Option<String>,
    pub updates: Updates,
    /// the last change made from Settings: its key and the value before it ("-" when unset)
    pub last_change: Option<(String, String)>,
    /// the newest file "Save my settings" wrote
    pub saved: Option<String>,
}

/// What live/infynitae-update-check last wrote (every 6 hours while UPDATE_CHECK is on).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Updates {
    pub system: Option<u32>,
    pub infynitae: Option<u32>,
    /// whether pacman-contrib's checkupdates is there to count system updates
    pub checkupdates: Option<bool>,
}

pub const UPDATE_COMMAND: &str = r#"sh "$HOME/.local/bin/xdg-terminal-exec" infynitae-update"#;
pub const SAVE_COMMAND: &str = r#"_d="${INFYNITAE_DIR:-}"; if [ -z "$_d" ] && [ -r "$HOME/.config/infynitae/checkout" ]; then read -r _d < "$HOME/.config/infynitae/checkout"; fi; _d="${_d:-$HOME/infynitae}"; sh "$_d/live/settings.sh" export"#;

fn state_dir(home: &Path) -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"))
}

fn changes_file(home: &Path) -> PathBuf {
    state_dir(home).join("infynitae/settings-changes")
}

pub fn read(home: &Path, checkout: &Path) -> About {
    let text = |p: &Path| std::fs::read_to_string(p).ok();
    let system = text(Path::new("/etc/os-release")).and_then(|os| {
        let kernel = text(Path::new("/proc/sys/kernel/osrelease"))?;
        Some(format!("{}, kernel {}", pretty_name(&os)?, kernel.trim()))
    });
    let version = Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(["log", "-1", "--format=%h of %cs"])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let time_zone = std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|p| zone_of(&p));
    let updates =
        parse_updates(&text(&state_dir(home).join("infynitae/update-status")).unwrap_or_default());
    let last_change = text(&changes_file(home)).and_then(|t| last_change(&t));
    let saved = std::fs::read_dir(home.join("Documents/Infynitae"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("settings-") && n.ends_with(".tar.gz"))
        .max();
    About {
        system,
        version,
        time_zone,
        updates,
        last_change,
        saved,
    }
}

fn pretty_name(os_release: &str) -> Option<String> {
    let v = os_release
        .lines()
        .find_map(|l| l.trim_start().strip_prefix("PRETTY_NAME="))?;
    let v = v.trim().trim_matches('"').trim_matches('\'');
    (!v.is_empty()).then(|| v.to_string())
}

/// "Europe/Prague" from /etc/localtime's link into zoneinfo.
fn zone_of(link: &Path) -> Option<String> {
    let s = link.to_str()?;
    let (_, zone) = s.split_once("zoneinfo/")?;
    (!zone.is_empty()).then(|| zone.to_string())
}

fn parse_updates(text: &str) -> Updates {
    let mut u = Updates::default();
    for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
        let v = v.trim();
        match k.trim() {
            "system" => u.system = v.parse().ok(),
            "infynitae" => u.infynitae = v.parse().ok(),
            "checkupdates" => u.checkupdates = Some(v == "present"),
            _ => {}
        }
    }
    u
}

fn counted(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The updates line: what waits, "Up to date", or empty when the check has not run.
pub fn updates_words(u: &Updates) -> String {
    let (sys, inf) = (u.system.unwrap_or(0), u.infynitae.unwrap_or(0));
    let waiting = match (sys > 0 && u.checkupdates != Some(false), inf > 0) {
        (true, true) => format!(
            "{} and {} are waiting",
            counted(sys, "system update", "system updates"),
            counted(inf, "Infynitae change", "Infynitae changes")
        ),
        (true, false) => format!(
            "{} {} waiting",
            counted(sys, "system update", "system updates"),
            if sys == 1 { "is" } else { "are" }
        ),
        (false, true) => format!(
            "{} {} waiting",
            counted(inf, "Infynitae change", "Infynitae changes"),
            if inf == 1 { "is" } else { "are" }
        ),
        (false, false) => String::new(),
    };
    match (u.checkupdates, waiting.is_empty()) {
        (Some(false), true) => "Install pacman-contrib to see system updates".into(),
        (Some(false), false) => format!("{waiting}; install pacman-contrib to see system updates"),
        (_, false) => waiting,
        _ if u.system == Some(0) && u.infynitae == Some(0) => "Up to date".into(),
        _ => String::new(),
    }
}

/// The settings-changes log's last line ("time<TAB>KEY<TAB>old value"), as (key, old).
fn last_change(log: &str) -> Option<(String, String)> {
    let line = log.lines().rev().find(|l| !l.trim().is_empty())?;
    let mut parts = line.trim_end_matches('\r').splitn(3, '\t');
    parts.next()?.parse::<u64>().ok()?;
    let (key, old) = (parts.next()?, parts.next()?);
    let valid = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then(|| (key.to_string(), old.to_string()))
}

/// The undo button's words: "Undo WALLPAPER (back to unset)".
pub fn undo_words(key: &str, old: &str) -> String {
    let old = match old {
        "-" => "unset",
        "" => "empty",
        s => s,
    };
    format!("Undo {key} (back to {old})")
}

/// Reads the latest logged Settings change directly from `settings-changes`.
pub fn read_last_change(home: &Path) -> Option<(String, String)> {
    std::fs::read_to_string(changes_file(home))
        .ok()
        .and_then(|t| last_change(&t))
}

/// Puts the key back, reloads its desktop part when it needs one, and drops the log's last line,
/// only while that line is still the change the button shows: undoing an older change would lose
/// the record of a newer one.
pub fn undo_command(key: &str, old: &str) -> String {
    let script = r#"sh "$_d/live/settings.sh""#;
    let restore = match (key, old) {
        ("FACE", "-") => r#"rm -f "$HOME/.face""#.to_string(),
        ("FACE", _) => {
            r#"[ -e "$HOME/.face.bak" ] && mv -f "$HOME/.face.bak" "$HOME/.face""#.into()
        }
        (_, "-") => format!("{script} unset {} >/dev/null 2>&1", sq(key)),
        _ => format!("{script} set {} {} >/dev/null 2>&1", sq(key), sq(old)),
    };
    let reload = pages::rows()
        .find(|r| r.key == key)
        .and_then(|r| match r.after {
            After::Reload(part) => Some(format!(
                r#" && sh "$_d/live/infynitae-reload" {part} >/dev/null 2>&1"#
            )),
            _ => None,
        })
        .unwrap_or_default();
    let (k, o) = (sq(key), sq(old));
    format!(
        r#"{RESOLVE_CHECKOUT_SH}; p="${{XDG_STATE_HOME:-$HOME/.local/state}}/infynitae/settings-changes"; if [ "$(tail -n 1 "$p" | cut -f 2-)" = "$(printf '%s\t%s' {k} {o})" ] && {restore}; then t="$p.tmp.$$"; (sed '$d' "$p" > "$t" && mv "$t" "$p" || rm -f "$t"){reload}; else exit 1; fi"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_and_the_zone_link_give_the_names() {
        let os = "NAME=\"CachyOS Linux\"\nPRETTY_NAME=\"CachyOS\"\nID=cachyos\n";
        assert_eq!(pretty_name(os).as_deref(), Some("CachyOS"));
        assert_eq!(pretty_name("NAME=x\n"), None);
        let zone = zone_of(Path::new("/usr/share/zoneinfo/Europe/Prague"));
        assert_eq!(zone.as_deref(), Some("Europe/Prague"));
    }

    #[test]
    fn updates_say_what_waits_or_up_to_date() {
        let u = |t: &str| updates_words(&parse_updates(t));
        assert_eq!(u(""), "");
        assert_eq!(
            u("system=0\ninfynitae=0\ncheckupdates=present\n"),
            "Up to date"
        );
        assert_eq!(
            u("system=12\ninfynitae=1\ncheckupdates=present\n"),
            "12 system updates and 1 Infynitae change are waiting"
        );
        assert_eq!(u("system=1\ninfynitae=0\n"), "1 system update is waiting");
        assert_eq!(
            u("system=\ninfynitae=0\ncheckupdates=missing\n"),
            "Install pacman-contrib to see system updates"
        );
        assert_eq!(
            u("system=\ninfynitae=3\ncheckupdates=missing\n"),
            "3 Infynitae changes are waiting; install pacman-contrib to see system updates"
        );
    }

    #[test]
    fn the_last_logged_change_is_the_one_undone() {
        let log = "1764160000\tDARK\ttrue\n1764160100\tWALLPAPER\t-\n\n";
        let last = last_change(log).unwrap();
        assert_eq!(last, ("WALLPAPER".to_string(), "-".to_string()));
        assert_eq!(
            undo_words(&last.0, &last.1),
            "Undo WALLPAPER (back to unset)"
        );
        assert_eq!(last_change("1764160100\tbad key\tx\n"), None);
        let cmd = undo_command("DARK", "true");
        assert!(cmd.contains("settings.sh\" set 'DARK' 'true'"), "{cmd}");
        assert!(undo_command("DARK", "-").contains("settings.sh\" unset 'DARK'"));
        assert!(
            cmd.contains(".config/infynitae/checkout"),
            "undo must resolve the recorded checkout path: {cmd}"
        );
        let reload_cmd = undo_command("LOCK_WHEN_AWAY", "true");
        assert!(
            reload_cmd.contains("infynitae-reload\" sleep-lock"),
            "undoing a reload key must reload its part: {reload_cmd}"
        );
    }
}
