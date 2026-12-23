//! External app launch helpers for standalone file manager mode: opening regular files via
//! `xdg-open` / `infynitae-open-with` / `infynitae-winapp`, resolving `TERMINAL` matching
//! `live/launch.sh`, and formatting/parsing Wayland file clipboard payloads (`text/uri-list` and
//! `x-special/gnome-copied-files`).

use crate::places::file_uri_to_path;
use crate::portal::protocol::path_to_file_uri;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

const TERMINAL_FALLBACKS: &[&str] = &[
    "kitty",
    "alacritty",
    "foot",
    "wezterm",
    "ghostty",
    "konsole",
    "xfce4-terminal",
    "gnome-terminal",
    "urxvt",
    "xterm",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchCmd {
    pub program: PathBuf,
    pub args: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardMode {
    Copy,
    Cut,
}

/// Checks if `path` has a Windows executable/installer suffix handled by `infynitae-winapp`.
pub fn is_windows_executable(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("msi"))
}

/// Resolves the ordered launch plan for opening a regular file:
/// 1. `xdg-open <path>` (in Infynitae, `live/xdg-open` runs `gio open` which routes `.exe` via
///    `infynitae-winapp.desktop` and falls back to `infynitae-open-with`)
/// 2. `gio open <path>` (if `xdg-open` is absent)
/// 3. For `.exe`/`.msi`, `infynitae-winapp run <path>` if installed
/// 4. `infynitae-open-with <path>` if installed
pub fn resolve_open_plan(path: &Path, search_dirs: &[PathBuf]) -> Vec<LaunchCmd> {
    let target = path.to_string_lossy().into_owned();
    let mut plan = Vec::new();

    if let Some(xdg) = find_executable("xdg-open", search_dirs) {
        plan.push(LaunchCmd {
            program: xdg,
            args: vec![target.clone()],
        });
    } else if let Some(gio) = find_executable("gio", search_dirs) {
        plan.push(LaunchCmd {
            program: gio,
            args: vec!["open".to_string(), target.clone()],
        });
    }

    if is_windows_executable(path) {
        if let Some(winapp) = find_executable("infynitae-winapp", search_dirs) {
            plan.push(LaunchCmd {
                program: winapp,
                args: vec!["run".to_string(), target.clone()],
            });
        }
    }

    if let Some(open_with) = find_executable("infynitae-open-with", search_dirs) {
        plan.push(LaunchCmd {
            program: open_with,
            args: vec![target],
        });
    }

    plan
}

/// Resolves `Open with...` command (`infynitae-open-with`, falling back to `xdg-open`).
pub fn resolve_open_with_cmd(path: &Path, search_dirs: &[PathBuf]) -> Option<LaunchCmd> {
    let target = path.to_string_lossy().into_owned();
    if let Some(open_with) = find_executable("infynitae-open-with", search_dirs) {
        return Some(LaunchCmd {
            program: open_with,
            args: vec![target],
        });
    }
    find_executable("xdg-open", search_dirs).map(|xdg| LaunchCmd {
        program: xdg,
        args: vec![target],
    })
}

/// Resolves the terminal command for "Open terminal here", matching `live/launch.sh:34-46`:
/// `TERMINAL` from `~/.config/infynitae/config` (if not empty / `auto`), then `$TERMINAL` env var,
/// then the first installed terminal in `TERMINAL_FALLBACKS`.
pub fn resolve_terminal_cmd(
    config_text: Option<&str>,
    env_terminal: Option<&str>,
    search_dirs: &[PathBuf],
) -> Option<LaunchCmd> {
    let configured = config_text.and_then(parse_config_terminal).or_else(|| {
        env_terminal
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "auto")
            .map(str::to_string)
    });

    if let Some(cmd_str) = configured {
        let mut parts = cmd_str.split_whitespace();
        if let Some(prog) = parts.next() {
            let args: Vec<String> = parts.map(str::to_string).collect();
            let resolved = if prog.contains('/') {
                let p = PathBuf::from(prog);
                is_executable_file(&p).then_some(p)
            } else {
                find_executable(prog, search_dirs)
            };
            if let Some(program) = resolved {
                return Some(LaunchCmd { program, args });
            }
        }
    }

    for &term in TERMINAL_FALLBACKS {
        if let Some(program) = find_executable(term, search_dirs) {
            return Some(LaunchCmd {
                program,
                args: Vec::new(),
            });
        }
    }
    None
}

pub fn parse_config_terminal(text: &str) -> Option<String> {
    let mut found = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("TERMINAL=") {
            let v = strip_quotes(rest.trim());
            if !v.is_empty() && v != "auto" {
                found = Some(v.to_string());
            } else {
                found = None;
            }
        }
    }
    found
}

fn strip_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

pub fn system_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = env::var_os("HOME").filter(|s| !s.is_empty()) {
        let h = PathBuf::from(home);
        dirs.push(h.join(".local/bin"));
        // Also check the recorded Infynitae checkout's live/ folder for helper scripts.
        if let Ok(checkout) = fs::read_to_string(h.join(".config/infynitae/checkout")) {
            let trimmed = checkout.trim();
            if !trimmed.is_empty() {
                dirs.push(PathBuf::from(trimmed).join("live"));
            }
        }
    }
    if let Some(path_var) = env::var_os("PATH") {
        for p in env::split_paths(&path_var) {
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    dirs
}

pub(crate) fn find_executable(name: &str, search_dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in search_dirs {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
}

fn load_infynitae_config() -> Option<String> {
    let cfg = env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })?;
    fs::read_to_string(cfg.join("infynitae/config")).ok()
}

/// Spawns the opener for a regular file on a detached thread so the Wayland UI never blocks.
pub fn spawn_open_file(path: PathBuf) -> Result<(), String> {
    let dirs = system_search_dirs();
    let plan = resolve_open_plan(&path, &dirs);
    if plan.is_empty() {
        return Err("No file opener found (xdg-open, gio, or infynitae-open-with)".to_string());
    }
    thread::spawn(move || {
        for (i, cmd) in plan.iter().enumerate() {
            let mut proc = Command::new(&cmd.program);
            proc.args(&cmd.args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if i + 1 < plan.len() {
                // Fall through only when the opener itself failed to spawn or reported no
                // handler / missing binary (xdg-open exit 3/4, shell 126/127) — not when a
                // real app ran and exited non-zero.
                if let Ok(status) = proc.status() {
                    if status.success() || !matches!(status.code(), Some(3 | 4 | 126 | 127)) {
                        return;
                    }
                }
            } else if let Ok(mut child) = proc.spawn() {
                let _ = child.wait();
            }
        }
    });
    Ok(())
}

/// Spawns `infynitae-open-with` (or `xdg-open` fallback) for a file.
pub fn spawn_open_with(path: PathBuf) -> Result<(), String> {
    let dirs = system_search_dirs();
    let Some(cmd) = resolve_open_with_cmd(&path, &dirs) else {
        return Err("infynitae-open-with not found".to_string());
    };
    let mut child = Command::new(&cmd.program)
        .args(&cmd.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Cannot run {}: {e}", cmd.program.display()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Spawns the configured or detected terminal emulator with working directory `dir`.
pub fn spawn_terminal_in(dir: &Path) -> Result<(), String> {
    let dirs = system_search_dirs();
    let cfg = load_infynitae_config();
    let env_term = env::var("TERMINAL").ok();
    let Some(cmd) = resolve_terminal_cmd(cfg.as_deref(), env_term.as_deref(), &dirs) else {
        return Err(
            "No terminal emulator found (set TERMINAL in ~/.config/infynitae/config)".to_string(),
        );
    };
    let mut child = Command::new(&cmd.program)
        .args(&cmd.args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Cannot start {}: {e}", cmd.program.display()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/* ---- Wayland clipboard file URI encoding & parsing ---- */

pub fn encode_gnome_copied_files(mode: ClipboardMode, paths: &[PathBuf]) -> String {
    let mut out = String::from(match mode {
        ClipboardMode::Copy => "copy",
        ClipboardMode::Cut => "cut",
    });
    for p in paths {
        out.push('\n');
        out.push_str(&path_to_file_uri(p));
    }
    out
}

pub fn encode_uri_list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for p in paths {
        out.push_str(&path_to_file_uri(p));
        out.push_str("\r\n");
    }
    out
}

pub fn encode_plain_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parses `x-special/gnome-copied-files` payload into `(mode, paths)`.
pub fn parse_gnome_copied_files(text: &str) -> Option<(ClipboardMode, Vec<PathBuf>)> {
    let mut lines = text.lines();
    let first = lines.next()?.trim();
    let mode = match first {
        "copy" => ClipboardMode::Copy,
        "cut" => ClipboardMode::Cut,
        _ => return None,
    };
    let mut paths = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(p) = file_uri_to_path(trimmed) {
            paths.push(p);
        }
    }
    if paths.is_empty() {
        None
    } else {
        Some((mode, paths))
    }
}

/// Parses RFC 2483 `text/uri-list` (`\r\n` or `\n`, `#` comments ignored, `file://` URIs only).
pub fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(p) = file_uri_to_path(trimmed) {
            paths.push(p);
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_ID: AtomicUsize = AtomicUsize::new(1);

    struct TestBinDir(PathBuf);

    impl TestBinDir {
        fn new(label: &str) -> Self {
            let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "infynitae-files-launch-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn add_exec(&self, name: &str) -> PathBuf {
            let p = self.0.join(name);
            fs::write(&p, b"#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            p
        }
    }

    impl Drop for TestBinDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn open_plan_orders_xdg_open_winapp_and_open_with() {
        let bins = TestBinDir::new("open-plan");
        let xdg = bins.add_exec("xdg-open");
        let winapp = bins.add_exec("infynitae-winapp");
        let open_with = bins.add_exec("infynitae-open-with");
        let dirs = vec![bins.0.clone()];

        let plan_txt = resolve_open_plan(Path::new("/tmp/notes.txt"), &dirs);
        assert_eq!(plan_txt.len(), 2);
        assert_eq!(plan_txt[0].program, xdg);
        assert_eq!(plan_txt[1].program, open_with);

        let plan_exe = resolve_open_plan(Path::new("/tmp/setup.EXE"), &dirs);
        assert_eq!(plan_exe.len(), 3);
        assert_eq!(plan_exe[0].program, xdg);
        assert_eq!(plan_exe[1].program, winapp);
        assert_eq!(plan_exe[1].args, vec!["run", "/tmp/setup.EXE"]);
        assert_eq!(plan_exe[2].program, open_with);
    }

    #[test]
    fn terminal_resolution_respects_config_env_and_fallback_order() {
        let bins = TestBinDir::new("term");
        let foot = bins.add_exec("foot");
        let kitty = bins.add_exec("kitty");
        let dirs = vec![bins.0.clone()];

        // Config TERMINAL wins over fallback order.
        let cfg = "TERMINAL=\"foot\"\n";
        let cmd = resolve_terminal_cmd(Some(cfg), None, &dirs).unwrap();
        assert_eq!(cmd.program, foot);

        // "auto" falls through to env var or priority list (kitty before foot).
        let cmd_auto = resolve_terminal_cmd(Some("TERMINAL=\"auto\"\n"), None, &dirs).unwrap();
        assert_eq!(cmd_auto.program, kitty);

        let cmd_env = resolve_terminal_cmd(None, Some("foot --title Files"), &dirs).unwrap();
        assert_eq!(cmd_env.program, foot);
        assert_eq!(cmd_env.args, vec!["--title", "Files"]);
    }

    #[test]
    fn clipboard_uri_list_and_gnome_copied_files_roundtrip() {
        let paths = vec![
            PathBuf::from("/tmp/my doc.txt"),
            PathBuf::from("/tmp/a #1.png"),
        ];
        let gnome = encode_gnome_copied_files(ClipboardMode::Cut, &paths);
        let (mode, parsed) = parse_gnome_copied_files(&gnome).unwrap();
        assert_eq!(mode, ClipboardMode::Cut);
        assert_eq!(parsed, paths);

        let uris = format!(
            "# comment\r\n{}https://example.com\r\n",
            encode_uri_list(&paths)
        );
        assert_eq!(parse_uri_list(&uris), paths);
    }
}
