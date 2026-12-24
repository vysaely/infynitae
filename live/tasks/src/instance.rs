//! One window: started again, it focuses the open one through the compositor's shell socket
//! (`$XDG_RUNTIME_DIR/infynitae/shell.sock`, the one `infynitae msg` talks to) and exits. With
//! `--page` it first tells the open window which page to show, over a socket of its own.

use infynitae_settings::pages::Page;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const APP_ID: &str = "infynitae-tasks";
pub const SETTINGS_APP_ID: &str = "infynitae-settings";

/// Which standalone window is open: System Monitor (`Tasks`) or `Settings`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowMode {
    Tasks,
    Settings,
}

impl WindowMode {
    pub fn app_id(self) -> &'static str {
        match self {
            WindowMode::Tasks => APP_ID,
            WindowMode::Settings => SETTINGS_APP_ID,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            WindowMode::Tasks => "System Monitor",
            WindowMode::Settings => "Settings",
        }
    }

    pub fn default_page(self) -> Page {
        match self {
            WindowMode::Tasks => Page::Processes,
            WindowMode::Settings => Page::Appearance,
        }
    }

    pub fn for_page(page: Page) -> Self {
        if page.is_task() {
            WindowMode::Tasks
        } else {
            WindowMode::Settings
        }
    }

    pub fn includes(self, page: Page) -> bool {
        Self::for_page(page) == self
    }
}

/// How long the compositor has to answer.
const TIMEOUT: Duration = Duration::from_secs(2);

pub fn shell_socket() -> Option<PathBuf> {
    let run = std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty())?;
    Some(PathBuf::from(run).join("infynitae/shell.sock"))
}

/// Where an open window of `mode` takes the page a later `--page` asks for.
pub fn page_socket_for(mode: WindowMode) -> Option<PathBuf> {
    let run = std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty())?;
    let name = match mode {
        WindowMode::Tasks => "infynitae/tasks-page.sock",
        WindowMode::Settings => "infynitae/settings-page.sock",
    };
    Some(PathBuf::from(run).join(name))
}

/// Where an open Tasks window takes the page a later `--page` asks for.
#[allow(dead_code)]
pub fn page_socket() -> Option<PathBuf> {
    page_socket_for(WindowMode::Tasks)
}

/// Tells the open window to show `page`; false when no window listens.
pub fn send_page(socket: &Path, page: Page) -> bool {
    UnixStream::connect(socket)
        .and_then(|mut s| {
            s.set_write_timeout(Some(TIMEOUT))?;
            s.write_all(format!("{}\n", page.id()).as_bytes())
        })
        .is_ok()
}

/// Listens for later `--page` starts. A socket file nobody answers on is left from a window
/// that ended without removing it, and is replaced.
pub fn listen(socket: &Path) -> std::io::Result<UnixListener> {
    if UnixStream::connect(socket).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            "another task manager window takes --page",
        ));
    }
    match std::fs::remove_file(socket) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let listener = UnixListener::bind(socket)?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// The page a later start sent, from its one line; none from a window's `listen` that only
/// looked whether another window listens.
pub fn read_page(stream: UnixStream) -> Result<Option<Page>, String> {
    let failed = |e: std::io::Error| format!("Could not read the page asked for: {e}");
    stream.set_nonblocking(false).map_err(failed)?;
    stream.set_read_timeout(Some(TIMEOUT)).map_err(failed)?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(failed)?;
    match line.trim() {
        "" => Ok(None),
        id => Page::from_id(id)
            .map(Some)
            .ok_or_else(|| format!("No page is called {id}")),
    }
}

/// The `[instance, element]` id of a window with `app_id` in a `snapshot` reply.
pub fn find_window_for(reply: &Value, app_id: &str) -> Option<Value> {
    reply
        .get("snapshot")?
        .get("elements")?
        .as_array()?
        .iter()
        .find(|e| e.get("app_id").and_then(Value::as_str) == Some(app_id))?
        .get("id")
        .cloned()
}

/// The `[instance, element]` id of a Tasks window in a `snapshot` reply.
#[allow(dead_code)]
pub fn find_window(reply: &Value) -> Option<Value> {
    find_window_for(reply, APP_ID)
}

fn request(socket: &Path, req: &Value) -> std::io::Result<Value> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.write_all(format!("{req}\n").as_bytes())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str(line.trim()).map_err(std::io::Error::other)
}

/// Focuses an open window of `mode`; false when there is none or no compositor answers.
pub fn focus_open_window_for(socket: &Path, mode: WindowMode) -> bool {
    let Ok(reply) = request(socket, &json!({"id": 1, "cmd": "snapshot"})) else {
        return false;
    };
    let Some(element) = find_window_for(&reply, mode.app_id()) else {
        return false;
    };
    request(
        socket,
        &json!({"id": 2, "cmd": "focus", "element": element}),
    )
    .is_ok_and(|r| r.get("ok") == Some(&Value::Bool(true)))
}

/// Focuses an open Tasks window; false when there is none or no compositor answers
/// (another compositor, or none), and the caller opens a window.
#[allow(dead_code)]
pub fn focus_open_window(socket: &Path) -> bool {
    focus_open_window_for(socket, WindowMode::Tasks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn finds_its_window_in_a_snapshot() {
        let reply: Value = serde_json::from_str(
            r#"{"ok":true,"snapshot":{"outputs":[{"id":2}],"elements":[
                {"id":[10,3],"app_id":"kitty","title":"~"},
                {"id":[10,5],"app_id":null,"title":""},
                {"id":[10,7],"app_id":"infynitae-tasks","title":"Tasks"}]}}"#,
        )
        .unwrap();
        assert_eq!(find_window(&reply), Some(json!([10, 7])));
        let none: Value = serde_json::from_str(r#"{"ok":false,"error":"locked"}"#).unwrap();
        assert_eq!(find_window(&none), None);
    }

    /// A stand-in for the compositor's socket: answers the snapshot, then records the focus.
    #[test]
    fn asks_the_compositor_to_focus_the_open_window() {
        let dir = std::env::temp_dir().join(format!("infynitae_tasks_sock_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shell.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for reply in [
                r#"{"id":1,"ok":true,"snapshot":{"elements":[{"id":[4,9],"app_id":"infynitae-tasks"}]}}"#,
                r#"{"id":2,"ok":true}"#,
            ] {
                let (mut s, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&s).read_line(&mut line).unwrap();
                asked.push(serde_json::from_str::<Value>(&line).unwrap());
                s.write_all(format!("{reply}\n").as_bytes()).unwrap();
            }
            asked
        });
        assert!(focus_open_window(&path));
        let asked = server.join().unwrap();
        assert_eq!(asked[0]["cmd"], "snapshot");
        assert_eq!(asked[1]["cmd"], "focus");
        assert_eq!(asked[1]["element"], json!([4, 9]));
        assert!(!focus_open_window(&dir.join("missing.sock")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_later_start_hands_its_page_to_the_open_window() {
        let dir = std::env::temp_dir().join(format!("infynitae_tasks_page_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("infynitae/tasks-page.sock");
        assert!(!send_page(&path, Page::Windows));
        // a window that ended left its socket file behind. A datagram socket stands in for it: a
        // closed listener's copy can live on for a moment in a child another test is starting
        // (between its fork and exec), and a connect to it would then succeed
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        drop(std::os::unix::net::UnixDatagram::bind(&path).unwrap());
        assert!(path.exists());
        let listener = listen(&path).unwrap();
        assert_eq!(
            listen(&path).unwrap_err().kind(),
            std::io::ErrorKind::AddrInUse
        );
        assert!(send_page(&path, Page::Windows));
        // first the third listen's look, then the page
        let (stream, _) = listener.accept().unwrap();
        assert_eq!(read_page(stream), Ok(None));
        let (stream, _) = listener.accept().unwrap();
        assert_eq!(read_page(stream), Ok(Some(Page::Windows)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn window_mode_routes_tasks_and_settings_to_distinct_app_ids() {
        assert_eq!(WindowMode::for_page(Page::Processes), WindowMode::Tasks);
        assert_eq!(WindowMode::for_page(Page::Performance), WindowMode::Tasks);
        assert_eq!(WindowMode::for_page(Page::Startup), WindowMode::Tasks);
        assert_eq!(WindowMode::for_page(Page::History), WindowMode::Tasks);
        assert_eq!(WindowMode::for_page(Page::Appearance), WindowMode::Settings);
        assert_eq!(WindowMode::for_page(Page::Services), WindowMode::Settings);
        assert_ne!(WindowMode::Tasks.app_id(), WindowMode::Settings.app_id());
    }
}
