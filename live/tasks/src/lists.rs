//! The Startup and Services lists. Read when their tab is opened and after a change, never on
//! the one-second tick: systemd is asked through `systemctl` and `systemd-analyze`.

use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What a startup entry is, and so how it is turned on and off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// an XDG autostart file, by its name; `path` is the one that counts (the user's hides the
    /// system's)
    Autostart { file: String, path: PathBuf },
    /// `~/.config/infynitae/autostart.sh`: live/session.sh runs it when it is executable
    Script(PathBuf),
    /// a user unit enabled in systemd
    Unit(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct StartItem {
    pub name: String,
    pub source: Source,
    pub on: bool,
    /// seconds it took to start this boot, where systemd measured it
    pub delay: Option<f32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Startup {
    pub items: Vec<StartItem>,
    /// seconds the user manager took to start this boot
    pub login: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub unit: String,
    pub name: String,
    pub system: bool,
    /// systemd's ActiveState: active, inactive, failed, activating…
    pub active: String,
    pub sub: String,
    /// its cgroup under /sys/fs/cgroup, where its memory is read
    pub cgroup: Option<String>,
}

impl Service {
    pub fn failed(&self) -> bool {
        self.active == "failed"
    }

    pub fn running(&self) -> bool {
        matches!(self.active.as_str(), "active" | "reloading" | "activating")
    }
}

/// The `[Desktop Entry]` of an autostart file as the session reads it (live/xdg-autostart):
/// its name and whether it starts. None for one this desktop never starts.
pub fn parse_autostart(text: &str, desktop: &str) -> Option<(Option<String>, bool)> {
    let mut keys: HashMap<&str, &str> = HashMap::new();
    let mut in_entry = false;
    for line in text.lines() {
        if line.starts_with('[') {
            in_entry = line.trim_end() == "[Desktop Entry]";
        } else if in_entry {
            if let Some((k, v)) = line.split_once('=') {
                keys.entry(k).or_insert(v);
            }
        }
    }
    let shown = |list: &str| {
        list.split(';')
            .any(|d| !d.is_empty() && d.eq_ignore_ascii_case(desktop))
    };
    if keys.get("Type").is_some_and(|t| *t != "Application")
        || keys.get("OnlyShowIn").is_some_and(|l| !shown(l))
        || keys.get("NotShowIn").is_some_and(|l| shown(l))
    {
        return None;
    }
    let is = |k: &str, v: &str| keys.get(k).is_some_and(|x| x.eq_ignore_ascii_case(v));
    let on = !is("Hidden", "true") && !is("X-GNOME-Autostart-enabled", "false");
    Some((keys.get("Name").map(|n| n.to_string()), on))
}

/// The text of an autostart file turned on or off: `Hidden=true` is how the XDG spec turns an
/// entry off, and the other lines stay as they are.
pub fn set_autostart(text: &str, on: bool) -> String {
    let mut out = String::new();
    let mut in_entry = false;
    for line in text.lines() {
        if line.starts_with('[') {
            in_entry = line.trim_end() == "[Desktop Entry]";
            out.push_str(line);
            out.push('\n');
            if in_entry && !on {
                out.push_str("Hidden=true\n");
            }
            continue;
        }
        if in_entry
            && (line.starts_with("Hidden=") || line.starts_with("X-GNOME-Autostart-enabled="))
        {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// The autostart entries of `dirs`, the user's folder first: a file there hides the system's
/// file of the same name.
pub fn autostart_items(dirs: &[PathBuf], desktop: &str) -> Vec<StartItem> {
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for path in entries.flatten().map(|e| e.path()) {
            if path.extension().is_none_or(|e| e != "desktop") {
                continue;
            }
            let Some(file) = path.file_name().and_then(|f| f.to_str()) else {
                continue;
            };
            let file = file.to_string();
            if !seen.insert(file.clone()) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Some((name, on)) = parse_autostart(&text, desktop) else {
                continue;
            };
            let name = name.unwrap_or_else(|| file.trim_end_matches(".desktop").to_string());
            items.push(StartItem {
                name,
                source: Source::Autostart { file, path },
                on,
                delay: None,
            });
        }
    }
    items
}

/// The unit names of `systemctl list-unit-files --output=json`.
pub fn parse_unit_files(json: &str) -> Result<Vec<String>, String> {
    let v: Vec<Value> = serde_json::from_str(json).map_err(|e| e.to_string())?;
    Ok(v.iter()
        .filter_map(|u| u.get("unit_file")?.as_str().map(str::to_string))
        .collect())
}

/// The services of `systemctl list-units --output=json`. Units systemd only knows by a name
/// another unit mentions (not found, masked) are left out.
pub fn parse_units(json: &str, system: bool) -> Result<Vec<Service>, String> {
    let v: Vec<Value> = serde_json::from_str(json).map_err(|e| e.to_string())?;
    Ok(v.iter()
        .filter_map(|u| {
            let s = |k: &str| u.get(k).and_then(Value::as_str);
            if s("load")? != "loaded" {
                return None;
            }
            let unit = s("unit")?.to_string();
            let name = s("description")
                .filter(|d| !d.is_empty())
                .unwrap_or(&unit)
                .to_string();
            Some(Service {
                name,
                system,
                active: s("active")?.to_string(),
                sub: s("sub")?.to_string(),
                cgroup: None,
                unit,
            })
        })
        .collect())
}

/// `Id` to `ControlGroup` from `systemctl show -p Id -p ControlGroup`, one block a unit.
pub fn parse_cgroups(text: &str) -> HashMap<String, String> {
    text.split("\n\n")
        .filter_map(|block| {
            let get = |k: &str| block.lines().find_map(|l| l.strip_prefix(k));
            let group = get("ControlGroup=").filter(|g| !g.is_empty())?;
            Some((get("Id=")?.to_string(), group.to_string()))
        })
        .collect()
}

/// Failed ones first, then the user's units, then the system's; in each, running ones first.
pub fn sort_services(v: &mut [Service]) {
    v.sort_by_cached_key(|s| (!s.failed(), s.system, !s.running(), s.name.to_lowercase()));
}

/// A systemd time span ("1min 2.500s", "627ms") in seconds.
pub fn parse_span(text: &str) -> Option<f32> {
    let mut total = 0.0;
    let mut any = false;
    for part in text.split_whitespace() {
        let at = part.find(|c: char| c.is_ascii_alphabetic())?;
        let n: f32 = part[..at].parse().ok()?;
        total += n * match &part[at..] {
            "us" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "min" => 60.0,
            "h" => 3600.0,
            _ => return None,
        };
        any = true;
    }
    any.then_some(total)
}

/// Unit to seconds from `systemd-analyze blame`.
pub fn parse_blame(text: &str) -> HashMap<String, f32> {
    text.lines()
        .filter_map(|l| {
            let (span, unit) = l.trim().rsplit_once(' ')?;
            Some((unit.to_string(), parse_span(span)?))
        })
        .collect()
}

/// The total of `systemd-analyze --user time` ("Startup finished in 6.1s (userspace)").
pub fn parse_startup_time(text: &str) -> Option<f32> {
    let line = text
        .lines()
        .find(|l| l.starts_with("Startup finished in "))?;
    let rest = &line["Startup finished in ".len()..];
    // several parts are summed after "="
    let total = match rest.split_once('=') {
        Some((_, t)) => t.trim(),
        None => rest.split('(').next()?.trim(),
    };
    parse_span(total.trim_end_matches('.'))
}

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Could not run {program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let said = String::from_utf8_lossy(&out.stderr);
        Err(format!(
            "{program} failed: {}",
            said.lines().next().unwrap_or("no message")
        ))
    }
}

/// `$XDG_CONFIG_HOME`, else `~/.config`.
pub fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".config")))
}

fn autostart_dirs(config: &Path) -> Vec<PathBuf> {
    let system = std::env::var("XDG_CONFIG_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/etc/xdg".to_string());
    std::iter::once(config.to_path_buf())
        .chain(
            system
                .split(':')
                .filter(|d| !d.is_empty())
                .map(PathBuf::from),
        )
        .map(|d| d.join("autostart"))
        .collect()
}

pub fn read_startup() -> Result<Startup, String> {
    let config = config_home().ok_or("Neither XDG_CONFIG_HOME nor HOME is set")?;
    let mut items = autostart_items(&autostart_dirs(&config), "infynitae");
    let script = config.join("infynitae/autostart.sh");
    if let Ok(meta) = std::fs::metadata(&script) {
        use std::os::unix::fs::PermissionsExt;
        items.push(StartItem {
            name: "autostart.sh".to_string(),
            on: meta.permissions().mode() & 0o111 != 0,
            source: Source::Script(script),
            delay: None,
        });
    }
    let units = parse_unit_files(&run(
        "systemctl",
        &[
            "--user",
            "list-unit-files",
            "--type=service",
            "--state=enabled",
            "--output=json",
            "--no-pager",
        ],
    )?)?;
    // no delays where systemd has not finished starting: the list is still right without them
    let blame = run("systemd-analyze", &["--user", "blame", "--no-pager"])
        .map(|t| parse_blame(&t))
        .unwrap_or_default();
    let mut off = read_off(&off_file()?)?;
    // one enabled again elsewhere is simply on
    off.retain(|u| !units.contains(u));
    let units = units
        .into_iter()
        .map(|u| (u, true))
        .chain(off.into_iter().map(|u| (u, false)));
    items.extend(units.map(|(unit, on)| StartItem {
        name: unit.trim_end_matches(".service").to_string(),
        delay: blame.get(&unit).copied(),
        on,
        source: Source::Unit(unit),
    }));
    items.sort_by(|a, b| {
        b.delay
            .unwrap_or(-1.0)
            .total_cmp(&a.delay.unwrap_or(-1.0))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let login = run("systemd-analyze", &["--user", "time"])
        .ok()
        .and_then(|t| parse_startup_time(&t));
    Ok(Startup { items, login })
}

/// Where Tasks keeps what it remembers.
pub fn state_dir() -> Result<PathBuf, String> {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/state")))
        .map(|d| d.join("infynitae/tasks"))
        .ok_or_else(|| "Neither XDG_STATE_HOME nor HOME is set".to_string())
}

/// The user units turned off here. systemd lists a disabled unit among all the ones never
/// enabled, so without this file one turned off could not be found to turn it on again.
fn off_file() -> Result<PathBuf, String> {
    Ok(state_dir()?.join("turned-off"))
}

pub fn read_off(file: &Path) -> Result<Vec<String>, String> {
    match std::fs::read_to_string(file) {
        Ok(t) => Ok(t.lines().map(str::to_string).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("Could not read {}: {e}", file.display())),
    }
}

pub fn remember_off(file: &Path, unit: &str, off: bool) -> Result<(), String> {
    let mut units = read_off(file)?;
    units.retain(|u| u != unit);
    if off {
        units.push(unit.to_string());
    }
    let text: String = units.iter().map(|u| format!("{u}\n")).collect();
    let fail = |e| format!("Could not write {}: {e}", file.display());
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    std::fs::write(file, text).map_err(fail)
}

/// Turns a startup entry on or off.
pub fn set_startup(source: &Source, on: bool) -> Result<(), String> {
    match source {
        Source::Autostart { file, path } => {
            let config = config_home().ok_or("Neither XDG_CONFIG_HOME nor HOME is set")?;
            let dirs = autostart_dirs(&config);
            let system_dirs = dirs.get(1..).unwrap_or(&[]);
            write_autostart_with_system(&config.join("autostart"), system_dirs, file, path, on)
        }
        Source::Script(path) => {
            use std::os::unix::fs::PermissionsExt;
            let fail = |e| format!("Could not change {}: {e}", path.display());
            let mut perm = std::fs::metadata(path).map_err(fail)?.permissions();
            let mode = perm.mode();
            perm.set_mode(if on { mode | 0o100 } else { mode & !0o111 });
            std::fs::set_permissions(path, perm).map_err(fail)
        }
        Source::Unit(unit) => {
            let verb = if on { "enable" } else { "disable" };
            run("systemctl", &["--user", verb, unit])?;
            remember_off(&off_file()?, unit, !on)
        }
    }
}

/// Whether `[Desktop Entry]` has an `Exec=` line.
fn has_exec(text: &str) -> bool {
    let mut in_entry = false;
    for line in text.lines() {
        if line.starts_with('[') {
            in_entry = line.trim_end() == "[Desktop Entry]";
        } else if in_entry
            && line
                .strip_prefix("Exec=")
                .is_some_and(|v| !v.trim().is_empty())
        {
            return true;
        }
    }
    false
}

/// Writes the user's copy of an autostart file, turned on or off. The system's file is never
/// touched. When re-enabling a `Hidden=true` override stub that has no `Exec=` line and shadows a
/// system autostart file, removes the user stub so the system entry takes effect again.
#[cfg(test)]
pub fn write_autostart(user_dir: &Path, file: &str, from: &Path, on: bool) -> Result<(), String> {
    write_autostart_with_system(
        user_dir,
        &[PathBuf::from("/etc/xdg/autostart")],
        file,
        from,
        on,
    )
}

pub fn write_autostart_with_system(
    user_dir: &Path,
    system_dirs: &[PathBuf],
    file: &str,
    from: &Path,
    on: bool,
) -> Result<(), String> {
    let to = user_dir.join(file);
    let fail = |e: std::io::Error| format!("Could not write {}: {e}", to.display());
    let text = std::fs::read_to_string(from).map_err(fail)?;
    if on && from == to && !has_exec(&text) && system_dirs.iter().any(|d| d.join(file).is_file()) {
        return std::fs::remove_file(&to).map_err(fail);
    }
    std::fs::create_dir_all(user_dir).map_err(fail)?;
    let tmp = user_dir.join(format!(".{file}.tmp"));
    std::fs::write(&tmp, set_autostart(&text, on)).map_err(fail)?;
    std::fs::rename(&tmp, &to).map_err(fail)
}

fn units_of(system: bool) -> Result<Vec<Service>, String> {
    let scope = if system { "--system" } else { "--user" };
    let mut units = parse_units(
        &run(
            "systemctl",
            &[
                scope,
                "list-units",
                "--type=service",
                "--all",
                "--output=json",
                "--no-pager",
            ],
        )?,
        system,
    )?;
    let running: Vec<&str> = units
        .iter()
        .filter(|u| u.running())
        .map(|u| u.unit.as_str())
        .collect();
    // `show` with no unit would describe systemd itself
    if !running.is_empty() {
        let mut args = vec![scope, "show", "-p", "Id", "-p", "ControlGroup", "--"];
        args.extend(running);
        let groups = parse_cgroups(&run("systemctl", &args)?);
        for u in &mut units {
            u.cgroup = groups.get(&u.unit).cloned();
        }
    }
    Ok(units)
}

pub fn read_services() -> Result<Vec<Service>, String> {
    let mut v = units_of(false)?;
    v.extend(units_of(true)?);
    sort_services(&mut v);
    Ok(v)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Start,
    Stop,
    Restart,
}

impl Verb {
    pub fn word(self) -> &'static str {
        match self {
            Verb::Start => "Start",
            Verb::Stop => "Stop",
            Verb::Restart => "Restart",
        }
    }
}

/// Starts, stops or restarts a unit. For a system unit systemctl asks the session's polkit
/// agent for the password.
pub fn change_service(unit: &str, system: bool, verb: Verb) -> Result<(), String> {
    let scope = if system { "--system" } else { "--user" };
    let verb = verb.word().to_ascii_lowercase();
    run("systemctl", &[scope, &verb, "--", unit]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_lists_what_the_session_starts_and_turns_it_off_in_a_user_copy() {
        let dir =
            std::env::temp_dir().join(format!("infynitae_tasks_start_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (user, sys) = (dir.join("user"), dir.join("sys"));
        std::fs::create_dir_all(&sys).unwrap();
        let entry = "[Desktop Entry]\nType=Application\nName=Discord\nExec=discord\n";
        std::fs::write(sys.join("discord.desktop"), entry).unwrap();
        std::fs::write(
            sys.join("kde.desktop"),
            "[Desktop Entry]\nName=K\nOnlyShowIn=KDE;\n",
        )
        .unwrap();
        let dirs = [user.clone(), sys.clone()];
        let items = autostart_items(&dirs, "infynitae");
        assert_eq!(items.len(), 1);
        assert!(items[0].on && items[0].name == "Discord");

        write_autostart(
            &user,
            "discord.desktop",
            &sys.join("discord.desktop"),
            false,
        )
        .unwrap();
        let off = autostart_items(&dirs, "infynitae");
        assert!(!off[0].on);
        assert_eq!(
            std::fs::read_to_string(sys.join("discord.desktop")).unwrap(),
            entry
        );
        let copy = user.join("discord.desktop");
        write_autostart(&user, "discord.desktop", &copy, true).unwrap();
        assert!(autostart_items(&dirs, "infynitae")[0].on);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), entry);

        // Re-enabling a Hidden=true override stub without Exec= removes the user stub so the
        // system entry takes effect again.
        std::fs::write(&copy, "[Desktop Entry]\nHidden=true\n").unwrap();
        write_autostart_with_system(
            &user,
            std::slice::from_ref(&sys),
            "discord.desktop",
            &copy,
            true,
        )
        .unwrap();
        assert!(!copy.exists(), "stub override should be removed");
        assert!(autostart_items(&dirs, "infynitae")[0].on);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_units_and_puts_failed_ones_first_then_the_users() {
        let user = r#"[{"unit":"b.service","load":"loaded","active":"active","sub":"running","description":"Replay"},
            {"unit":"gone.service","load":"not-found","active":"inactive","sub":"dead","description":"x"}]"#;
        let system = r#"[{"unit":"a.service","load":"loaded","active":"active","sub":"running","description":"Bluetooth"},
            {"unit":"c.service","load":"loaded","active":"failed","sub":"failed","description":"Song check"}]"#;
        let mut v = parse_units(user, false).unwrap();
        v.extend(parse_units(system, true).unwrap());
        sort_services(&mut v);
        let names: Vec<&str> = v.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Song check", "Replay", "Bluetooth"]);
        assert!(parse_units("no", false).is_err());
        assert_eq!(
            parse_unit_files(r#"[{"unit_file":"a.service","state":"enabled"}]"#).unwrap(),
            ["a.service"]
        );
        let groups = parse_cgroups(
            "Id=a.service\nControlGroup=/x/a.service\n\nControlGroup=\nId=b.service\n",
        );
        assert_eq!(groups.len(), 1);
        assert_eq!(groups["a.service"], "/x/a.service");
    }

    #[test]
    fn a_service_turned_off_here_stays_listed() {
        let dir = std::env::temp_dir().join(format!("infynitae_tasks_off_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("turned-off");
        assert!(read_off(&file).unwrap().is_empty());
        remember_off(&file, "a.service", true).unwrap();
        remember_off(&file, "b.service", true).unwrap();
        remember_off(&file, "a.service", true).unwrap();
        assert_eq!(read_off(&file).unwrap(), ["b.service", "a.service"]);
        remember_off(&file, "b.service", false).unwrap();
        assert_eq!(read_off(&file).unwrap(), ["a.service"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_systemd_analyze_times() {
        let blame = parse_blame("1min 2.500s slow.service\n 627ms check.service\n");
        assert_eq!(blame["slow.service"], 62.5);
        assert!((blame["check.service"] - 0.627).abs() < 1e-6);
        assert_eq!(
            parse_startup_time(
                "Startup finished in 2.300s (userspace) \ngraphical.target reached\n"
            ),
            Some(2.3)
        );
        assert_eq!(
            parse_startup_time("Startup finished in 1s (kernel) + 2s (userspace) = 3s \n"),
            Some(3.0)
        );
        assert_eq!(parse_span("soon"), None);
    }
}
