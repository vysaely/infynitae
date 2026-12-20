//! The control socket, `$XDG_RUNTIME_DIR/infynitae-keyring/control`: how the lock screen's password unlocks the
//! keyring (`infynitae-keyring pam-unlock`, run by pam_exec with the password on standard input) without the
//! password ever crossing the session bus. Only processes of the same user may connect (the folder is 0700 and each
//! peer's uid is checked); the password is checked by opening the file with it, as any unlock is.
//!
//! One request per connection, the client closing its side after writing:
//! `lock\n` -> `locked\n`; `unlock\n` + the password bytes -> `unlocked\n`, `wrong\n` or `none\n` (no keyring yet).

use crate::service::{self, Shared};
use crate::store::{self, Keyring};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use zbus::Connection;
use zeroize::Zeroizing;

const MAX_REQUEST: usize = 2048;

pub fn socket_path() -> Result<PathBuf, String> {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        // pam_exec gives its program PAM's environment, not the session's
        // SAFETY: getuid has no preconditions
        None => PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })),
    };
    Ok(dir.join("infynitae-keyring").join("control"))
}

/// Binds the socket (the folder lock held by the caller makes this the only service of this keyring, so an old
/// socket file left by a crash can go).
pub fn bind() -> Result<UnixListener, String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let path = socket_path()?;
    let dir = path.parent().ok_or("no folder for the control socket")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&path);
    let l = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    Ok(l)
}

/// At most this many requests at once: each unlock runs a 64 MiB Argon2, and a flood of connections must not
/// use up memory or open files (review 2026-11-11 b, 2). Beyond it a connection is closed unanswered.
const MAX_AT_ONCE: usize = 4;

pub async fn serve(sh: Arc<Shared>, conn: Connection, listener: UnixListener) {
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_AT_ONCE));
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(_) => {
                // out of file descriptors or similar: wait instead of spinning
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            drop(stream);
            continue;
        };
        let (sh, conn) = (sh.clone(), conn.clone());
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(10), handle(sh, conn, stream)).await;
            drop(slot);
        });
    }
}

async fn handle(sh: Arc<Shared>, conn: Connection, mut stream: UnixStream) {
    // SAFETY: geteuid has no preconditions
    let me = unsafe { libc::geteuid() };
    match stream.peer_cred() {
        Ok(c) if c.uid() == me => {}
        _ => return,
    }
    let mut buf = Zeroizing::new([0u8; MAX_REQUEST]);
    let mut n = 0;
    while n < buf.len() {
        match stream.read(&mut buf[n..]).await {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return,
        }
    }
    if n == buf.len() {
        return;
    }
    let reply = if buf[..n] == *b"lock\n" {
        if let Some(k) = sh.st().keyring.as_mut() {
            k.lock();
        }
        sh.access.clear_once();
        service::locked_changed(&sh, &conn).await;
        "locked\n"
    } else if let Some(pw) = buf[..n].strip_prefix(b"unlock\n") {
        let mut owned = Zeroizing::new(Vec::with_capacity(pw.len()));
        owned.extend_from_slice(pw);
        unlock(&sh, &conn, owned).await
    } else {
        return;
    };
    let _ = stream.write_all(reply.as_bytes()).await;
}

async fn unlock(sh: &Arc<Shared>, conn: &Connection, pw: Zeroizing<Vec<u8>>) -> &'static str {
    let file = {
        let st = sh.st();
        if st.keyring.is_none() {
            return "none\n";
        }
        if !st.locked() {
            return "unlocked\n";
        }
        st.path.clone()
    };
    if pw.is_empty() {
        return "wrong\n";
    }
    let opened = tokio::task::spawn_blocking(move || {
        let mut k = Keyring::open(&file)?;
        k.unlock(&pw)?;
        Ok::<_, store::Error>(k)
    })
    .await;
    match opened {
        Ok(Ok(k)) => {
            if !sh.st().install(k) {
                return "unlocked\n";
            }
            let _ = service::sync_items(sh, conn).await;
            service::locked_changed(sh, conn).await;
            sh.unlocked_elsewhere.notify_waiters();
            "unlocked\n"
        }
        _ => "wrong\n",
    }
}

/// The client side, for `pam-unlock` and the tests: sends one request, returns the reply.
pub fn request(body: &[u8]) -> Result<String, String> {
    use std::io::{Read, Write};
    let path = socket_path()?;
    let mut s = std::os::unix::net::UnixStream::connect(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    s.set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| e.to_string())?;
    s.write_all(body).map_err(|e| e.to_string())?;
    s.shutdown(std::net::Shutdown::Write)
        .map_err(|e| e.to_string())?;
    let mut reply = String::new();
    s.read_to_string(&mut reply).map_err(|e| e.to_string())?;
    Ok(reply.trim_end().to_string())
}
