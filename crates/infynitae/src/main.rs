//! Infynitae Native composition root: creates Core and its authority ports, the adapter, the
//! backend and the event loop, and hands each port to its only consumer (FOUNDATION_ARCHITECTURE
//! C1.2, C1.5).

#![deny(unsafe_code)]

use std::process::ExitCode;
use std::time::Duration;

use infynitae_core::Core;
use infynitae_core::navigation::PersistedCameras;
use infynitae_wayland::log_line;

mod msg;
mod restore;
mod shell;

fn find_xwayland_satellite() -> Option<std::path::PathBuf> {
    if let Ok(path) = std::env::var("INFYNITAE_XWAYLAND_SATELLITE") {
        let p = std::path::PathBuf::from(path);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("xwayland-satellite");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for standard in [
        "/usr/local/bin/xwayland-satellite",
        "/usr/bin/xwayland-satellite",
    ] {
        let p = std::path::PathBuf::from(standard);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn print_help() {
    println!(
        "\
Infynitae Native Compositor

USAGE:
    infynitae [OPTIONS]

OPTIONS:
    -h, --help               Print help information
    --socket <NAME>          Set Wayland socket name (e.g. wayland-1, or auto by default)
    --exec <CMD>             Command to execute once compositor is ready (e.g. weston-terminal)
    --title <TITLE>          Title of the nested window (default: \"Infynitae Native Compositor\")
    --width <PIXELS>         Window / output width (default: 1280)
    --height <PIXELS>        Window / output height (default: 800)
    --refresh <MHZ>          Output refresh rate in mHz (default: 60000 = 60 Hz)
    --headless               Run in headless mode with virtual output
    --tty                    Run on the console: own the screens and input devices of the seat
                             (EXPERIMENTAL). The default when started with neither WAYLAND_DISPLAY
                             nor DISPLAY set, i.e. from a text console. Ctrl+Alt+Backspace quits;
                             Ctrl+Alt+F1..F12 switch VT
    --locked                 (console) Start locked: black and locked until a lock screen
                             (ext-session-lock) takes the lock and unlocks; nothing runs unlocked
    --nested                 Run as a window of the running desktop even without WAYLAND_DISPLAY
    --scale <FACTOR>         Console screens' scale (e.g. 1.5; default 1)
    --filter <nearest|linear> Texture scaling filter (default nearest for 0% blur)
    --duration <SECONDS>     Exit after N seconds (useful for tests and automation)
    --max-frames <COUNT>     Exit after N frames (useful for benchmarks and tests)
    --activation-policy <strict|attention-only|permissive>
                             What xdg-activation requests may do (default strict: focus only
                             with a token from the focused client; otherwise attention)
    --shell-socket <PATH>    The trusted shell's socket (default $XDG_RUNTIME_DIR/infynitae/shell.sock;
                             JSON lines, FOUNDATION_ARCHITECTURE C7)
    --no-shell               No shell socket
    --no-xwayland            Disable X11 / Xwayland support even if xwayland-satellite is found
    --xwayland-satellite <PATH>
                             Supervise this xwayland-satellite binary on an X display.
                             Auto-detected from PATH or system locations by default if installed
"
    );
}

fn main() -> ExitCode {
    infynitae_wayland::logger::start();
    let code = run();
    // the log writer thread holds what was logged last (the shutdown): written out before the process ends
    infynitae_wayland::logger::flush();
    code
}

const CRASH_LOG_MAX_BYTES: u64 = 1024 * 1024;

/// Writes a crash entry to `<crash_dir>/crash.log` with 0600 permissions, rotating to
/// `crash.log.old` when the log reaches [`CRASH_LOG_MAX_BYTES`].
fn write_crash_log(crash_dir: &std::path::Path, entry: &str) {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let _ = std::fs::create_dir_all(crash_dir);
    let crash_file = crash_dir.join("crash.log");
    if let Ok(meta) = std::fs::metadata(&crash_file)
        && meta.len() >= CRASH_LOG_MAX_BYTES
    {
        let _ = std::fs::rename(&crash_file, crash_dir.join("crash.log.old"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&crash_file)
    {
        let _ = std::fs::set_permissions(&crash_file, std::fs::Permissions::from_mode(0o600));
        let _ = f.write_all(entry.as_bytes());
    }
}

fn run() -> ExitCode {
    // Install panic hook to capture crash backtrace into ~/.local/state/infynitae/crash.log
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let home = std::env::var("HOME").unwrap_or_default();
        let crash_dir = std::path::PathBuf::from(format!("{home}/.local/state/infynitae"));
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let entry = format!(
            "=== Infynitae Crash at Unix Timestamp {timestamp} ===\n{info}\nBacktrace:\n{:?}\n====================================================\n\n",
            std::backtrace::Backtrace::capture()
        );
        write_crash_log(&crash_dir, &entry);
        default_hook(info);
    }));

    let args: Vec<String> = std::env::args().collect();
    // the session's helpers, from the same binary (no Python): `msg` talks to the running
    // compositor, `restore` saves and brings back the session
    match args.get(1).map(String::as_str) {
        Some("msg") => return msg::run(&args[2..]),
        Some("restore") => return restore::run(&args[2..]),
        _ => {}
    }
    let mut socket_name: Option<String> = None;
    let mut exec_cmd: Option<String> = None;
    let mut title = "Infynitae Native Compositor".to_string();
    let mut width = 1280u32;
    let mut height = 800u32;
    let mut refresh_mhz = 60_000u32;
    let mut headless = false;
    let mut tty: Option<bool> = None;
    let mut scale_120: Option<u32> = None;
    let mut scaling_filter: Option<String> = None;
    let mut duration: Option<Duration> = None;
    let mut max_frames: Option<u64> = None;
    let mut xwayland_satellite: Option<std::path::PathBuf> = None;
    let mut no_xwayland = false;
    let mut cli_no_xwayland = false;
    let mut locked = false;
    let mut activation_policy = infynitae_core::input::focus::ActivationPolicy::Strict;
    let mut shell_socket = shell::default_path();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_help();
                return ExitCode::SUCCESS;
            }
            "--socket" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: --socket requires an argument");
                    return ExitCode::FAILURE;
                }
                socket_name = Some(args[i].clone());
            }
            "--exec" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: --exec requires an argument");
                    return ExitCode::FAILURE;
                }
                exec_cmd = Some(args[i].clone());
            }
            "--title" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: --title requires an argument");
                    return ExitCode::FAILURE;
                }
                title = args[i].clone();
            }
            "--width" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: --width requires an argument");
                    return ExitCode::FAILURE;
                }
                width = match args[i].parse() {
                    Ok(w) => w,
                    Err(_) => {
                        eprintln!("Error: invalid width '{}'", args[i]);
                        return ExitCode::FAILURE;
                    }
                };
            }
            "--height" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: --height requires an argument");
                    return ExitCode::FAILURE;
                }
                height = match args[i].parse() {
                    Ok(h) => h,
                    Err(_) => {
                        eprintln!("Error: invalid height '{}'", args[i]);
                        return ExitCode::FAILURE;
                    }
                };
            }
            "--headless" => {
                headless = true;
            }
            "--tty" => tty = Some(true),
            "--nested" => tty = Some(false),
            "--scale" => {
                i += 1;
                let factor: Option<f64> = args.get(i).and_then(|a| a.parse().ok());
                match factor.filter(|f| (0.25..=8.0).contains(f)) {
                    Some(f) => scale_120 = Some((f * 120.0).round() as u32),
                    None => {
                        eprintln!("Error: --scale needs a factor from 0.25 to 8 (e.g. 1.5)");
                        return ExitCode::FAILURE;
                    }
                }
            }
            "--filter" | "--scaling-filter" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: --filter requires an argument (nearest or linear)");
                    return ExitCode::FAILURE;
                }
                scaling_filter = Some(args[i].to_lowercase());
            }
            "--refresh" => {
                i += 1;
                if i >= args.len() {
                    eprintln!(
                        "Error: --refresh requires an argument in mHz (e.g. 60000 or 144000)"
                    );
                    return ExitCode::FAILURE;
                }
                refresh_mhz = match args[i].parse() {
                    Ok(r) => r,
                    Err(_) => {
                        eprintln!("Error: invalid refresh '{}'", args[i]);
                        return ExitCode::FAILURE;
                    }
                };
            }
            "--duration" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: --duration requires an argument in seconds");
                    return ExitCode::FAILURE;
                }
                match parse_duration(&args[i]) {
                    Ok(d) => duration = Some(d),
                    Err(_) => {
                        eprintln!("Error: invalid duration '{}'", args[i]);
                        return ExitCode::FAILURE;
                    }
                }
            }
            "--max-frames" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: --max-frames requires an argument");
                    return ExitCode::FAILURE;
                }
                max_frames = match args[i].parse() {
                    Ok(n) => Some(n),
                    Err(_) => {
                        eprintln!("Error: invalid max-frames '{}'", args[i]);
                        return ExitCode::FAILURE;
                    }
                };
            }
            "--activation-policy" => {
                use infynitae_core::input::focus::ActivationPolicy;
                i += 1;
                activation_policy = match args.get(i).map(String::as_str) {
                    Some("strict") => ActivationPolicy::Strict,
                    Some("attention-only") => ActivationPolicy::AttentionOnly,
                    Some("permissive") => ActivationPolicy::Permissive,
                    _ => {
                        eprintln!(
                            "Error: --activation-policy takes strict, attention-only or permissive"
                        );
                        return ExitCode::FAILURE;
                    }
                };
            }
            "--shell-socket" => {
                i += 1;
                let Some(p) = args.get(i) else {
                    eprintln!("Error: --shell-socket requires a path");
                    return ExitCode::FAILURE;
                };
                shell_socket = Some(p.into());
            }
            "--no-shell" => shell_socket = None,
            "--locked" => locked = true,
            "--no-xwayland" => {
                cli_no_xwayland = true;
                no_xwayland = true;
                xwayland_satellite = None;
            }
            "--xwayland-satellite" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: --xwayland-satellite requires a path");
                    return ExitCode::FAILURE;
                }
                xwayland_satellite = Some(args[i].clone().into());
            }
            other => {
                eprintln!("Error: unknown argument '{other}'");
                print_help();
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    if let Ok(xw) = std::env::var("XWAYLAND")
        && infynitae_wayland::parse_bool(&xw) == Some(false)
    {
        no_xwayland = true;
        xwayland_satellite = None;
    }

    if !no_xwayland && xwayland_satellite.is_none() {
        xwayland_satellite = find_xwayland_satellite();
    }

    // Composition root: creates Core and authority ports (FOUNDATION_ARCHITECTURE C1.2, C1.5)
    let (mut core, input_port, shell_port, output_token) = Core::new(PersistedCameras::default());
    core.set_activation_policy(activation_policy);
    core.set_pan_mode(infynitae_core::navigation::PanMode::Free);
    if let Ok(mode) = std::env::var("PAN_MODE") {
        core.set_pan_mode(parse_pan_mode(&mode));
    }
    core.set_zoom_feel(infynitae_core::navigation::ZoomFeel::Instant);
    if let Ok(feel) = std::env::var("ZOOM_FEEL") {
        core.set_zoom_feel(infynitae_core::navigation::ZoomFeel::parse(&feel));
    }
    core.set_focus_follows_mouse(true);
    core.set_focus_follows_mouse_strict(true);
    core.set_focus_cycle_navigate(true);
    core.set_placement_policy(infynitae_core::PlacementPolicy::ClusterTiling);
    core.set_enter_mode(infynitae_core::EnterMode::Maximize);
    core.set_fullscreen_pan(true);
    core.set_touchpad_gestures(true);
    core.set_focus_on_open(true);
    core.set_teleport_on_open(true);

    let mut direct_scanout: Option<bool> = None;
    let mut virtual_screen = true;
    let mut vrr: Option<bool> = None;

    if let Ok(tg) = std::env::var("TOUCHPAD_GESTURES") {
        core.set_touchpad_gestures(infynitae_wayland::parse_bool(&tg) != Some(false));
    }

    if let Ok(fp) = std::env::var("FULLSCREEN_PAN") {
        core.set_fullscreen_pan(
            infynitae_wayland::parse_bool(&fp) != Some(false)
                && !fp.eq_ignore_ascii_case("exclusive"),
        );
    }
    if let Ok(es) = std::env::var("TOUCH_EDGE_SWIPE")
        && let Some(on) = infynitae_wayland::parse_bool(&es)
    {
        core.set_touch_edge_swipe(on);
    }

    if let Ok(sea) = std::env::var("SUPER_ENTER_ACTION") {
        if sea.eq_ignore_ascii_case("fit") {
            core.set_enter_mode(infynitae_core::EnterMode::Fit);
        } else {
            core.set_enter_mode(infynitae_core::EnterMode::Maximize);
        }
    }

    if let Ok(ffm) = std::env::var("FOCUS_FOLLOWS_MOUSE") {
        let (enabled, strict) = parse_focus_follows_mouse(&ffm);
        core.set_focus_follows_mouse(enabled);
        core.set_focus_follows_mouse_strict(strict);
    }
    if let Ok(fcn) = std::env::var("FOCUS_CYCLE_NAVIGATE") {
        core.set_focus_cycle_navigate(infynitae_wayland::parse_bool(&fcn) != Some(false));
    }
    if let Ok(val) = std::env::var("FOCUS_ON_OPEN") {
        core.set_focus_on_open(infynitae_wayland::parse_bool(&val) != Some(false));
    }
    if let Ok(too) = std::env::var("TELEPORT_ON_OPEN") {
        core.set_teleport_on_open(infynitae_wayland::parse_bool(&too) != Some(false));
    }
    if let Ok(home) = std::env::var("HOME") {
        let config_path = format!("{home}/.config/infynitae/config");
        if let Ok(content) = std::fs::read_to_string(config_path) {
            let display = display_start(&content);
            // --scale and --scaling-filter on the command line win over the config
            scale_120 = scale_120.or(display.scale_120);
            scaling_filter = scaling_filter.or(display.scaling_filter);
            direct_scanout = display.direct_scanout;
            vrr = display.vrr;
            for (key, val) in content.lines().filter_map(infynitae_wayland::config_line) {
                let key = key.trim();
                let val = val.trim();
                match key {
                    "XWAYLAND" => {
                        if infynitae_wayland::parse_bool(val) == Some(false) {
                            xwayland_satellite = None;
                        } else if !cli_no_xwayland && xwayland_satellite.is_none() {
                            xwayland_satellite = find_xwayland_satellite();
                        }
                    }
                    "PAN_MODE" => core.set_pan_mode(parse_pan_mode(val)),
                    "ZOOM_FEEL" => {
                        core.set_zoom_feel(infynitae_core::navigation::ZoomFeel::parse(val))
                    }
                    "FOCUS_FOLLOWS_MOUSE" => {
                        let (enabled, strict) = parse_focus_follows_mouse(val);
                        core.set_focus_follows_mouse(enabled);
                        core.set_focus_follows_mouse_strict(strict);
                    }
                    "FOCUS_CYCLE_NAVIGATE" => {
                        core.set_focus_cycle_navigate(
                            infynitae_wayland::parse_bool(val) != Some(false),
                        );
                    }
                    "FOCUS_ON_OPEN" => {
                        core.set_focus_on_open(infynitae_wayland::parse_bool(val) != Some(false));
                    }
                    "TELEPORT_ON_OPEN" => {
                        core.set_teleport_on_open(
                            infynitae_wayland::parse_bool(val) != Some(false),
                        );
                    }
                    "KEEP_ON_TOP" => {
                        core.set_keep_on_top(&val.split(',').collect::<Vec<_>>());
                    }
                    "PLACEMENT_POLICY" => match val.to_lowercase().as_str() {
                        "center" | "centred" | "centered" => core
                            .set_placement_policy(infynitae_core::PlacementPolicy::CentredInView),
                        "origin" => core.set_placement_policy(
                            infynitae_core::PlacementPolicy::OriginAtCameraCentre,
                        ),
                        _ => core
                            .set_placement_policy(infynitae_core::PlacementPolicy::ClusterTiling),
                    },
                    "SUPER_ENTER_ACTION" => {
                        if val.eq_ignore_ascii_case("fit") {
                            core.set_enter_mode(infynitae_core::EnterMode::Fit);
                        } else {
                            core.set_enter_mode(infynitae_core::EnterMode::Maximize);
                        }
                    }
                    "FULLSCREEN_PAN" => {
                        core.set_fullscreen_pan(
                            infynitae_wayland::parse_bool(val) != Some(false)
                                && !val.eq_ignore_ascii_case("exclusive"),
                        );
                    }
                    "TOUCHPAD_GESTURES" => {
                        core.set_touchpad_gestures(
                            infynitae_wayland::parse_bool(val) != Some(false),
                        );
                    }
                    "TOUCH_EDGE_SWIPE" => {
                        if let Some(on) = infynitae_wayland::parse_bool(val) {
                            core.set_touch_edge_swipe(on);
                        }
                    }
                    "VIRTUAL_SCREEN" => {
                        virtual_screen = infynitae_wayland::parse_bool(val) != Some(false);
                    }
                    _ => {}
                }
            }
        }
    }
    if direct_scanout.is_none()
        && let Ok(val) = std::env::var("DIRECT_SCANOUT")
    {
        direct_scanout = Some(infynitae_wayland::parse_bool(&val) != Some(false));
    }
    if vrr.is_none()
        && let Ok(val) = std::env::var("VRR_ENABLED")
        && let Some(enabled) = infynitae_wayland::parse_bool(&val)
    {
        vrr = Some(enabled);
    }
    if scale_120.is_none()
        && let Ok(val) = std::env::var("OUTPUT_SCALE")
        && let Ok(f) = val.parse::<f64>()
        && (0.25..=8.0).contains(&f)
    {
        scale_120 = Some((f * 120.0).round().max(1.0) as u32);
    }
    if scaling_filter.is_none()
        && let Ok(val) = std::env::var("SCALING_FILTER")
    {
        scaling_filter = Some(val.to_lowercase());
    }
    // the ShellPort's only consumer is the shell server (C7.4); without a socket it is dropped
    let extension = shell_socket.map(|path| shell::factory(shell_port, path));

    if headless {
        log_line!("[infynitae] Starting headless compositor...");
        let options = infynitae_backend_headless::HeadlessCompositorOptions {
            socket_name,
            exec: exec_cmd,
            width,
            height,
            refresh_mhz,
            duration,
            max_frames,
            device_limit: infynitae_backend_headless::DeviceLimit::default(),
            xwayland_satellite: xwayland_satellite.clone(),
        };
        match infynitae_backend_headless::run_headless_with(
            core,
            input_port,
            output_token,
            options,
            extension,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("[infynitae] Headless compositor error: {e}");
                ExitCode::FAILURE
            }
        }
    } else if tty.unwrap_or_else(|| {
        std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none()
    }) {
        log_line!("[infynitae] Starting console compositor (DRM backend, EXPERIMENTAL)...");
        let exec = exec_cmd.or_else(|| {
            let home = std::env::var_os("HOME")?;
            let session_script = infynitae_wayland::checkout_dir(std::path::Path::new(&home))
                .join("live/session.sh");
            if session_script.exists() {
                Some(session_script.to_string_lossy().into_owned())
            } else {
                None
            }
        });
        let options = infynitae_backend_drm::ConsoleOptions {
            socket_name,
            exec,
            duration,
            max_frames,
            xwayland_satellite,
            scale_120,
            scaling_filter: scaling_filter.clone(),
            direct_scanout,
            vrr,
            locked,
            virtual_screen,
        };
        match infynitae_backend_drm::run_console_with(
            core,
            input_port,
            output_token,
            options,
            extension,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("[infynitae] Console compositor error: {e}");
                ExitCode::FAILURE
            }
        }
    } else {
        log_line!("[infynitae] Starting nested compositor (Winit backend)...");
        let options = infynitae_backend_winit::WinitCompositorOptions {
            socket_name,
            exec: exec_cmd,
            title,
            width,
            height,
            refresh_mhz,
            duration,
            max_frames,
            xwayland_satellite,
            scale_120,
            scaling_filter,
        };
        match infynitae_backend_winit::run_nested_with(
            core,
            input_port,
            output_token,
            options,
            extension,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("[infynitae] Nested compositor error: {e}");
                ExitCode::FAILURE
            }
        }
    }
}

/// Maximum accepted run duration (365 days in seconds).
const MAX_DURATION_SECS: f64 = 365.0 * 24.0 * 3600.0;

fn parse_pan_mode(val: &str) -> infynitae_core::navigation::PanMode {
    match val.to_lowercase().as_str() {
        "rts" => infynitae_core::navigation::PanMode::Rts,
        "grab" => infynitae_core::navigation::PanMode::Grab,
        _ => infynitae_core::navigation::PanMode::Free,
    }
}

fn parse_focus_follows_mouse(val: &str) -> (bool, bool) {
    if val.eq_ignore_ascii_case("strict") {
        (true, true)
    } else if infynitae_wayland::parse_bool(val) == Some(false) || val.eq_ignore_ascii_case("click")
    {
        (false, false)
    } else {
        (true, false)
    }
}

/// Parses a duration argument in seconds.
///
/// Accepts non-negative finite floating-point values up to [`MAX_DURATION_SECS`].
fn parse_duration(s: &str) -> Result<Duration, &'static str> {
    let secs: f64 = s.parse().map_err(|_| "not a number")?;
    if !secs.is_finite() || secs < 0.0 {
        return Err("duration must be finite and non-negative");
    }
    if secs > MAX_DURATION_SECS {
        return Err("duration exceeds maximum allowed");
    }
    Duration::try_from_secs_f64(secs).map_err(|_| "duration overflow")
}

/// The display settings the backend takes at start, from the config file's text.
#[derive(Debug, Default, PartialEq)]
struct DisplayStart {
    /// OUTPUT_SCALE × 120
    scale_120: Option<u32>,
    scaling_filter: Option<String>,
    direct_scanout: Option<bool>,
    /// None (auto): only while a window is fullscreen
    vrr: Option<bool>,
}

/// The last line of each key wins, as when the shell loads the file.
fn display_start(content: &str) -> DisplayStart {
    let mut d = DisplayStart::default();
    for (key, val) in content.lines().filter_map(infynitae_wayland::config_line) {
        let val = val.trim();
        match key.trim() {
            "OUTPUT_SCALE" => {
                d.scale_120 = val
                    .parse::<f64>()
                    .ok()
                    .filter(|f| (0.25..=8.0).contains(f))
                    .map(|f| (f * 120.0).round().max(1.0) as u32);
            }
            "SCALING_FILTER" => d.scaling_filter = Some(val.to_lowercase()),
            "DIRECT_SCANOUT" => {
                d.direct_scanout = Some(infynitae_wayland::parse_bool(val) != Some(false))
            }
            "VRR_ENABLED" => d.vrr = infynitae_wayland::parse_bool(val),
            _ => {}
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_start_takes_the_last_line_of_each_key() {
        let d = display_start(
            "OUTPUT_SCALE=\"1\"\nSCALING_FILTER=\"linear\"\nDIRECT_SCANOUT=\"true\"\nVRR_ENABLED=\"true\"\n\
             OUTPUT_SCALE=\"1.5\"\nSCALING_FILTER=\"fsr\"\nDIRECT_SCANOUT=\"false\"\nVRR_ENABLED=\"auto\"\n",
        );
        assert_eq!(
            d,
            DisplayStart {
                scale_120: Some(180),
                scaling_filter: Some("fsr".into()),
                direct_scanout: Some(false),
                vrr: None,
            }
        );
    }

    #[test]
    fn display_start_reads_vrr_only_as_vrr_enabled() {
        // VRR and ADAPTIVE_SYNC are converted to VRR_ENABLED at update (live/config-renames)
        let d = display_start("VRR_ENABLED=\"off\"\nVRR=\"on\"\nADAPTIVE_SYNC=\"on\"\n");
        assert_eq!(d.vrr, Some(false));
    }

    #[test]
    fn test_parse_duration_valid() {
        assert_eq!(parse_duration("0").unwrap(), Duration::from_secs(0));
        assert_eq!(parse_duration("0.0").unwrap(), Duration::from_secs(0));
        assert_eq!(parse_duration("1.5").unwrap(), Duration::from_millis(1500));
        assert_eq!(parse_duration("60").unwrap(), Duration::from_secs(60));
        assert_eq!(
            parse_duration("31536000").unwrap(),
            Duration::from_secs(31536000)
        );
    }

    #[test]
    fn test_parse_duration_rejects_invalid() {
        // Negative
        assert!(parse_duration("-1").is_err());
        assert!(parse_duration("-0.001").is_err());

        // Non-finite
        assert!(parse_duration("nan").is_err());
        assert!(parse_duration("NaN").is_err());
        assert!(parse_duration("inf").is_err());
        assert!(parse_duration("+inf").is_err());
        assert!(parse_duration("-inf").is_err());

        // Above upper bound
        assert!(parse_duration("31536001").is_err());
        assert!(parse_duration("1e30").is_err());

        // Not a number
        assert!(parse_duration("abc").is_err());
        assert!(parse_duration("").is_err());
    }

    #[test]
    fn test_parse_pan_mode() {
        assert_eq!(
            parse_pan_mode("rts"),
            infynitae_core::navigation::PanMode::Rts
        );
        assert_eq!(
            parse_pan_mode("grab"),
            infynitae_core::navigation::PanMode::Grab
        );
        assert_eq!(
            parse_pan_mode("free"),
            infynitae_core::navigation::PanMode::Free
        );
        assert_eq!(
            parse_pan_mode(""),
            infynitae_core::navigation::PanMode::Free
        );
        assert_eq!(
            parse_pan_mode("unknown"),
            infynitae_core::navigation::PanMode::Free
        );
    }

    #[test]
    fn test_parse_focus_follows_mouse() {
        assert_eq!(parse_focus_follows_mouse("strict"), (true, true));
        assert_eq!(parse_focus_follows_mouse("sloppy"), (true, false));
        assert_eq!(parse_focus_follows_mouse("1"), (true, false));
        assert_eq!(parse_focus_follows_mouse("click"), (false, false));
        assert_eq!(parse_focus_follows_mouse("off"), (false, false));
        assert_eq!(parse_focus_follows_mouse("NO"), (false, false));
    }

    #[test]
    fn write_crash_log_sets_0600_and_rotates() {
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("infynitae-crash-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Pre-existing 0644 file gets tightened to 0600 on write.
        let path = dir.join("crash.log");
        std::fs::write(&path, "old\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        write_crash_log(&dir, "entry-1\n");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // Exceeding CRASH_LOG_MAX_BYTES rotates crash.log -> crash.log.old on the next write.
        let big = vec![b'x'; CRASH_LOG_MAX_BYTES as usize];
        std::fs::write(&path, &big).unwrap();
        write_crash_log(&dir, "after-rotate\n");
        assert!(dir.join("crash.log.old").exists());
        let new_body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(new_body, "after-rotate\n");
        let mode2 = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode2, 0o600);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
