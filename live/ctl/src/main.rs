//! `infynitae-ctl`: fast, zero-dependency desktop control, config validator, live status, and
//! health doctor for Infynitae (`status`, `doctor`, `check`, `sync`, `reload`).

use std::collections::{BTreeMap, BTreeSet};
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

/// Checks whether `s` has balanced single/double quotes (respecting `\` escapes outside single
/// quotes and `#` comments outside quotes).
fn quotes_balanced(line: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '\'' => in_single = true,
            '"' => in_double = true,
            '#' => break,
            _ => {}
        }
    }
    !in_single && !in_double && !escaped
}

/// Unquotes a single shell-assignment value without executing shell code.
fn unquote_value(raw: &str) -> String {
    let mut out = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in raw.trim().chars() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                out.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            } else {
                out.push(ch);
            }
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '\'' => in_single = true,
            '"' => in_double = true,
            '#' => break,
            _ => out.push(ch),
        }
    }
    out.trim().to_string()
}

fn extract_known_keys(template: &str, renames: &str) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for line in template.lines() {
        for tok in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '=')) {
            if let Some(name) = tok.strip_suffix('=') {
                if name.len() >= 2
                    && name.starts_with(|c: char| c.is_ascii_uppercase())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                {
                    keys.insert(name.to_string());
                }
            }
        }
    }
    for line in renames.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(old) = trimmed.split_whitespace().next() {
            if old.starts_with(|c: char| c.is_ascii_uppercase())
                && old
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                keys.insert(old.to_string());
            }
        }
    }
    keys
}

fn is_dynamic_family(key: &str) -> bool {
    key.starts_with("BIND_")
        || key.starts_with("EXEC_")
        || key.starts_with("PANEL_")
        || key.starts_with("OUTPUT_")
        || key.starts_with("PLACE_")
}

/// Validates an Infynitae config file in pure Rust (zero subprocess forks), matching the exact
/// rules and diagnostics of `live/config-check`.
fn check_config_text(config: &str, known: &BTreeSet<String>) -> Vec<String> {
    let mut problems = Vec::new();
    let mut order_val = String::new();
    let mut layout_val = String::new();
    let mut layout_line = 0usize;

    for (idx, raw) in config.lines().enumerate() {
        let n = idx + 1;
        let trimmed = raw.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !quotes_balanced(trimmed) {
            problems.push(format!(
                "line {n}: cannot be read (a quote left open?), skipped"
            ));
            continue;
        }
        if trimmed.starts_with("export ") {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let valid_key = !k.is_empty()
                && k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if valid_key {
                if !known.is_empty() && !is_dynamic_family(k) && !known.contains(k) {
                    problems.push(format!("line {n}: unknown setting {k}, ignored"));
                }
                if k.starts_with("ALLOW_") {
                    let val = unquote_value(v);
                    for word in val.split(|c: char| c == ',' || c.is_whitespace()) {
                        if word.is_empty() {
                            continue;
                        }
                        if word.starts_with('/') {
                            if !Path::new(word).is_file() {
                                problems.push(format!("line {n}: {k}: no file {word}, skipped"));
                            }
                        } else if word.contains('/') {
                            problems.push(format!(
                                "line {n}: {k}: \"{word}\" is a path that does not start with /, skipped"
                            ));
                        } else if !word.chars().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-')
                        }) {
                            problems.push(format!(
                                "line {n}: {k}: \"{word}\" is not an app id or a program name, skipped"
                            ));
                        }
                    }
                } else if k == "CLUSTER_SORT" {
                    let val = unquote_value(v);
                    for word in val.split(|c: char| c == ',' || c.is_whitespace()) {
                        if word.eq_ignore_ascii_case("tidy") {
                            problems.push(format!(
                                "line {n}: CLUSTER_SORT: \"tidy\" was removed (windows are sorted only by hand), ignored"
                            ));
                        }
                    }
                } else if k == "OUTPUT_ORDER" {
                    order_val = unquote_value(v);
                } else if k == "OUTPUT_LAYOUT" {
                    layout_val = unquote_value(v);
                    layout_line = n;
                }
                continue;
            }
        }
        // Non-assignment line starting with an UPPER_CASE token
        let first_tok = trimmed.split_whitespace().next().unwrap_or("");
        if !first_tok.is_empty()
            && first_tok.starts_with(|c: char| c.is_ascii_uppercase())
            && first_tok
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            let snippet: String = trimmed.chars().take(40).collect();
            problems.push(format!(
                "line {n}: \"{snippet}\" is not a setting (SETTING=\"value\"), skipped"
            ));
        }
    }

    if !order_val.is_empty() && layout_val == "right-to-left" {
        problems.push(format!(
            "line {layout_line}: OUTPUT_ORDER overrides OUTPUT_LAYOUT, ignored"
        ));
    }

    problems
}

fn checkout_dir(home: &Path) -> PathBuf {
    let marker = home.join(".config/infynitae/checkout");
    if let Ok(raw) = fs::read_to_string(marker) {
        if let Some(first) = raw.lines().next() {
            let p = first.trim();
            if !p.is_empty() {
                return PathBuf::from(p);
            }
        }
    }
    home.join("infynitae")
}

fn cmd_check(args: &[String]) -> ExitCode {
    let Some(home) = home_dir() else {
        return ExitCode::SUCCESS;
    };
    let notify = args.iter().any(|a| a == "--notify");
    let cfg_path = env::var_os("CONFIG_FILE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config/infynitae/config"));
    let Ok(config_text) = fs::read_to_string(&cfg_path) else {
        return ExitCode::SUCCESS;
    };

    let inf_dir = checkout_dir(&home);
    let known_path = [
        inf_dir.join("config/config"),
        home.join(".config/infynitae/config.template"),
    ]
    .into_iter()
    .find(|p| p.is_file());

    let known = if let Some(kp) = known_path {
        let tmpl = fs::read_to_string(&kp).unwrap_or_default();
        let renames_path = kp
            .parent()
            .map(|p| p.join("../live/config-renames"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| inf_dir.join("live/config-renames"));
        let renames = fs::read_to_string(renames_path).unwrap_or_default();
        extract_known_keys(&tmpl, &renames)
    } else {
        BTreeSet::new()
    };

    let problems = check_config_text(&config_text, &known);
    let joined = problems.join("\n");
    if !joined.is_empty() {
        println!("{joined}");
    }

    if notify {
        let state_dir = home.join(".local/state/infynitae");
        let last_path = state_dir.join("config-problems");
        let _ = fs::create_dir_all(&state_dir);
        if problems.is_empty() {
            let _ = fs::remove_file(&last_path);
        } else if fs::read_to_string(&last_path).ok().as_deref() != Some(joined.as_str()) {
            let _ = fs::write(&last_path, &joined);
            let mut body: String = problems
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n");
            if problems.len() > 5 {
                body.push_str(&format!(
                    "\n... and {} more (run infynitae-ctl check)",
                    problems.len() - 5
                ));
            }
            let escaped = body
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            let _ = Command::new("notify-send")
                .args([
                    "-a",
                    "Infynitae",
                    "-u",
                    "normal",
                    &format!("Config: {} line(s) skipped, defaults used", problems.len()),
                    &escaped,
                ])
                .status();
        }
    }

    if problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn cmd_status() -> ExitCode {
    let Some(home) = home_dir() else {
        eprintln!("FAIL HOME is not set");
        return ExitCode::FAILURE;
    };

    let wayland = match (env::var("XDG_RUNTIME_DIR"), env::var("WAYLAND_DISPLAY")) {
        (Ok(rt), Ok(wd)) if !rt.is_empty() && !wd.is_empty() => {
            let live = Path::new(&rt).join(&wd).exists();
            format!("{wd} ({})", if live { "live" } else { "missing" })
        }
        _ => "inactive".to_string(),
    };
    println!("wayland:  {wayland}");

    let daemons = [
        ("compositor", &["infynitae"][..]),
        ("portal", &["infynitae-porta", "infynitae-portal"]),
        ("edge", &["infynitae-edge-", "infynitae-edge-apps"]),
        ("keyring", &["infynitae-keyri", "infynitae-keyring"]),
        ("pipewire", &["pipewire"]),
        ("wireplumber", &["wireplumber"]),
        ("rustdesk", &["rustdesk"]),
    ];
    let mut running = Vec::new();
    let mut stopped = Vec::new();
    for (label, comms) in daemons {
        if comms.iter().any(|c| process_running(c)) {
            running.push(label);
        } else {
            stopped.push(label);
        }
    }
    println!(
        "running:  {}",
        if running.is_empty() {
            "none".to_string()
        } else {
            running.join(", ")
        }
    );
    println!(
        "stopped:  {}",
        if stopped.is_empty() {
            "none".to_string()
        } else {
            stopped.join(", ")
        }
    );

    let cfg = fs::read_to_string(home.join(".config/infynitae/config"))
        .map(|t| parse_config(&t))
        .unwrap_or_default();
    let term = cfg.get("TERMINAL").map(String::as_str).unwrap_or("default");
    let opacity = parse_opacity(cfg.get("SURFACE_OPACITY").map(String::as_str));
    let filter = cfg
        .get("SCALING_FILTER")
        .map(String::as_str)
        .unwrap_or("fsr");
    let max_scale = cfg
        .get("MAX_APP_SCALE")
        .map(String::as_str)
        .unwrap_or("default");
    let replay = cfg
        .get("REPLAY_STORAGE")
        .map(String::as_str)
        .unwrap_or("ram");
    println!(
        "config:   TERMINAL={term} SURFACE_OPACITY={opacity:.2} SCALING_FILTER={filter} MAX_APP_SCALE={max_scale} REPLAY_STORAGE={replay}"
    );

    let look_tokens = fs::read_to_string(home.join(".cache/infynitae/look"))
        .map(|t| parse_config(&t).len())
        .unwrap_or(0);
    println!("look:     {look_tokens} cached tokens");

    ExitCode::SUCCESS
}

fn usage() {
    eprintln!(
        "Usage: infynitae-ctl <command> [args]\n\
         Commands:\n\
         \x20 status   Show live compositor, daemon, config, and theme status\n\
         \x20 doctor   Check config, look cache, foot config, Wayland socket, and portal status\n\
         \x20 check    Validate ~/.config/infynitae/config without shell forks (supports --notify)\n\
         \x20 sync     Sync config to theme/look/terminal settings\n\
         \x20 reload   Safely reload Infynitae services without dropping active RustDesk sessions"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("status") => cmd_status(),
        Some("doctor") => cmd_doctor(),
        Some("check") => cmd_check(&args[1..]),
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

    #[test]
    fn check_config_catches_typos_unclosed_quotes_tidy_and_layout_conflict() {
        let known = extract_known_keys(
            "SURFACE_COLOR=\"#111317\"\nCLUSTER_SORT=\"app\"\nOUTPUT_ORDER=\"\"\nOUTPUT_LAYOUT=\"left-to-right\"\n",
            "OLD_NAME NEW_NAME\n",
        );
        let cfg = "\
OUTPUT_DP_1_SCALE=\"1.25\"
TYPO_SETTING=\"1\"
UNCLOSED=\"abc
OUTPUT_ORDER=\"DP-1,HDMI-A-1\"
OUTPUT_LAYOUT=\"right-to-left\"
CLUSTER_SORT=\"tidy app\"
export MY_ENV=\"1\"
";
        let probs = check_config_text(cfg, &known);
        assert_eq!(
            probs,
            vec![
                "line 2: unknown setting TYPO_SETTING, ignored",
                "line 3: cannot be read (a quote left open?), skipped",
                "line 6: CLUSTER_SORT: \"tidy\" was removed (windows are sorted only by hand), ignored",
                "line 5: OUTPUT_ORDER overrides OUTPUT_LAYOUT, ignored",
            ]
        );
    }
}
