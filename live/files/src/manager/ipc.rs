//! Single-instance Unix domain socket IPC (`$XDG_RUNTIME_DIR/infynitae/files.sock`) for routing
//! `--tab <path>`, `--select <path>`, and default invocations into an already-running standalone
//! file manager window without spawning duplicates.

use crate::places::file_uri_to_path;
use crate::portal::protocol::path_to_file_uri;
use crate::text_input::normalize_lexical;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_RESPONSE_BYTES: usize = 4 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IpcRequest {
    OpenTab { path: Option<PathBuf> },
    Select { path: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum WireRequest {
    OpenTab {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
    },
    Select {
        uri: String,
    },
}

impl IpcRequest {
    fn to_wire(&self) -> WireRequest {
        match self {
            Self::OpenTab { path } => WireRequest::OpenTab {
                uri: path.as_deref().map(path_to_file_uri),
            },
            Self::Select { path } => WireRequest::Select {
                uri: path_to_file_uri(path),
            },
        }
    }

    fn from_wire(wire: WireRequest) -> Result<Self, String> {
        match wire {
            WireRequest::OpenTab { uri } => match uri {
                Some(raw) => {
                    let path =
                        file_uri_to_path(&raw).ok_or_else(|| format!("invalid file URI: {raw}"))?;
                    Ok(Self::OpenTab { path: Some(path) })
                }
                None => Ok(Self::OpenTab { path: None }),
            },
            WireRequest::Select { uri } => {
                let path =
                    file_uri_to_path(&uri).ok_or_else(|| format!("invalid file URI: {uri}"))?;
                Ok(Self::Select { path })
            }
        }
    }
}

#[derive(Debug)]
pub enum BindError {
    AlreadyRunning,
    Io(io::Error),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Delivered,
    NoLiveInstance,
    Rejected(String),
}

/// Resolves the default single-instance socket path (`$XDG_RUNTIME_DIR/infynitae/files.sock`).
pub fn default_socket_path() -> Option<PathBuf> {
    resolve_socket_path(std::env::var_os("XDG_RUNTIME_DIR").as_deref())
}

pub fn resolve_socket_path(runtime_dir: Option<&OsStr>) -> Option<PathBuf> {
    let dir = runtime_dir.filter(|s| !s.is_empty())?;
    Some(PathBuf::from(dir).join("infynitae/files.sock"))
}

/// Resolves a relative path against `cwd` and normalizes lexical `.` / `..` components so the
/// server instance receives an unambiguous absolute path regardless of its own working directory.
pub fn absolutize_path(path: PathBuf, cwd: Option<&Path>) -> PathBuf {
    let full = if path.is_absolute() {
        path
    } else if let Some(base) = cwd {
        base.join(path)
    } else {
        path
    };
    normalize_lexical(&full)
}

fn is_socket_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket())
}

/// Removes a stale socket file when no live listener accepts connections on it.
/// Never removes regular files, symlinks, or directories.
pub fn remove_stale_socket(path: &Path) -> io::Result<bool> {
    if !is_socket_file(path) {
        return Ok(false);
    }
    match UnixStream::connect(path) {
        Ok(_) => Ok(false),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
            ) =>
        {
            match fs::remove_file(path) {
                Ok(()) => Ok(true),
                Err(rm) if rm.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(rm) => Err(rm),
            }
        }
        Err(e) => Err(e),
    }
}

/// Non-blocking single-instance Unix socket server integrated into `calloop` via `AsFd`.
pub struct IpcServer {
    listener: UnixListener,
    path: PathBuf,
    inode: Option<(u64, u64)>,
}

impl IpcServer {
    pub fn bind(path: PathBuf) -> Result<Self, BindError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(BindError::Io)?;
            }
        }

        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                if !is_socket_file(&path) {
                    return Err(BindError::Io(e));
                }
                match UnixStream::connect(&path) {
                    Ok(_) => return Err(BindError::AlreadyRunning),
                    Err(ce)
                        if matches!(
                            ce.kind(),
                            io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                        ) =>
                    {
                        let _ = fs::remove_file(&path);
                        UnixListener::bind(&path).map_err(BindError::Io)?
                    }
                    Err(ce) => return Err(BindError::Io(ce)),
                }
            }
            Err(e) => return Err(BindError::Io(e)),
        };

        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        listener.set_nonblocking(true).map_err(BindError::Io)?;
        let inode = fs::symlink_metadata(&path).ok().map(|m| (m.dev(), m.ino()));
        Ok(Self {
            listener,
            path,
            inode,
        })
    }

    /// Accepts all currently queued connections, replies to each, and returns decoded requests.
    pub fn accept_pending(&self) -> Vec<IpcRequest> {
        let mut requests = Vec::new();
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Some(req) = handle_client(stream) {
                        requests.push(req);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        requests
    }
}

impl AsFd for IpcServer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.listener.as_fd()
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        // Only remove the socket path if it still points to the inode this instance bound.
        if let Some(expected) = self.inode {
            if let Ok(meta) = fs::symlink_metadata(&self.path) {
                if meta.file_type().is_socket() && (meta.dev(), meta.ino()) == expected {
                    let _ = fs::remove_file(&self.path);
                }
            }
        }
    }
}

fn handle_client(mut stream: UnixStream) -> Option<IpcRequest> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let mut line = String::new();
    {
        let mut reader = BufReader::new((&stream).take(MAX_REQUEST_BYTES as u64));
        if reader.read_line(&mut line).is_err() {
            return None;
        }
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        // Silent probe (e.g. liveness check from another starting instance).
        return None;
    }

    let decoded = serde_json::from_str::<WireRequest>(trimmed)
        .map_err(|e| format!("invalid IPC request: {e}"))
        .and_then(IpcRequest::from_wire);

    match decoded {
        Ok(req) => {
            let _ = write_response(
                &mut stream,
                &IpcResponse {
                    ok: true,
                    error: None,
                },
            );
            Some(req)
        }
        Err(err) => {
            let _ = write_response(
                &mut stream,
                &IpcResponse {
                    ok: false,
                    error: Some(err),
                },
            );
            None
        }
    }
}

fn write_response(stream: &mut UnixStream, resp: &IpcResponse) -> io::Result<()> {
    let mut line = serde_json::to_string(resp).map_err(io::Error::other)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()
}

/// Sends one request to an already-running instance if one answers on `socket_path`.
/// Cleans up a stale socket file if the listener is dead.
pub fn try_send(socket_path: &Path, req: &IpcRequest) -> SendOutcome {
    let mut stream = match UnixStream::connect(socket_path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
            let _ = remove_stale_socket(socket_path);
            return SendOutcome::NoLiveInstance;
        }
        Err(_) => return SendOutcome::NoLiveInstance,
    };

    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let Ok(mut payload) = serde_json::to_string(&req.to_wire()) else {
        return SendOutcome::Rejected("failed to serialize IPC request".to_string());
    };
    payload.push('\n');

    if stream.write_all(payload.as_bytes()).is_err() || stream.flush().is_err() {
        let _ = remove_stale_socket(socket_path);
        return SendOutcome::NoLiveInstance;
    }

    let mut reply_line = String::new();
    let read_res = {
        let mut reader = BufReader::new((&stream).take(MAX_RESPONSE_BYTES as u64));
        reader.read_line(&mut reply_line)
    };
    if read_res.is_err() || reply_line.trim().is_empty() {
        let _ = remove_stale_socket(socket_path);
        return SendOutcome::NoLiveInstance;
    }

    match serde_json::from_str::<IpcResponse>(reply_line.trim()) {
        Ok(resp) if resp.ok => SendOutcome::Delivered,
        Ok(resp) => SendOutcome::Rejected(
            resp.error
                .unwrap_or_else(|| "request rejected by running instance".to_string()),
        ),
        Err(e) => SendOutcome::Rejected(format!("invalid IPC reply: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    static TEST_ID: AtomicUsize = AtomicUsize::new(1);

    struct TestSockDir(PathBuf);

    impl TestSockDir {
        fn new(label: &str) -> Self {
            let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
            // Keep path short so sockaddr_un's 108-byte sun_path limit is never approached.
            let path =
                std::env::temp_dir().join(format!("inf-ipc-{label}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn sock(&self) -> PathBuf {
            self.0.join("files.sock")
        }
    }

    impl Drop for TestSockDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn resolves_default_socket_path_from_runtime_dir() {
        assert_eq!(
            resolve_socket_path(Some(OsStr::new("/run/user/1000"))),
            Some(PathBuf::from("/run/user/1000/infynitae/files.sock"))
        );
        assert_eq!(resolve_socket_path(Some(OsStr::new(""))), None);
        assert_eq!(resolve_socket_path(None), None);
    }

    #[test]
    fn roundtrips_open_tab_and_select_requests_including_spaces() {
        let dir = TestSockDir::new("rt");
        let sock = dir.sock();
        let server = IpcServer::bind(sock.clone()).expect("bind server");

        let sock_client = sock.clone();
        let sender = thread::spawn(move || {
            let r1 = try_send(
                &sock_client,
                &IpcRequest::OpenTab {
                    path: Some(PathBuf::from("/tmp/my folder/sub dir")),
                },
            );
            let r2 = try_send(
                &sock_client,
                &IpcRequest::Select {
                    path: PathBuf::from("/tmp/my folder/report #1.pdf"),
                },
            );
            let r3 = try_send(&sock_client, &IpcRequest::OpenTab { path: None });
            (r1, r2, r3)
        });

        let mut received = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while received.len() < 3 && std::time::Instant::now() < deadline {
            received.extend(server.accept_pending());
            if received.len() < 3 {
                thread::sleep(Duration::from_millis(5));
            }
        }

        let (r1, r2, r3) = sender.join().expect("client thread");
        assert_eq!(r1, SendOutcome::Delivered);
        assert_eq!(r2, SendOutcome::Delivered);
        assert_eq!(r3, SendOutcome::Delivered);
        assert_eq!(
            received,
            vec![
                IpcRequest::OpenTab {
                    path: Some(PathBuf::from("/tmp/my folder/sub dir")),
                },
                IpcRequest::Select {
                    path: PathBuf::from("/tmp/my folder/report #1.pdf"),
                },
                IpcRequest::OpenTab { path: None },
            ]
        );

        // A second bind while the first server is live must report AlreadyRunning without
        // unlinking the live socket.
        assert!(matches!(
            IpcServer::bind(sock.clone()),
            Err(BindError::AlreadyRunning)
        ));
        assert!(sock.exists());

        // Dropping the owning server cleans up its socket file.
        drop(server);
        assert!(!sock.exists());
    }

    #[test]
    fn recovers_from_stale_socket_without_deleting_regular_files() {
        let dir = TestSockDir::new("stale");
        let sock = dir.sock();

        // Create a real Unix socket and drop the listener without unlinking to simulate a crash.
        let dead = UnixListener::bind(&sock).expect("bind dead socket");
        drop(dead);
        assert!(is_socket_file(&sock));

        // Client sees ConnectionRefused, cleans up the stale socket, and reports NoLiveInstance.
        let outcome = try_send(&sock, &IpcRequest::OpenTab { path: None });
        assert_eq!(outcome, SendOutcome::NoLiveInstance);
        assert!(!sock.exists());

        // Also test IpcServer::bind directly recovering from a stale socket.
        let dead2 = UnixListener::bind(&sock).expect("bind dead socket 2");
        drop(dead2);
        let recovered = IpcServer::bind(sock.clone()).expect("bind recovers stale socket");
        assert!(is_socket_file(&sock));
        drop(recovered);

        // Regular files at the socket path must never be unlinked.
        let reg = dir.0.join("not-a-socket");
        fs::write(&reg, b"keep me").unwrap();
        assert!(!remove_stale_socket(&reg).unwrap());
        assert!(matches!(
            IpcServer::bind(reg.clone()),
            Err(BindError::Io(_))
        ));
        assert_eq!(fs::read(&reg).unwrap(), b"keep me");
    }
}
