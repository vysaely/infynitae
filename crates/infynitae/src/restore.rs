//! `infynitae restore`: saving and restoring the canvas session across restarts (it replaces the
//! Python `infynitae-restore`; `live/infynitae-restore` is now a wrapper around this).
//!
//! - `watch`: subscribes to the shell socket and saves the mapped windows (app, title, anchor,
//!   size, fullscreen, maximized) and each screen's camera centre to
//!   `~/.local/state/infynitae/session.json` after changes settle (every 15 s while changing, zero
//!   wake-ups while idle). Ended by SIGTERM or socket EOF with no last snapshot: the session is
//!   ending and its windows are already closing, so it would overwrite the last good file with a
//!   partial one.
//! - `restore`: each saved app (found by its desktop file) is launched once, and launched again
//!   while it still has windows to place and nothing came for [`RELAUNCH_AFTER`] (a terminal
//!   opens one window per launch; a browser reopens all its own); for 60 s each new window of a
//!   saved app goes to the next saved place of that app, in order; then the cameras go back.
//! - `check`: exit 0 when the saved session has a window whose app can be launched (a desktop
//!   file whose command is installed), 1 otherwise.
//!
//! `SESSION_RESTORE=restart`: `restore` and `check` take only a snapshot written during this boot
//! (its `boot_id`), so apps come back after the compositor restarts but not after the PC does.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use infynitae_ipc::json::{self, Value};

/// How often `watch` saves after a change (coalescing bursts, and keeping shutdown teardowns
/// from overwriting the last good snapshot).
const WATCH_INTERVAL: Duration = Duration::from_secs(15);
/// How long `watch` waits for a `subscribe` or `snapshot` reply on the shell socket.
const WATCH_REPLY_TIMEOUT: Duration = Duration::from_secs(2);
/// Startup retries when the compositor socket is not ready yet (4 × 15 s = 1 minute).
const WATCH_CONNECT_TRIES: usize = 4;
/// How long `restore` places windows.
const POLL_TIMEOUT: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(200);
/// An app with windows still to place and none arriving for this long is launched again.
const RELAUNCH_AFTER: Duration = Duration::from_secs(8);

fn state_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join(".local/state/infynitae")
}

fn session_path() -> PathBuf {
    state_dir().join("session.json")
}

fn log_path() -> PathBuf {
    state_dir().join("restore.log")
}

/// The time now as `YYYY-MM-DD HH:MM:SS` UTC.
fn timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil from days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// One line in the restore log.
fn log(path: &Path, message: &str) {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "[{}] {message}", timestamp());
    }
}

/// A request to the compositor and its reply (the shell socket; a fake in the tests).
pub trait Ipc {
    fn request(&mut self, req: Value) -> Value;
}

/// The running compositor's shell socket, one connection per request.
struct Socket(u64);

impl Ipc for Socket {
    fn request(&mut self, req: Value) -> Value {
        crate::msg::request(&req)
    }
}

impl Socket {
    fn next(&mut self) -> Value {
        self.0 += 1;
        self.0.into()
    }
}

fn req<const N: usize>(id: u64, cmd: &str, rest: [(&str, Value); N]) -> Value {
    let mut members = vec![
        ("id".to_string(), Value::from(id)),
        ("cmd".to_string(), cmd.into()),
    ];
    members.extend(rest.into_iter().map(|(k, v)| (k.to_string(), v)));
    Value::Obj(members)
}

fn ok(reply: &Value) -> bool {
    reply.get("ok") == Some(&Value::Bool(true))
}

/// Writes `text` to `path` whole or not at all (a temporary file, synced, then renamed).
fn save_file(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Removes temporary files left by earlier watcher processes that were killed.
pub fn clean_stale_tmp_files(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("session.json.tmp."))
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// The session in a snapshot reply: its mapped windows that have an app, and each screen's
/// camera centre; `None` for a failed reply.
pub fn session_of(reply: &Value) -> Option<Value> {
    if !ok(reply) {
        return None;
    }
    let snapshot = reply.get("snapshot")?;
    let field = |e: &Value, k: &str| e.get(k).cloned().unwrap_or(Value::Null);
    let windows = snapshot
        .get("elements")
        .and_then(Value::as_array)
        .unwrap_or(&[])
        .iter()
        .filter(|e| e.get("state").and_then(Value::as_str) == Some("mapped"))
        .filter(|e| {
            e.get("app_id")
                .and_then(Value::as_str)
                .is_some_and(|a| !a.is_empty())
        })
        .map(|e| {
            Value::Obj(
                [
                    "app_id",
                    "title",
                    "anchor",
                    "size",
                    "fullscreen",
                    "maximized",
                ]
                .iter()
                .map(|k| (k.to_string(), field(e, k)))
                .collect(),
            )
        })
        .collect();
    let outputs = snapshot
        .get("outputs")
        .and_then(Value::as_array)
        .unwrap_or(&[])
        .iter()
        .map(|o| {
            let center = o.get("camera").map_or(Value::Null, |c| field(c, "center"));
            let zoom = o.get("camera").map_or(Value::Null, |c| field(c, "zoom"));
            Value::obj([("id", field(o, "id")), ("center", center), ("zoom", zoom)])
        })
        .collect();
    Some(Value::obj([
        ("windows", Value::Arr(windows)),
        ("outputs", Value::Arr(outputs)),
    ]))
}

/// Writes a snapshot reply to `path`; false (and the file untouched) when the reply failed.
/// When `last` already holds this snapshot's text, the write is skipped.
fn save_snapshot_reply(path: &Path, reply: &Value, last: &mut Option<String>) -> bool {
    match session_of(reply) {
        Some(mut session) => {
            if let (Value::Obj(members), Some(id)) = (&mut session, boot_id()) {
                members.push(("boot_id".to_string(), Value::Str(id)));
            }
            let text = session.to_json();
            if last.as_deref() == Some(&text) {
                return true;
            }
            if save_file(path, &text).is_ok() {
                *last = Some(text);
                true
            } else {
                false
            }
        }
        None => false,
    }
}

/// One snapshot saved to `path`; false (and the file untouched) when the compositor did not
/// answer. When `last` already holds this snapshot's text, the write is skipped.
pub fn save_snapshot(path: &Path, ipc: &mut impl Ipc, id: u64, last: &mut Option<String>) -> bool {
    let reply = ipc.request(req(id, "snapshot", []));
    save_snapshot_reply(path, &reply, last)
}

/// Whether a shell-socket event line can change what `session.json` records (windows, outputs,
/// cameras, or window order). Focus, attention, lock and menus do not appear in `session.json`.
fn event_affects_session(line: &str) -> bool {
    let Ok(val) = json::parse(line) else {
        return false;
    };
    matches!(
        val.get("event").and_then(Value::as_str),
        Some(
            "output_added"
                | "output_removed"
                | "output_changed"
                | "element_added"
                | "element_removed"
                | "element_changed"
                | "stacking"
        )
    )
}

fn connect_subscribe(
    socket: &Path,
    reply_timeout: Duration,
) -> Option<(UnixStream, BufReader<UnixStream>, Value)> {
    let mut writer = UnixStream::connect(socket).ok()?;
    let _ = writer.set_read_timeout(Some(reply_timeout));
    let _ = writer.set_write_timeout(Some(reply_timeout));
    let reader_stream = writer.try_clone().ok()?;
    let line = format!("{}\n", req(1, "subscribe", []).to_json());
    writer.write_all(line.as_bytes()).ok()?;
    let mut reader = BufReader::new(reader_stream);
    let mut buf = String::new();
    if reader.read_line(&mut buf).ok()? == 0 {
        return None;
    }
    let reply = json::parse(buf.trim()).ok()?;
    ok(&reply).then_some((writer, reader, reply))
}

fn request_snapshot_on(
    writer: &mut UnixStream,
    reader: &mut BufReader<UnixStream>,
    id: u64,
    timeout: Duration,
) -> Option<Value> {
    let _ = writer.set_write_timeout(Some(timeout));
    let line = format!("{}\n", req(id, "snapshot", []).to_json());
    writer.write_all(line.as_bytes()).ok()?;
    let deadline = Instant::now() + timeout;
    let mut buf = String::new();
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return None;
        }
        let _ = reader.get_ref().set_read_timeout(Some(rem));
        buf.clear();
        match reader.read_line(&mut buf) {
            Ok(0) => return None,
            Ok(_) => {
                let Ok(val) = json::parse(buf.trim()) else {
                    continue;
                };
                if val.get("id").and_then(Value::as_u64) == Some(id) {
                    return Some(val);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
}

/// Watches `socket` via `subscribe` and writes `path` after session-affecting events settle
/// (`interval`), sleeping with no timer while idle. Exits without saving when the compositor
/// closes the socket.
fn watch_at(
    socket: &Path,
    path: &Path,
    interval: Duration,
    reply_timeout: Duration,
    mut enabled: impl FnMut() -> bool,
) -> ExitCode {
    if !enabled() {
        let _ = std::fs::remove_file(path);
        return ExitCode::SUCCESS;
    }
    if let Some(dir) = path.parent() {
        clean_stale_tmp_files(dir);
    }
    let (mut writer, mut reader, initial_reply) = {
        let mut connected = None;
        for attempt in 0..WATCH_CONNECT_TRIES {
            if let Some(conn) = connect_subscribe(socket, reply_timeout) {
                connected = Some(conn);
                break;
            }
            if attempt + 1 == WATCH_CONNECT_TRIES {
                return ExitCode::FAILURE;
            }
            std::thread::sleep(interval);
            if !enabled() {
                let _ = std::fs::remove_file(path);
                return ExitCode::SUCCESS;
            }
        }
        match connected {
            Some(c) => c,
            None => return ExitCode::FAILURE,
        }
    };
    let mut last = None;
    save_snapshot_reply(path, &initial_reply, &mut last);
    let mut next_id: u64 = 2;
    let mut dirty_since: Option<Instant> = None;
    let mut line = String::new();
    loop {
        let timeout = match dirty_since {
            None => None,
            Some(since) => {
                let rem = interval.saturating_sub(since.elapsed());
                if rem.is_zero() && line.is_empty() {
                    dirty_since = None;
                    if !enabled() {
                        let _ = std::fs::remove_file(path);
                        return ExitCode::SUCCESS;
                    }
                    let id = next_id;
                    next_id += 1;
                    match request_snapshot_on(&mut writer, &mut reader, id, reply_timeout) {
                        Some(reply) => {
                            save_snapshot_reply(path, &reply, &mut last);
                        }
                        None => return ExitCode::FAILURE,
                    }
                    continue;
                }
                Some(if rem.is_zero() { reply_timeout } else { rem })
            }
        };
        let _ = reader.get_ref().set_read_timeout(timeout);
        match reader.read_line(&mut line) {
            Ok(0) => return ExitCode::FAILURE,
            Ok(_) => {
                if dirty_since.is_none() && event_affects_session(line.trim()) {
                    dirty_since = Some(Instant::now());
                }
                line.clear();
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if dirty_since.is_some() {
                    continue;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return ExitCode::FAILURE,
        }
    }
}

/// A desktop file's `[Desktop Entry]` keys, lowercased, the first of each.
fn desktop_entry(path: &Path) -> HashMap<String, String> {
    let mut entry = HashMap::new();
    let Ok(text) = std::fs::read(path) else {
        return entry;
    };
    let mut inside = false;
    for line in String::from_utf8_lossy(&text).lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            inside = line == "[Desktop Entry]";
            continue;
        }
        if inside && let Some((k, v)) = line.split_once('=') {
            entry
                .entry(k.trim().to_lowercase())
                .or_insert_with(|| v.trim().to_string());
        }
    }
    entry
}

/// A command line split as a POSIX shell does (quotes, backslashes); `None` when a quote is
/// left open.
pub fn split_command(line: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            c @ ('"' | '\\' | '$' | '`') => word.push(c),
                            '\n' => {}
                            c => {
                                word.push('\\');
                                word.push(c);
                            }
                        },
                        c => word.push(c),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some('\n') | None => {}
                    Some(c) => word.push(c),
                }
            }
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Some(words)
}

/// A desktop file's `Exec` as a command: field codes (`%u`, `%F`, …) removed; empty when it does
/// not parse.
pub fn clean_exec(exec: &str) -> Vec<String> {
    let Some(words) = split_command(exec) else {
        return Vec::new();
    };
    words
        .into_iter()
        .filter_map(|w| {
            let mut out = String::new();
            let mut chars = w.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '%'
                    && let Some(&n) = chars.peek()
                    && "uUfFick".contains(n)
                {
                    chars.next();
                    continue;
                }
                out.push(c);
            }
            (!out.is_empty()).then_some(out)
        })
        .collect()
}

/// The desktop files under `dir`, each directory's sorted, depth first.
fn desktop_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = read.flatten().map(|e| e.path()).collect();
    entries.sort();
    let (dirs, files): (Vec<_>, Vec<_>) = entries.into_iter().partition(|p| p.is_dir());
    out.extend(
        files
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "desktop")),
    );
    for d in dirs {
        desktop_files(&d, out);
    }
}

/// The application directories: the user's, then the system's.
fn default_apps_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    vec![
        home.join(".local/share/applications"),
        PathBuf::from("/usr/share/applications"),
    ]
}

/// The command that starts `app_id`: the desktop file named after it, else the one whose
/// `StartupWMClass` is it, else the one whose `Exec` program is named it (all ignoring case).
pub fn app_command(app_id: &str, apps_dirs: &[PathBuf]) -> Option<Vec<String>> {
    let target = app_id.to_lowercase();
    let target = target
        .strip_suffix(".desktop")
        .unwrap_or(&target)
        .to_string();
    if target.is_empty() {
        return None;
    }
    let mut files = Vec::new();
    for d in apps_dirs {
        desktop_files(d, &mut files);
    }
    let by_name = files.iter().find_map(|f| {
        let base = f.file_stem()?.to_string_lossy().to_lowercase();
        (base == target).then(|| desktop_entry(f).get("exec").cloned())?
    });
    let exec = by_name
        .or_else(|| {
            files.iter().find_map(|f| {
                let e = desktop_entry(f);
                (e.get("startupwmclass").map(|c| c.to_lowercase()) == Some(target.clone()))
                    .then(|| e.get("exec").cloned())?
            })
        })
        .or_else(|| {
            files.iter().find_map(|f| {
                let e = desktop_entry(f);
                let ex = e.get("exec")?;
                let first = clean_exec(ex).into_iter().next()?;
                let bin_base = Path::new(&first)
                    .file_name()?
                    .to_string_lossy()
                    .to_lowercase();
                (bin_base == target).then(|| ex.clone())
            })
        });
    // only an installed app's own desktop file starts it: an app picks its app_id, and a window
    // named after any program on PATH (`poweroff`) must never run it at the next login
    let args = clean_exec(&exec?);
    (!args.is_empty()).then_some(args)
}

/// Starts an app on its own, its output not the restore's (it would flood restore.log).
fn launch(app_id: &str, args: &[String], log_file: &Path) {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let result = Command::new(&args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    if let Err(e) = result {
        log(
            log_file,
            &format!("Error launching {app_id} ({args:?}): {e}"),
        );
    }
}

/// Timings of [`restore`] (shorter in the tests).
pub struct Timing {
    pub poll_timeout: Duration,
    pub poll_interval: Duration,
    pub relaunch_after: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll_timeout: POLL_TIMEOUT,
            poll_interval: POLL_INTERVAL,
            relaunch_after: RELAUNCH_AFTER,
        }
    }
}

/// The saved session at `session` brought back (module docs).
pub fn restore(
    session: &Path,
    apps_dirs: &[PathBuf],
    ipc: &mut impl Ipc,
    launch: &mut impl FnMut(&str, &[String]),
    log_file: &Path,
    timing: Timing,
) {
    let mut id = 0u64;
    let mut next = || {
        id += 1;
        id
    };
    let Ok(text) = std::fs::read_to_string(session) else {
        log(
            log_file,
            &format!("Session file not found: {}", session.display()),
        );
        return;
    };
    let Ok(data) = json::parse(&text) else {
        log(
            log_file,
            &format!("Failed to load session file {}", session.display()),
        );
        return;
    };
    let empty = Vec::new();
    let list = |k: &str| match data.get(k) {
        Some(Value::Arr(a)) => a,
        _ => &empty,
    };
    let (saved, outputs) = (list("windows"), list("outputs"));
    let navigate_back = |ipc: &mut dyn FnMut(Value), next: &mut dyn FnMut() -> u64| {
        for o in outputs {
            if let (Some(out), Some(center)) =
                (o.get("id").and_then(Value::as_u64), o.get("center"))
                && *center != Value::Null
            {
                let zoom = o.get("zoom").cloned().unwrap_or(Value::Null);
                log(
                    log_file,
                    &format!(
                        "Navigating output {out} to {}{}",
                        center.to_json(),
                        if zoom != Value::Null {
                            format!(" at zoom {}", zoom.to_json())
                        } else {
                            String::new()
                        }
                    ),
                );
                ipc(req(
                    next(),
                    "navigate",
                    [
                        ("output", out.into()),
                        ("to", Value::obj([("canvas", center.clone())])),
                        ("zoom", zoom),
                    ],
                ));
            }
        }
    };
    if saved.is_empty() {
        log(log_file, "No saved windows found in session");
        navigate_back(&mut |r| drop(ipc.request(r)), &mut next);
        return;
    }

    // the windows open before anything launches: never moved, and a saved place one of them
    // covers now is not taken back (the window stays where the cluster placement put it)
    let mut placed: HashSet<(u64, u64)> = HashSet::new();
    let mut open: Vec<[f64; 4]> = Vec::new();
    let before = ipc.request(req(next(), "snapshot", []));
    if ok(&before) {
        for e in snapshot_elements(&before) {
            if let Some(key) = element_key(e) {
                placed.insert(key);
            }
            if let Some(r) = rect_of(e) {
                open.push(r);
            }
        }
    }

    struct App {
        cmd: Vec<String>,
        saved: usize,
        launches: usize,
        last: Instant,
    }
    let app_of = |w: &Value| w.get("app_id").and_then(Value::as_str).map(str::to_owned);
    // 1. each saved app once
    let mut apps: HashMap<String, App> = HashMap::new();
    for w in saved {
        let Some(app_id) = app_of(w).filter(|a| !a.is_empty()) else {
            continue;
        };
        let key = app_id.to_lowercase();
        if let Some(app) = apps.get_mut(&key) {
            app.saved += 1;
            continue;
        }
        let Some(cmd) = app_command(&app_id, apps_dirs) else {
            log(log_file, &format!("Skip {app_id}: no desktop file found"));
            continue;
        };
        log(log_file, &format!("Launch {app_id}: {cmd:?}"));
        launch(&app_id, &cmd);
        apps.insert(
            key,
            App {
                cmd,
                saved: 1,
                launches: 1,
                last: Instant::now(),
            },
        );
    }

    // 2. only windows of launched apps can come back
    let mut pending: Vec<&Value> = saved
        .iter()
        .filter(|w| {
            w.get("anchor").is_some_and(|a| *a != Value::Null)
                && app_of(w).is_some_and(|a| apps.contains_key(&a.to_lowercase()))
        })
        .collect();
    let start = Instant::now();
    while !pending.is_empty() && start.elapsed() < timing.poll_timeout {
        let reply = ipc.request(req(next(), "snapshot", []));
        if ok(&reply) {
            for e in snapshot_elements(&reply) {
                let Some((inst, elem)) = element_key(e) else {
                    continue;
                };
                if placed.contains(&(inst, elem))
                    || e.get("state").and_then(Value::as_str) != Some("mapped")
                {
                    continue;
                }
                placed.insert((inst, elem));
                let Some(app_id) = app_of(e).filter(|a| !a.is_empty()) else {
                    continue;
                };
                let key = app_id.to_lowercase();
                // the next saved window of this app, in saved order
                let Some(i) = pending
                    .iter()
                    .position(|w| app_of(w).is_some_and(|a| a.to_lowercase() == key))
                else {
                    continue;
                };
                let target = pending.remove(i);
                if let Some(app) = apps.get_mut(&key) {
                    app.last = Instant::now();
                }
                // a fullscreen window is shown over its screen, not at a place on the canvas
                let fullscreen = target
                    .get("fullscreen")
                    .is_some_and(|f| *f != Value::Null && *f != Value::Bool(false));
                let covered = !fullscreen
                    && rect_of(target).is_some_and(|t| open.iter().any(|o| overlap(&t, o)));
                if covered {
                    // where it opened is its place now: later saved windows keep off it too
                    if let Some(r) = rect_of(e) {
                        open.push(r);
                    }
                    log(
                        log_file,
                        &format!(
                            "Keeping {app_id} (element [{inst}, {elem}]) where it opened: another window covers its saved place"
                        ),
                    );
                } else if let Some(anchor) = target.get("anchor") {
                    // a place taken back is taken: a later saved window over it (two Firefox
                    // windows saved two pixels apart) stays where the compositor put it, free of
                    // the others (owner, 2026-11-16)
                    if let Some(t) = rect_of(target).filter(|_| !fullscreen) {
                        open.push(t);
                    }
                    log(
                        log_file,
                        &format!(
                            "Moving {app_id} (element [{inst}, {elem}]) to {}",
                            anchor.to_json()
                        ),
                    );
                    ipc.request(req(
                        next(),
                        "move_element",
                        [
                            ("element", Value::Arr(vec![inst.into(), elem.into()])),
                            ("to", anchor.clone()),
                        ],
                    ));
                    // and its size, maximized again if it was (owner, 2026-10-31)
                    if let Some(size) = target.get("size").filter(|s| **s != Value::Null) {
                        let maximized = target.get("maximized").cloned().unwrap_or(Value::Null);
                        ipc.request(req(
                            next(),
                            "resize_element",
                            [
                                ("element", Value::Arr(vec![inst.into(), elem.into()])),
                                ("size", size.clone()),
                                ("maximized", maximized),
                            ],
                        ));
                    }
                    let connected_outputs: Vec<u64> = reply
                        .get("snapshot")
                        .and_then(|s| s.get("outputs"))
                        .and_then(Value::as_array)
                        .map(|outs| {
                            outs.iter()
                                .filter_map(|o| o.get("id").and_then(Value::as_u64))
                                .collect()
                        })
                        .unwrap_or_default();
                    if let Some(fs_out) = target.get("fullscreen").and_then(Value::as_u64) {
                        if connected_outputs.contains(&fs_out) {
                            log(
                                log_file,
                                &format!(
                                    "Fullscreening {app_id} (element [{inst}, {elem}]) on output {fs_out}"
                                ),
                            );
                            ipc.request(req(
                                next(),
                                "fullscreen_element",
                                [
                                    ("element", Value::Arr(vec![inst.into(), elem.into()])),
                                    ("output", fs_out.into()),
                                    ("fullscreen", true.into()),
                                ],
                            ));
                        } else {
                            log(
                                log_file,
                                &format!(
                                    "Restoring {app_id} (element [{inst}, {elem}]) windowed: saved fullscreen output {fs_out} is no longer connected"
                                ),
                            );
                        }
                    } else if target.get("fullscreen") == Some(&Value::Bool(true)) {
                        log(
                            log_file,
                            &format!("Fullscreening {app_id} (element [{inst}, {elem}])"),
                        );
                        ipc.request(req(
                            next(),
                            "fullscreen_element",
                            [
                                ("element", Value::Arr(vec![inst.into(), elem.into()])),
                                ("fullscreen", true.into()),
                            ],
                        ));
                    }
                }
            }
        }
        // an app with windows still to place and no news for a while: launch it again
        let mut keys: Vec<&String> = apps.keys().collect();
        keys.sort();
        let keys: Vec<String> = keys.into_iter().cloned().collect();
        for key in keys {
            let waiting = pending
                .iter()
                .filter(|w| app_of(w).is_some_and(|a| a.to_lowercase() == key))
                .count();
            let app = apps.get_mut(&key).expect("a key of apps");
            if waiting > 0
                && app.launches < app.saved
                && app.last.elapsed() >= timing.relaunch_after
            {
                app.launches += 1;
                app.last = Instant::now();
                log(
                    log_file,
                    &format!("Launch {key} again ({waiting} window(s) to place)"),
                );
                launch(&key, &app.cmd);
            }
        }
        std::thread::sleep(timing.poll_interval);
    }

    // 3. the cameras back where they were
    navigate_back(&mut |r| drop(ipc.request(r)), &mut next);
}

fn snapshot_elements(reply: &Value) -> &[Value] {
    reply
        .get("snapshot")
        .and_then(|s| s.get("elements"))
        .and_then(Value::as_array)
        .unwrap_or(&[])
}

/// An element's `[instance, element]` id.
fn element_key(e: &Value) -> Option<(u64, u64)> {
    let raw = e.get("id").and_then(Value::as_array)?;
    Some((raw.first()?.as_u64()?, raw.get(1)?.as_u64()?))
}

/// A window's `[x, y, w, h]` from its anchor and size, saved or in a snapshot.
fn rect_of(w: &Value) -> Option<[f64; 4]> {
    let a = w.get("anchor")?.as_array()?;
    let s = w.get("size")?.as_array()?;
    Some([
        a.first()?.as_f64()?,
        a.get(1)?.as_f64()?,
        s.first()?.as_f64()?,
        s.get(1)?.as_f64()?,
    ])
}

fn overlap(a: &[f64; 4], b: &[f64; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

/// The saved session has a window whose app can be launched: a desktop file whose command is
/// installed (on `PATH`, or a path that exists).
pub fn restorable(session: &Path, apps_dirs: &[PathBuf]) -> bool {
    let Some(data) = std::fs::read_to_string(session)
        .ok()
        .and_then(|t| json::parse(&t).ok())
    else {
        return false;
    };
    let Some(windows) = data.get("windows").and_then(Value::as_array) else {
        return false;
    };
    let installed = |cmd: &str| {
        if cmd.contains('/') {
            return Path::new(cmd).is_file();
        }
        std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(cmd).is_file()))
    };
    let apps: HashSet<&str> = windows
        .iter()
        .filter_map(|w| w.get("app_id").and_then(Value::as_str))
        .filter(|a| !a.is_empty())
        .collect();
    apps.into_iter()
        .any(|a| app_command(a, apps_dirs).is_some_and(|cmd| installed(&cmd[0])))
}

/// `SESSION_RESTORE`: `false` saves nothing, `restart` reopens apps only after a compositor
/// restart in the same boot, anything else (`true`) after every login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Restart,
    Always,
}

fn mode_of(val: &str) -> Mode {
    if val.trim().eq_ignore_ascii_case("restart") {
        Mode::Restart
    } else if infynitae_wayland::parse_bool(val) == Some(false) {
        Mode::Off
    } else {
        Mode::Always
    }
}

fn session_restore_from(env_val: Option<&str>, config_content: Option<&str>) -> Mode {
    if let Some(val) = env_val {
        return mode_of(val);
    }
    // the last line wins, as when the shell loads the file
    if let Some(v) = config_content.and_then(|content| {
        content
            .lines()
            .filter_map(infynitae_wayland::config_line)
            .rfind(|(k, _)| k.trim() == "SESSION_RESTORE")
    }) {
        return mode_of(&v.1);
    }
    // shipped default: start clean unless SESSION_RESTORE is opted into
    Mode::Off
}

/// This boot's id: the kernel makes a new one at every boot. `None` where it cannot be read.
fn boot_id() -> Option<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_string())
}

/// The snapshot at `session` may be brought back. In [`Mode::Restart`] only one written during
/// this boot (`boot`): one from another boot, or without an id (saved before ids were, or when
/// this boot's id cannot be read), is from before a reboot and is removed, so the next login
/// starts with no apps reopened.
pub fn may_restore(session: &Path, mode: Mode, boot: Option<&str>) -> bool {
    if mode != Mode::Restart {
        return true;
    }
    let Ok(text) = std::fs::read_to_string(session) else {
        return false;
    };
    let data = json::parse(&text).ok();
    let saved = data
        .as_ref()
        .and_then(|d| d.get("boot_id"))
        .and_then(Value::as_str);
    if boot.is_some() && saved == boot {
        return true;
    }
    let _ = std::fs::remove_file(session);
    false
}

fn session_restore_mode() -> Mode {
    let env_val = std::env::var("SESSION_RESTORE").ok();
    let config_content = if env_val.is_none() {
        std::env::var("HOME").ok().and_then(|home| {
            std::fs::read_to_string(format!("{home}/.config/infynitae/config")).ok()
        })
    } else {
        None
    };
    session_restore_from(env_val.as_deref(), config_content.as_deref())
}

/// `infynitae restore watch|save|restore|check` (`args` after "restore").
pub fn run(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("watch") => watch_at(
            &crate::msg::shell_socket(),
            &session_path(),
            WATCH_INTERVAL,
            WATCH_REPLY_TIMEOUT,
            || session_restore_mode() != Mode::Off,
        ),
        Some("save") => {
            let path = args.get(1).map_or_else(session_path, PathBuf::from);
            if args.get(1).is_none() && session_restore_mode() == Mode::Off {
                let _ = std::fs::remove_file(&path);
                return ExitCode::SUCCESS;
            }
            let mut ipc = Socket(0);
            let id = ipc.next().as_u64().unwrap_or(1);
            if save_snapshot(&path, &mut ipc, id, &mut None) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Some("restore") => {
            if !may_restore(
                &session_path(),
                session_restore_mode(),
                boot_id().as_deref(),
            ) {
                log(
                    &log_path(),
                    "SESSION_RESTORE is restart and no session was saved during this boot",
                );
                return ExitCode::SUCCESS;
            }
            restore(
                &session_path(),
                &default_apps_dirs(),
                &mut Socket(0),
                &mut |app, cmd| launch(app, cmd, &log_path()),
                &log_path(),
                Timing::default(),
            );
            ExitCode::SUCCESS
        }
        Some("check") => {
            let path = args.get(1).map_or_else(session_path, PathBuf::from);
            if may_restore(&path, session_restore_mode(), boot_id().as_deref())
                && restorable(&path, &default_apps_dirs())
            {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        _ => {
            eprintln!("Usage: infynitae restore watch | save | restore | check [session.json]");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory for one test.
    fn tmp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("infynitae-restore-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn desktop(dir: &Path, name: &str, body: &str) {
        std::fs::write(
            dir.join(format!("{name}.desktop")),
            format!("[Desktop Entry]\nType=Application\n{body}"),
        )
        .unwrap();
    }

    struct Fake<F: FnMut(&Value) -> Value> {
        calls: Vec<Value>,
        reply: F,
    }

    impl<F: FnMut(&Value) -> Value> Ipc for Fake<F> {
        fn request(&mut self, req: Value) -> Value {
            let r = (self.reply)(&req);
            self.calls.push(req);
            r
        }
    }

    fn quick() -> Timing {
        Timing {
            poll_timeout: Duration::from_millis(400),
            poll_interval: Duration::from_millis(10),
            relaunch_after: Duration::from_millis(50),
        }
    }

    #[test]
    fn desktop_files_are_found_by_name_or_window_class_and_field_codes_go() {
        let d = tmp("lookup");
        desktop(&d, "my-term", "Name=My Terminal\nExec=my-term -e %f %F\n");
        assert_eq!(
            app_command("MY-TERM", std::slice::from_ref(&d)),
            Some(vec!["my-term".into(), "-e".into()])
        );
        desktop(
            &d,
            "special-browser",
            "StartupWMClass=Special-Browser-WM\nExec=browser-bin %u %U %k %c %i --profile default\n",
        );
        assert_eq!(
            app_command("special-browser-wm", std::slice::from_ref(&d)),
            Some(vec![
                "browser-bin".into(),
                "--profile".into(),
                "default".into()
            ])
        );
        assert_eq!(
            app_command("nonexistent-app", std::slice::from_ref(&d)),
            None
        );
        desktop(&d, "bad-quote", "Exec=bad-app \"unclosed quote %u\n");
        assert_eq!(app_command("bad-quote", std::slice::from_ref(&d)), None);
        assert!(clean_exec("bad-app \"unclosed quote").is_empty());
        assert_eq!(
            clean_exec(r#"sh -c "echo 'a b' \"q\"" x\ y"#),
            vec!["sh", "-c", "echo 'a b' \"q\"", "x y"]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_snapshot_saves_mapped_windows_with_an_app_and_a_failed_one_keeps_the_file() {
        let d = tmp("save");
        let file = d.join("session.json");
        let snapshot = json::parse(
            r#"{"id":1,"ok":true,"snapshot":{"outputs":[{"id":1,"camera":{"center":[500.0,600.0]}}],
            "elements":[
              {"id":[1,1],"state":"mapped","app_id":"demo-app","title":"Window 1","anchor":[10.0,20.0],"size":[100.0,100.0],"fullscreen":null},
              {"id":[1,2],"state":"unmapped","app_id":"demo-app","anchor":[0.0,0.0]},
              {"id":[1,3],"state":"mapped","app_id":null,"anchor":[0.0,0.0]},
              {"id":[1,4],"state":"mapped","app_id":"demo-app","title":"Window 2","anchor":[30.0,40.0],"size":[100.0,100.0],"fullscreen":null}]}}"#,
        )
        .unwrap();
        let mut ipc = Fake {
            calls: vec![],
            reply: |_: &Value| snapshot.clone(),
        };
        assert!(save_snapshot(&file, &mut ipc, 1, &mut None));
        let saved = json::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let windows = saved.get("windows").and_then(Value::as_array).unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].get("anchor").unwrap().to_json(), "[10,20]");
        assert_eq!(windows[1].get("anchor").unwrap().to_json(), "[30,40]");
        assert_eq!(
            saved.get("outputs").and_then(Value::as_array).unwrap()[0]
                .get("center")
                .unwrap()
                .to_json(),
            "[500,600]"
        );

        // demo-app has no desktop file: nothing to launch; with one whose command exists, there is
        let apps = d.join("apps");
        std::fs::create_dir_all(&apps).unwrap();
        assert!(!restorable(&file, std::slice::from_ref(&apps)));
        desktop(&apps, "demo-app", "Name=Demo\nExec=sh -c true\n");
        assert!(restorable(&file, std::slice::from_ref(&apps)));

        let mut failing = Fake {
            calls: vec![],
            reply: |_: &Value| json::parse(r#"{"ok":false}"#).unwrap(),
        };
        assert!(!save_snapshot(&file, &mut failing, 2, &mut None));
        let kept = json::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            kept.get("windows").and_then(Value::as_array).unwrap().len(),
            2,
            "untouched"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn windows_are_placed_in_saved_order_and_unknown_apps_skipped() {
        let d = tmp("restore");
        let apps = d.join("apps");
        std::fs::create_dir_all(&apps).unwrap();
        desktop(&apps, "demo-app", "Name=Demo App\nExec=demo-app-bin\n");
        let file = d.join("session.json");
        std::fs::write(
            &file,
            r#"{"windows":[
              {"app_id":"demo-app","title":"Win 1","anchor":[100.0,200.0],"size":[1920.0,1080.0],
               "maximized":{"anchor":[5.0,6.0],"size":[800.0,600.0]}},
              {"app_id":"demo-app","title":"Win 2","anchor":[2100.0,400.0],"size":[640.0,480.0],
               "maximized":null},
              {"app_id":"app-without-desktop","title":"Win 3","anchor":[50.0,50.0]}],
              "outputs":[{"id":1,"center":[1200.0,800.0]}]}"#,
        )
        .unwrap();
        let log_file = d.join("restore.log");
        let snapshot = json::parse(
            r#"{"ok":true,"snapshot":{"elements":[
              {"id":[1,101],"state":"mapped","app_id":"demo-app"},
              {"id":[1,102],"state":"mapped","app_id":"unknown-app"},
              {"id":[1,103],"state":"mapped","app_id":"demo-app"}],"outputs":[]}}"#,
        )
        .unwrap();
        // nothing is open before the launch; then the app's windows are
        let snapshots = std::cell::Cell::new(0);
        let mut ipc = Fake {
            calls: vec![],
            reply: |r: &Value| {
                if r.get("cmd").and_then(Value::as_str) == Some("snapshot") {
                    snapshots.set(snapshots.get() + 1);
                    if snapshots.get() == 1 {
                        json::parse(r#"{"ok":true,"snapshot":{"elements":[],"outputs":[]}}"#)
                            .unwrap()
                    } else {
                        snapshot.clone()
                    }
                } else {
                    json::parse(r#"{"ok":true}"#).unwrap()
                }
            },
        };
        let mut launched = Vec::new();
        restore(
            &file,
            std::slice::from_ref(&apps),
            &mut ipc,
            &mut |a, c| launched.push((a.to_string(), c.to_vec())),
            &log_file,
            quick(),
        );

        assert_eq!(
            launched,
            vec![("demo-app".to_string(), vec!["demo-app-bin".to_string()])]
        );
        assert!(
            std::fs::read_to_string(&log_file)
                .unwrap()
                .contains("Skip app-without-desktop: no desktop file found")
        );
        let moves: Vec<_> = ipc
            .calls
            .iter()
            .filter(|c| c.get("cmd").and_then(Value::as_str) == Some("move_element"))
            .collect();
        assert_eq!(moves.len(), 2);
        assert_eq!(moves[0].get("element").unwrap().to_json(), "[1,101]");
        assert_eq!(moves[0].get("to").unwrap().to_json(), "[100,200]");
        assert_eq!(moves[1].get("element").unwrap().to_json(), "[1,103]");
        assert_eq!(moves[1].get("to").unwrap().to_json(), "[2100,400]");
        // each window comes back at its size, the first maximized again (owner, 2026-10-31)
        let resizes: Vec<_> = ipc
            .calls
            .iter()
            .filter(|c| c.get("cmd").and_then(Value::as_str) == Some("resize_element"))
            .collect();
        assert_eq!(resizes.len(), 2);
        assert_eq!(resizes[0].get("element").unwrap().to_json(), "[1,101]");
        assert_eq!(resizes[0].get("size").unwrap().to_json(), "[1920,1080]");
        assert_eq!(
            resizes[0].get("maximized").unwrap().to_json(),
            r#"{"anchor":[5,6],"size":[800,600]}"#
        );
        assert_eq!(resizes[1].get("size").unwrap().to_json(), "[640,480]");
        assert_eq!(resizes[1].get("maximized"), Some(&Value::Null));
        let navs: Vec<_> = ipc
            .calls
            .iter()
            .filter(|c| c.get("cmd").and_then(Value::as_str) == Some("navigate"))
            .collect();
        assert_eq!(navs.len(), 1);
        assert_eq!(navs[0].get("output").and_then(Value::as_u64), Some(1));
        assert_eq!(
            navs[0].get("to").unwrap().to_json(),
            r#"{"canvas":[1200,800]}"#
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A window open before the restore (a browser a login opened) is never moved, and a saved
    /// place it covers now is not taken back: the restored window stays where it was placed.
    #[test]
    fn windows_open_before_the_restore_are_left_alone_and_not_covered() {
        let d = tmp("open-before");
        let apps = d.join("apps");
        std::fs::create_dir_all(&apps).unwrap();
        desktop(&apps, "term", "Name=Term\nExec=term-bin\n");
        desktop(&apps, "browser", "Name=Browser\nExec=browser-bin\n");
        let file = d.join("session.json");
        std::fs::write(
            &file,
            r#"{"windows":[
              {"app_id":"term","anchor":[-600,-1094],"size":[1237,721]},
              {"app_id":"term","anchor":[2000,0],"size":[800,600]}],"outputs":[]}"#,
        )
        .unwrap();
        let browser = r#"{"id":[1,7],"state":"mapped","app_id":"browser","anchor":[-622,-1105],"size":[1281,743]}"#;
        let old_term = r#"{"id":[1,8],"state":"mapped","app_id":"term","anchor":[5000,5000],"size":[800,600]}"#;
        let windows = std::cell::RefCell::new(vec![
            json::parse(browser).unwrap(),
            json::parse(old_term).unwrap(),
        ]);
        let next = std::cell::Cell::new(100u64);
        let mut ipc = Fake {
            calls: vec![],
            reply: |r: &Value| {
                if r.get("cmd").and_then(Value::as_str) == Some("snapshot") {
                    Value::obj([
                        ("ok", true.into()),
                        (
                            "snapshot",
                            Value::obj([("elements", Value::Arr(windows.borrow().clone()))]),
                        ),
                    ])
                } else {
                    Value::obj([("ok", true.into())])
                }
            },
        };
        restore(
            &file,
            std::slice::from_ref(&apps),
            &mut ipc,
            &mut |app, _| {
                next.set(next.get() + 1);
                windows.borrow_mut().push(Value::obj([
                    ("id", Value::Arr(vec![1u64.into(), next.get().into()])),
                    ("state", "mapped".into()),
                    ("app_id", app.into()),
                ]));
            },
            &d.join("log"),
            quick(),
        );
        let moves: Vec<String> = ipc
            .calls
            .iter()
            .filter(|c| c.get("cmd").and_then(Value::as_str) == Some("move_element"))
            .map(|c| {
                format!(
                    "{} {}",
                    c.get("element").unwrap().to_json(),
                    c.get("to").unwrap().to_json()
                )
            })
            .collect();
        // the first terminal's saved place is under the browser: kept where it opened; the
        // second goes back; neither the browser nor the terminal open before moves
        assert_eq!(moves, vec!["[1,102] [2000,0]".to_string()]);
        assert!(
            std::fs::read_to_string(d.join("log"))
                .unwrap()
                .contains("Keeping term (element [1, 101]) where it opened")
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Two windows saved over each other (Firefox, two pixels apart) do not come back stacked:
    /// the first takes its place, the second stays where the compositor opened it, free.
    #[test]
    fn windows_saved_over_each_other_do_not_come_back_stacked() {
        let d = tmp("stacked");
        let apps = d.join("apps");
        std::fs::create_dir_all(&apps).unwrap();
        desktop(&apps, "browser", "Name=Browser\nExec=browser-bin\n");
        let file = d.join("session.json");
        std::fs::write(
            &file,
            r#"{"windows":[
              {"app_id":"browser","anchor":[-7034,-2801],"size":[1900,1050]},
              {"app_id":"browser","anchor":[-7034,-2803],"size":[1900,1050]}],"outputs":[]}"#,
        )
        .unwrap();
        let windows = std::cell::RefCell::new(Vec::<Value>::new());
        let next = std::cell::Cell::new(100u64);
        let mut ipc = Fake {
            calls: vec![],
            reply: |r: &Value| {
                if r.get("cmd").and_then(Value::as_str) == Some("snapshot") {
                    Value::obj([
                        ("ok", true.into()),
                        (
                            "snapshot",
                            Value::obj([("elements", Value::Arr(windows.borrow().clone()))]),
                        ),
                    ])
                } else {
                    Value::obj([("ok", true.into())])
                }
            },
        };
        restore(
            &file,
            std::slice::from_ref(&apps),
            &mut ipc,
            &mut |app, _| {
                // a browser opens both its windows from one launch
                for _ in 0..2 {
                    next.set(next.get() + 1);
                    windows.borrow_mut().push(Value::obj([
                        ("id", Value::Arr(vec![1u64.into(), next.get().into()])),
                        ("state", "mapped".into()),
                        ("app_id", app.into()),
                    ]));
                }
            },
            &d.join("log"),
            quick(),
        );
        let moves: Vec<String> = ipc
            .calls
            .iter()
            .filter(|c| c.get("cmd").and_then(Value::as_str) == Some("move_element"))
            .map(|c| c.get("element").unwrap().to_json())
            .collect();
        assert_eq!(moves, vec!["[1,101]".to_string()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_terminal_is_launched_per_window_and_a_browser_once() {
        let d = tmp("relaunch");
        let apps = d.join("apps");
        std::fs::create_dir_all(&apps).unwrap();
        for name in ["term", "browser"] {
            desktop(&apps, name, &format!("Name={name}\nExec={name}-bin\n"));
        }
        let file = d.join("session.json");
        std::fs::write(
            &file,
            r#"{"windows":[{"app_id":"term","anchor":[0,0]},{"app_id":"term","anchor":[10,0]},
              {"app_id":"browser","anchor":[0,50]},{"app_id":"browser","anchor":[10,50]}],"outputs":[]}"#,
        )
        .unwrap();
        let windows = std::cell::RefCell::new(Vec::<Value>::new());
        let next = std::cell::Cell::new(200u64);
        let mut launches = Vec::new();
        let mut ipc = Fake {
            calls: vec![],
            reply: |r: &Value| {
                if r.get("cmd").and_then(Value::as_str) == Some("snapshot") {
                    Value::obj([
                        ("ok", true.into()),
                        (
                            "snapshot",
                            Value::obj([
                                ("elements", Value::Arr(windows.borrow().clone())),
                                ("outputs", Value::Arr(vec![])),
                            ]),
                        ),
                    ])
                } else {
                    Value::obj([("ok", true.into())])
                }
            },
        };
        restore(
            &file,
            std::slice::from_ref(&apps),
            &mut ipc,
            &mut |app, _| {
                launches.push(app.to_string());
                for _ in 0..if app == "term" { 1 } else { 2 } {
                    next.set(next.get() + 1);
                    windows.borrow_mut().push(Value::obj([
                        ("id", Value::Arr(vec![1u64.into(), next.get().into()])),
                        ("state", "mapped".into()),
                        ("app_id", app.into()),
                    ]));
                }
            },
            &d.join("log"),
            quick(),
        );
        launches.sort();
        assert_eq!(launches, vec!["browser", "term", "term"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn camera_zoom_is_saved_and_restored_with_round_trip() {
        let d = tmp("zoom-save");
        let file = d.join("session.json");
        let snapshot = json::parse(
            r#"{"id":1,"ok":true,"snapshot":{"outputs":[{"id":1,"camera":{"center":[500.0,600.0],"zoom":1.75}}],
            "elements":[]}}"#,
        )
        .unwrap();
        let mut ipc = Fake {
            calls: vec![],
            reply: |_: &Value| snapshot.clone(),
        };
        assert!(save_snapshot(&file, &mut ipc, 1, &mut None));
        let saved = json::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let output = &saved.get("outputs").and_then(Value::as_array).unwrap()[0];
        assert_eq!(output.get("center").unwrap().to_json(), "[500,600]");
        assert_eq!(output.get("zoom").unwrap().to_json(), "1.75");

        // Now restore this session file and check IPC navigate receives the zoom
        let apps = d.join("apps");
        std::fs::create_dir_all(&apps).unwrap();
        let log_file = d.join("restore.log");
        let mut nav_ipc = Fake {
            calls: vec![],
            reply: |_: &Value| json::parse(r#"{"ok":true}"#).unwrap(),
        };
        restore(
            &file,
            std::slice::from_ref(&apps),
            &mut nav_ipc,
            &mut |_, _| {},
            &log_file,
            quick(),
        );
        let navs: Vec<_> = nav_ipc
            .calls
            .iter()
            .filter(|c| c.get("cmd").and_then(Value::as_str) == Some("navigate"))
            .collect();
        assert_eq!(navs.len(), 1);
        assert_eq!(navs[0].get("output").and_then(Value::as_u64), Some(1));
        assert_eq!(navs[0].get("zoom").unwrap().to_json(), "1.75");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn fullscreen_window_is_restored_on_existing_screen_and_windowed_if_screen_gone() {
        let d = tmp("restore-fullscreen");
        let apps = d.join("apps");
        std::fs::create_dir_all(&apps).unwrap();
        desktop(&apps, "demo-app", "Name=Demo App\nExec=demo-app-bin\n");
        let file = d.join("session.json");
        std::fs::write(
            &file,
            r#"{"windows":[
              {"app_id":"demo-app","title":"Win 1","anchor":[100.0,200.0],"size":[1920.0,1080.0],
               "fullscreen":1,"maximized":null},
              {"app_id":"demo-app","title":"Win 2","anchor":[300.0,400.0],"size":[640.0,480.0],
               "fullscreen":2,"maximized":null}],
              "outputs":[{"id":1,"center":[1200.0,800.0],"zoom":1.0}]}"#,
        )
        .unwrap();
        let log_file = d.join("restore.log");
        let snapshot = json::parse(
            r#"{"ok":true,"snapshot":{"elements":[
              {"id":[1,101],"state":"mapped","app_id":"demo-app"},
              {"id":[1,102],"state":"mapped","app_id":"demo-app"}],
              "outputs":[{"id":1,"camera":{"center":[1200.0,800.0],"zoom":1.0}}]}}"#,
        )
        .unwrap();
        let snapshots = std::cell::Cell::new(0);
        let mut ipc = Fake {
            calls: vec![],
            reply: |r: &Value| {
                if r.get("cmd").and_then(Value::as_str) == Some("snapshot") {
                    snapshots.set(snapshots.get() + 1);
                    if snapshots.get() == 1 {
                        json::parse(
                            r#"{"ok":true,"snapshot":{"elements":[],"outputs":[{"id":1}]}}"#,
                        )
                        .unwrap()
                    } else {
                        snapshot.clone()
                    }
                } else {
                    json::parse(r#"{"ok":true}"#).unwrap()
                }
            },
        };
        let mut launched = Vec::new();
        restore(
            &file,
            std::slice::from_ref(&apps),
            &mut ipc,
            &mut |a, c| launched.push((a.to_string(), c.to_vec())),
            &log_file,
            quick(),
        );

        let fs_calls: Vec<_> = ipc
            .calls
            .iter()
            .filter(|c| c.get("cmd").and_then(Value::as_str) == Some("fullscreen_element"))
            .collect();
        // Only Win 1 (on output 1, which exists) should have fullscreen_element called.
        // Win 2 was on output 2 (which does NOT exist), so it comes back normal / windowed!
        assert_eq!(fs_calls.len(), 1);
        assert_eq!(fs_calls[0].get("element").unwrap().to_json(), "[1,101]");
        assert_eq!(fs_calls[0].get("output").and_then(Value::as_u64), Some(1));
        assert_eq!(fs_calls[0].get("fullscreen"), Some(&Value::Bool(true)));

        let log_content = std::fs::read_to_string(&log_file).unwrap();
        assert!(log_content.contains("Fullscreening demo-app (element [1, 101]) on output 1"));
        assert!(log_content.contains("Restoring demo-app (element [1, 102]) windowed: saved fullscreen output 2 is no longer connected"));

        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_log_time_is_a_date_and_a_time() {
        let t = timestamp();
        assert_eq!(t.len(), 19, "{t}");
        assert_eq!(&t[4..5], "-");
        assert_eq!(&t[13..14], ":");
    }

    #[test]
    fn two_snapshots_with_the_same_content_write_once() {
        let d = tmp("write-once");
        let file = d.join("session.json");
        let snapshot = json::parse(
            r#"{"id":1,"ok":true,"snapshot":{"outputs":[{"id":1,"camera":{"center":[500.0,600.0]}}],
            "elements":[{"id":[1,1],"state":"mapped","app_id":"demo-app","title":"Window 1","anchor":[10.0,20.0],"size":[100.0,100.0],"fullscreen":null}]}}"#,
        )
        .unwrap();
        let mut ipc = Fake {
            calls: vec![],
            reply: |_: &Value| snapshot.clone(),
        };
        let mut last = None;
        assert!(save_snapshot(&file, &mut ipc, 1, &mut last));
        let mtime1 = std::fs::metadata(&file).unwrap().modified().unwrap();

        std::thread::sleep(Duration::from_millis(20));
        assert!(save_snapshot(&file, &mut ipc, 2, &mut last));
        let mtime2 = std::fs::metadata(&file).unwrap().modified().unwrap();
        assert_eq!(
            mtime1, mtime2,
            "file was not rewritten when content did not change"
        );

        let different = json::parse(
            r#"{"id":3,"ok":true,"snapshot":{"outputs":[{"id":1,"camera":{"center":[500.0,600.0]}}],
            "elements":[{"id":[1,1],"state":"mapped","app_id":"demo-app","title":"Window 1","anchor":[99.0,99.0],"size":[100.0,100.0],"fullscreen":null}]}}"#,
        )
        .unwrap();
        let mut ipc_diff = Fake {
            calls: vec![],
            reply: |_: &Value| different.clone(),
        };
        std::thread::sleep(Duration::from_millis(20));
        assert!(save_snapshot(&file, &mut ipc_diff, 3, &mut last));
        let mtime3 = std::fs::metadata(&file).unwrap().modified().unwrap();
        assert_ne!(mtime2, mtime3, "file was rewritten when content changed");

        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stale_tmp_files_are_removed_at_start() {
        let d = tmp("clean-stale");
        let stale1 = d.join("session.json.tmp.12345");
        let stale2 = d.join("session.json.tmp.67890");
        let session = d.join("session.json");
        let other = d.join("other.tmp.123");
        std::fs::write(&stale1, "stale 1\n").unwrap();
        std::fs::write(&stale2, "stale 2\n").unwrap();
        std::fs::write(&session, "{}\n").unwrap();
        std::fs::write(&other, "other\n").unwrap();

        assert_eq!(clean_stale_tmp_files(&d), 2);
        assert!(!stale1.exists());
        assert!(!stale2.exists());
        assert!(session.exists());
        assert!(other.exists());

        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn session_restore_from_respects_env_and_config_bool_tokens() {
        assert_eq!(session_restore_from(None, None), Mode::Off);
        assert_eq!(
            session_restore_from(Some("off"), Some("SESSION_RESTORE=1")),
            Mode::Off
        );
        assert_eq!(
            session_restore_from(Some("yes"), Some("SESSION_RESTORE=0")),
            Mode::Always
        );
        assert_eq!(
            session_restore_from(None, Some("SESSION_RESTORE=NO\n")),
            Mode::Off
        );
        assert_eq!(session_restore_from(None, Some("OTHER=1\n")), Mode::Off);
        assert_eq!(
            session_restore_from(None, Some("SESSION_RESTORE=\"restart\"\n")),
            Mode::Restart
        );
        assert_eq!(session_restore_from(Some("Restart"), None), Mode::Restart);
    }

    /// A session with one window of an app that has a desktop file; whether it came back is
    /// whether that app was launched.
    fn launched_after(mode: Mode, saved_boot: Option<&str>, boot: Option<&str>) -> (bool, bool) {
        let d = tmp(&format!("boot-{mode:?}-{saved_boot:?}-{boot:?}"));
        let apps = d.join("apps");
        std::fs::create_dir_all(&apps).unwrap();
        desktop(&apps, "demo-app", "Name=Demo\nExec=sh -c true\n");
        let file = d.join("session.json");
        let id = saved_boot.map_or(String::new(), |b| format!(r#","boot_id":"{b}""#));
        std::fs::write(
            &file,
            format!(
                r#"{{"windows":[{{"app_id":"demo-app","anchor":[0,0],"size":[100,100]}}],"outputs":[]{id}}}"#
            ),
        )
        .unwrap();
        let mut launched = false;
        if may_restore(&file, mode, boot) {
            let mut ipc = Fake {
                calls: vec![],
                reply: |_: &Value| {
                    json::parse(r#"{"ok":true,"snapshot":{"elements":[]}}"#).unwrap()
                },
            };
            restore(
                &file,
                std::slice::from_ref(&apps),
                &mut ipc,
                &mut |_, _| launched = true,
                &d.join("restore.log"),
                quick(),
            );
        }
        let kept = file.exists();
        let _ = std::fs::remove_dir_all(&d);
        (launched, kept)
    }

    #[test]
    fn restart_mode_restores_only_a_snapshot_from_this_boot() {
        assert_eq!(
            launched_after(Mode::Restart, Some("boot-a"), Some("boot-a")),
            (true, true)
        );
        // after a reboot: nothing comes back and the old snapshot is gone
        assert_eq!(
            launched_after(Mode::Restart, Some("boot-a"), Some("boot-b")),
            (false, false)
        );
        // a snapshot saved before ids were: from before a reboot in restart mode
        assert_eq!(
            launched_after(Mode::Restart, None, Some("boot-a")),
            (false, false)
        );
        // this boot's id unknown: treated as a reboot
        assert_eq!(
            launched_after(Mode::Restart, Some("boot-a"), None),
            (false, false)
        );
        // true: every snapshot, with an id or without
        assert_eq!(
            launched_after(Mode::Always, None, Some("boot-a")),
            (true, true)
        );
        assert_eq!(
            launched_after(Mode::Always, Some("boot-a"), Some("boot-b")),
            (true, true)
        );
    }

    #[test]
    fn a_snapshot_records_this_boot() {
        let d = tmp("boot-id");
        let file = d.join("session.json");
        let mut ipc = Fake {
            calls: vec![],
            reply: |_: &Value| {
                json::parse(r#"{"ok":true,"snapshot":{"elements":[],"outputs":[]}}"#).unwrap()
            },
        };
        assert!(save_snapshot(&file, &mut ipc, 1, &mut None));
        let boot = boot_id().expect("/proc/sys/kernel/random/boot_id");
        assert!(may_restore(&file, Mode::Restart, Some(&boot)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn audit_config_session_restore_last_line_wins() {
        assert_eq!(
            session_restore_from(
                None,
                Some("SESSION_RESTORE=\"false\"\nSESSION_RESTORE=\"true\"\n"),
            ),
            Mode::Always
        );
    }

    #[test]
    fn watch_subscribes_sleeps_when_idle_coalesces_events_and_keeps_snapshot_on_eof() {
        use std::os::unix::net::UnixListener;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let d = tmp("watch-subscribe");
        let sock = d.join("shell.sock");
        let file = d.join("session.json");
        let listener = UnixListener::bind(&sock).unwrap();

        let snap1 = r#"{"id":1,"ok":true,"snapshot":{"outputs":[{"id":1,"camera":{"center":[100.0,200.0],"zoom":1.0}}],"elements":[{"id":[1,1],"state":"mapped","app_id":"demo","title":"A","anchor":[10.0,20.0],"size":[800.0,600.0],"fullscreen":null,"maximized":false}]}}"#;
        let snap2 = r#"{"id":2,"ok":true,"snapshot":{"outputs":[{"id":1,"camera":{"center":[300.0,400.0],"zoom":1.0}}],"elements":[{"id":[1,1],"state":"mapped","app_id":"demo","title":"B","anchor":[50.0,60.0],"size":[800.0,600.0],"fullscreen":null,"maximized":false}]}}"#;

        let connects = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let connects_s = connects.clone();
        let requests_s = requests.clone();

        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            connects_s.fetch_add(1, Ordering::SeqCst);
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);

            // 1. Initial subscribe request -> returns initial snapshot.
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let req1 = json::parse(line.trim()).unwrap();
            assert_eq!(req1.get("cmd").and_then(Value::as_str), Some("subscribe"));
            requests_s.fetch_add(1, Ordering::SeqCst);
            writeln!(writer, "{snap1}").unwrap();

            // 2. Stay idle for 4x interval and emit non-session events: watcher must NOT poll.
            writeln!(
                writer,
                r#"{{"event":"focus","element":[1,1],"generation":2}}"#
            )
            .unwrap();
            writeln!(
                writer,
                r#"{{"event":"lock","locked":false,"generation":3}}"#
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(200));
            reader
                .get_ref()
                .set_read_timeout(Some(Duration::from_millis(10)))
                .unwrap();
            line.clear();
            let idle_read = reader.read_line(&mut line);
            assert!(
                idle_read.is_err(),
                "idle watcher sent unexpected request: {line:?}"
            );

            // 3. Burst of 10 session-changing events -> watcher coalesces into 1 snapshot on same socket.
            for g in 4..14 {
                writeln!(
                    writer,
                    r#"{{"event":"element_changed","element":{{"id":[1,1]}},"generation":{g}}}"#
                )
                .unwrap();
            }
            reader
                .get_ref()
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let req2 = json::parse(line.trim()).unwrap();
            assert_eq!(req2.get("cmd").and_then(Value::as_str), Some("snapshot"));
            assert_eq!(req2.get("id").and_then(Value::as_u64), Some(2));
            requests_s.fetch_add(1, Ordering::SeqCst);
            // Send an interleaved event ahead of the reply to verify request_snapshot_on skips it.
            writeln!(
                writer,
                r#"{{"event":"focus","element":[1,1],"generation":14}}"#
            )
            .unwrap();
            writeln!(writer, "{snap2}").unwrap();

            // Wait briefly for the watcher to finish writing snap2 before simulating shutdown EOF.
            std::thread::sleep(Duration::from_millis(40));
            // 4. Emit element_removed (shutdown teardown) and immediately close socket.
            writeln!(
                writer,
                r#"{{"event":"element_removed","element":[1,1],"generation":15}}"#
            )
            .unwrap();
            drop(writer);
            drop(reader);
        });

        let code = watch_at(
            &sock,
            &file,
            Duration::from_millis(50),
            Duration::from_secs(2),
            || true,
        );
        server.join().unwrap();
        assert_eq!(
            code,
            ExitCode::FAILURE,
            "exits non-zero when compositor closes"
        );
        assert_eq!(
            connects.load(Ordering::SeqCst),
            1,
            "one persistent connection"
        );
        assert_eq!(
            requests.load(Ordering::SeqCst),
            2,
            "initial subscribe + one coalesced snapshot"
        );
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(
            saved.contains(r#""title":"B""#),
            "coalesced snapshot saved and preserved across shutdown EOF: {saved}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn watch_stops_and_removes_file_when_disabled_before_save() {
        use std::os::unix::net::UnixListener;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let d = tmp("watch-disable");
        let sock = d.join("shell.sock");
        let file = d.join("session.json");
        let listener = UnixListener::bind(&sock).unwrap();
        let on = Arc::new(AtomicBool::new(true));
        let on_s = on.clone();

        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            writeln!(
                writer,
                r#"{{"id":1,"ok":true,"snapshot":{{"outputs":[],"elements":[]}}}}"#
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(20));
            on_s.store(false, Ordering::SeqCst);
            writeln!(
                writer,
                r#"{{"event":"output_changed","output":{{"id":1}},"generation":2}}"#
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(120));
        });

        let code = watch_at(
            &sock,
            &file,
            Duration::from_millis(30),
            Duration::from_secs(1),
            || on.load(Ordering::SeqCst),
        );
        server.join().unwrap();
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(!file.exists(), "session file removed when disabled");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn watch_gives_up_when_socket_is_absent() {
        let d = tmp("watch-missing");
        let sock = d.join("missing.sock");
        let file = d.join("session.json");
        let code = watch_at(
            &sock,
            &file,
            Duration::from_millis(5),
            Duration::from_millis(20),
            || true,
        );
        assert_eq!(code, ExitCode::FAILURE);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    #[ignore = "measurement; run in release with --ignored --nocapture"]
    fn bench_watch_idle_hour_cost() {
        use infynitae_core::geom::{LocalPoint, LocalRect, LocalSize};
        use infynitae_core::navigation::PersistedCameras;
        use infynitae_core::output::{OutputDescriptor, OutputKey, Transform};
        use infynitae_core::snapshot::{
            InputRegion, SnapshotSurface, SurfaceKey, SurfaceRole, SurfaceTree,
        };
        use std::num::NonZeroU64;
        use std::os::unix::net::UnixListener;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };

        let d = tmp("watch-bench");
        let sock = d.join("shell.sock");
        let cfg = d.join("config");
        let session = d.join("session.json");
        std::fs::write(&cfg, "SESSION_RESTORE=\"true\"\n").unwrap();

        let woke = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let woke_s = woke.clone();
        let stop_s = stop.clone();
        let sock_s = sock.clone();
        let (tx_ready, rx_ready) = std::sync::mpsc::channel::<()>();
        let srv_thread = std::thread::spawn(move || {
            let (mut core, _input, shell_port, mut out_tok) =
                infynitae_core::Core::new(PersistedCameras::default());
            let desc = OutputDescriptor {
                key: OutputKey {
                    device: "bench".into(),
                    connector: "DP-1".into(),
                    make: "Bench".into(),
                    model: "Monitor".into(),
                    serial: None,
                },
                mode: (1920, 1080),
                transform: Transform::Normal,
                scale_120: 120,
                refresh_mhz: 60_000,
            };
            let _ = core.output_connected(&mut out_tok, desc).unwrap();
            for i in 1..=10u64 {
                let id = core.toplevel_created();
                let title = format!("Window {i}");
                let app = format!("app-{i}");
                let _ = core.toplevel_metadata(id, Some(&title), Some(&app));
                let unmapped = SurfaceTree {
                    geometry: LocalRect {
                        loc: LocalPoint { x: 0, y: 0 },
                        size: LocalSize { w: 0, h: 0 },
                    },
                    surfaces: vec![SnapshotSurface {
                        key: SurfaceKey::from_raw(NonZeroU64::new(i).unwrap()),
                        role: SurfaceRole::Root,
                        size: LocalSize { w: 0, h: 0 },
                        mapped: false,
                        input: InputRegion::Infinite,
                        frame_requested: false,
                    }],
                };
                let _ = core.toplevel_committed(id, unmapped).unwrap();
                let tree = SurfaceTree {
                    geometry: LocalRect {
                        loc: LocalPoint { x: 0, y: 0 },
                        size: LocalSize { w: 800, h: 600 },
                    },
                    surfaces: vec![SnapshotSurface {
                        key: SurfaceKey::from_raw(NonZeroU64::new(i).unwrap()),
                        role: SurfaceRole::Root,
                        size: LocalSize { w: 800, h: 600 },
                        mapped: true,
                        input: InputRegion::Infinite,
                        frame_requested: false,
                    }],
                };
                let _ = core.toplevel_committed(id, tree).unwrap();
            }
            let listener = UnixListener::bind(&sock_s).unwrap();
            let (tx_wake, rx_wake) = std::sync::mpsc::channel::<()>();
            let mut server = infynitae_ipc::ShellServer::new(
                shell_port,
                Arc::new(move || {
                    woke_s.fetch_add(1, Ordering::Relaxed);
                    let _ = tx_wake.send(());
                }),
            );
            server.listen(listener, sock_s, Box::new(|_| true));
            let _ = tx_ready.send(());
            while !stop_s.load(Ordering::Acquire) {
                let _ = rx_wake.recv_timeout(Duration::from_millis(5));
                let _ = server.service(&mut core);
            }
        });
        rx_ready.recv().unwrap();

        // Measure 30 runs of 240 idle polls (1 hour at 15 s interval) with old polling path
        let mut old_ms = Vec::with_capacity(30);
        let mut last = None;
        for _ in 0..30 {
            let w0 = woke.load(Ordering::Relaxed);
            let t0 = Instant::now();
            for id in 1..=240u64 {
                let text = std::fs::read_to_string(&cfg).ok();
                assert_ne!(session_restore_from(None, text.as_deref()), Mode::Off);
                let reply = crate::msg::request_at(&sock, &req(id, "snapshot", []));
                assert!(save_snapshot_reply(&session, &reply, &mut last));
            }
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            let dw = woke.load(Ordering::Relaxed) - w0;
            if old_ms.is_empty() {
                println!("old 1h (240 polls): server_wakes={dw}, thread_spawns=480");
            }
            old_ms.push(dt);
        }
        old_ms.sort_by(f64::total_cmp);
        let med = old_ms[old_ms.len() / 2];
        let iqr = old_ms[old_ms.len() * 3 / 4] - old_ms[old_ms.len() / 4];
        println!(
            "old 1h (240 idle polls, n=30): median={med:.3} ms, IQR={iqr:.3} ms, range={:.3}-{:.3} ms",
            old_ms[0],
            old_ms[old_ms.len() - 1]
        );

        // New subscriber path: connect once, measure wakes/requests over 200 ms idle
        let (writer, mut reader, initial) =
            connect_subscribe(&sock, Duration::from_secs(2)).unwrap();
        let mut last_new = None;
        assert!(save_snapshot_reply(&session, &initial, &mut last_new));
        let w_idle0 = woke.load(Ordering::Relaxed);
        reader
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let mut buf = String::new();
        let r = reader.read_line(&mut buf);
        assert!(r.is_err(), "no events while idle");
        let w_idle = woke.load(Ordering::Relaxed) - w_idle0;
        println!("new idle: server_wakes={w_idle}, poll_requests=0, thread_spawns=0");
        drop(writer);
        drop(reader);

        stop.store(true, Ordering::Release);
        srv_thread.join().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}
