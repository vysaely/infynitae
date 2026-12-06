//! One window: started again, it focuses the open one through the compositor's shell socket
//! (`$XDG_RUNTIME_DIR/infynitae/shell.sock`, the one `infynitae msg` talks to) and exits.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const APP_ID: &str = "infynitae-tasks";

/// How long the compositor has to answer.
const TIMEOUT: Duration = Duration::from_secs(2);

pub fn shell_socket() -> Option<PathBuf> {
    let run = std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty())?;
    Some(PathBuf::from(run).join("infynitae/shell.sock"))
}

/// The `[instance, element]` id of a window of this app in a `snapshot` reply.
pub fn find_window(reply: &Value) -> Option<Value> {
    reply
        .get("snapshot")?
        .get("elements")?
        .as_array()?
        .iter()
        .find(|e| e.get("app_id").and_then(Value::as_str) == Some(APP_ID))?
        .get("id")
        .cloned()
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

/// Focuses an open window of this app; false when there is none or no compositor answers
/// (another compositor, or none), and the caller opens a window.
pub fn focus_open_window(socket: &Path) -> bool {
    let Ok(reply) = request(socket, &json!({"id": 1, "cmd": "snapshot"})) else {
        return false;
    };
    let Some(element) = find_window(&reply) else {
        return false;
    };
    request(
        socket,
        &json!({"id": 2, "cmd": "focus", "element": element}),
    )
    .is_ok_and(|r| r.get("ok") == Some(&Value::Bool(true)))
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
}
