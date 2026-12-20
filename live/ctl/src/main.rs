//! `infynitae-ctl`: fast, zero-dependency desktop control, config validator, and health doctor
//! for Infynitae (`doctor`, `sync`, `reload`).

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Parses `KEY=VALUE` lines from an Infynitae shell config file without executing shell code.
fn parse_config(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let val = v.trim();
        let unquoted = if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
            || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
        {
            &val[1..val.len() - 1]
        } else {
            val.split('#').next().unwrap_or(val).trim()
        };
        map.insert(key.to_string(), unquoted.to_string());
    }
    map
}

/// Clamps a `SURFACE_OPACITY` string into `0.30..=1.00`, defaulting to `0.90`.
fn parse_opacity(raw: Option<&str>) -> f64 {
    raw.and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.30, 1.00))
        .unwrap_or(0.90)
}

/// Writes `content` to `path` atomically only when the existing file differs, preserving mtime
/// so watchers (like `xdg-desktop-portal` or `LookWatcher`) are not triggered unnecessarily.
fn write_if_changed(path: &Path, content: &str) -> Result<bool, String> {
    if let Ok(existing) = fs::read_to_string(path) {
        if existing == content {
            return Ok(false);
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, content).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {}: {e}", path.display())
    })?;
    Ok(true)
}

/// Checks if a `foot.ini` text contains the removed `[colors]` header (foot 1.25+ requires
/// `[colors-dark]`).
fn foot_has_deprecated_colors(text: &str) -> bool {
    text.lines().any(|l| l.trim() == "[colors]")
}

fn find_live_script(name: &str) -> Option<PathBuf> {
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(name);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    let home = home_dir()?;
    [
        home.join(".local/bin").join(name),
        home.join("infynitae/live").join(name),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

fn process_running(comm: &str) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(c) = fs::read_to_string(entry.path().join("comm")) {
            if c.trim() == comm {
                return true;
            }
        }
    }
    false
}

fn cmd_doctor() -> ExitCode {
    let Some(home) = home_dir() else {
        eprintln!("FAIL HOME is not set");
        return ExitCode::FAILURE;
    };
    let mut issues = 0u32;

    let cfg_path = home.join(".config/infynitae/config");
    let cfg = match fs::read_to_string(&cfg_path) {
        Ok(text) => {
            let map = parse_config(&text);
            let opacity = parse_opacity(map.get("SURFACE_OPACITY").map(String::as_str));
            let term = map.get("TERMINAL").map(String::as_str).unwrap_or("default");
            println!(
                "ok   config: {} ({} keys, TERMINAL={term}, SURFACE_OPACITY={opacity:.2})",
                cfg_path.display(),
                map.len()
            );
            Some(map)
        }
        Err(_) => {
            println!(
                "warn config: {} missing (using defaults)",
                cfg_path.display()
            );
            None
        }
    };

    let look_path = home.join(".cache/infynitae/look");
    match fs::read_to_string(&look_path) {
        Ok(text) => {
            let map = parse_config(&text);
            let has_opacity = map.contains_key("LOOK_SURFACE_OPACITY");
            println!(
                "ok   look cache: {} ({} tokens, opacity_token={has_opacity})",
                look_path.display(),
                map.len()
            );
        }
        Err(_) => {
            println!(
                "warn look cache: {} not generated yet (run infynitae-ctl sync)",
                look_path.display()
            );
        }
    }

    let foot_path = home.join(".config/foot/foot.ini");
    if let Ok(text) = fs::read_to_string(&foot_path) {
        if foot_has_deprecated_colors(&text) {
            println!(
                "FAIL foot: {} uses deprecated [colors] (foot 1.25+ requires [colors-dark])",
                foot_path.display()
            );
            issues += 1;
        } else {
            println!(
                "ok   foot: {} uses valid section headers",
                foot_path.display()
            );
        }
    }

    match (env::var("XDG_RUNTIME_DIR"), env::var("WAYLAND_DISPLAY")) {
        (Ok(rt), Ok(wd)) if !rt.is_empty() && !wd.is_empty() => {
            let sock = Path::new(&rt).join(&wd);
            if sock.exists() {
                println!("ok   wayland: {} is live", sock.display());
            } else {
                println!("FAIL wayland: socket {} does not exist", sock.display());
                issues += 1;
            }
        }
        _ => {
            println!("info wayland: no active WAYLAND_DISPLAY in this shell");
        }
    }

    let rustdesk = process_running("rustdesk");
    let portal = process_running("infynitae-porta") || process_running("infynitae-portal");
    println!("info session: portal_running={portal} rustdesk_running={rustdesk}");

    if let Some(map) = cfg {
        if map.get("SESSION_RESTORE").map(String::as_str) == Some("true") {
            println!("info pref: SESSION_RESTORE=true");
        }
    }

    if issues == 0 {
        println!("doctor: healthy");
        ExitCode::SUCCESS
    } else {
        println!("doctor: {issues} issue(s) found");
        ExitCode::FAILURE
    }
}

fn cmd_sync(args: &[String]) -> ExitCode {
    if let Some(home) = home_dir() {
        let foot_path = home.join(".config/foot/foot.ini");
        if let Ok(text) = fs::read_to_string(&foot_path) {
            if foot_has_deprecated_colors(&text) {
                let migrated: String = text
                    .lines()
                    .map(|l| {
                        if l.trim() == "[colors]" {
                            "[colors-dark]"
                        } else {
                            l
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n";
                if let Err(e) = write_if_changed(&foot_path, &migrated) {
                    eprintln!("[infynitae-ctl] warn: could not migrate foot.ini: {e}");
                }
            }
        }
    }
    let Some(script) = find_live_script("settings.sh") else {
        eprintln!("[infynitae-ctl] settings.sh not found");
        return ExitCode::FAILURE;
    };
    let status = Command::new("sh")
        .arg(&script)
        .arg("apply")
        .args(args)
        .status();
    match status {
        Ok(s) if s.success() => ExitCode::SUCCESS,
        Ok(s) => ExitCode::from(s.code().unwrap_or(1) as u8),
        Err(e) => {
            eprintln!("[infynitae-ctl] failed to run {}: {e}", script.display());
            ExitCode::FAILURE
        }
    }
}

fn cmd_reload(args: &[String]) -> ExitCode {
    let Some(script) = find_live_script("infynitae-reload") else {
        eprintln!("[infynitae-ctl] infynitae-reload not found");
        return ExitCode::FAILURE;
    };
    let status = Command::new("sh").arg(&script).args(args).status();
    match status {
        Ok(s) if s.success() => ExitCode::SUCCESS,
        Ok(s) => ExitCode::from(s.code().unwrap_or(1) as u8),
        Err(e) => {
            eprintln!("[infynitae-ctl] failed to run {}: {e}", script.display());
            ExitCode::FAILURE
        }
    }
}

fn usage() {
    eprintln!(
        "Usage: infynitae-ctl <command> [args]\n\
         Commands:\n\
         \x20 doctor   Check config, look cache, foot config, Wayland socket, and portal status\n\
         \x20 sync     Sync config to theme/look/terminal settings\n\
         \x20 reload   Safely reload Infynitae services without dropping active RustDesk sessions"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("doctor") => cmd_doctor(),
        Some("sync") => cmd_sync(&args[1..]),
        Some("reload") => cmd_reload(&args[1..]),
        Some("-h" | "--help" | "help") => {
            usage();
            ExitCode::SUCCESS
        }
        _ => {
            usage();
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_and_unquoted_config_lines() {
        let cfg = parse_config(
            "# comment\nTERMINAL=\"foot\"\nSURFACE_OPACITY='0.88'\nCLUSTER_SORT=app # trailing\n",
        );
        assert_eq!(cfg.get("TERMINAL").map(String::as_str), Some("foot"));
        assert_eq!(cfg.get("SURFACE_OPACITY").map(String::as_str), Some("0.88"));
        assert_eq!(cfg.get("CLUSTER_SORT").map(String::as_str), Some("app"));
    }

    #[test]
    fn clamps_surface_opacity() {
        assert!((parse_opacity(Some("0.88")) - 0.88).abs() < 1e-9);
        assert!((parse_opacity(Some("0.05")) - 0.30).abs() < 1e-9);
        assert!((parse_opacity(Some("2.0")) - 1.00).abs() < 1e-9);
        assert!((parse_opacity(Some("bad")) - 0.90).abs() < 1e-9);
    }

    #[test]
    fn detects_deprecated_foot_colors_section() {
        assert!(foot_has_deprecated_colors("[main]\n[colors]\nalpha=0.9\n"));
        assert!(!foot_has_deprecated_colors(
            "[main]\n[colors-dark]\nalpha=0.9\n"
        ));
    }

    #[test]
    fn write_if_changed_skips_identical_content() {
        let dir = env::temp_dir().join(format!("inf-ctl-test-{}", std::process::id()));
        let file = dir.join("sample.conf");
        assert!(write_if_changed(&file, "hello=1\n").unwrap());
        assert!(!write_if_changed(&file, "hello=1\n").unwrap());
        assert!(write_if_changed(&file, "hello=2\n").unwrap());
        let _ = fs::remove_dir_all(&dir);
    }
}
