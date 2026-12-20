//! Which app may use which item. Each item remembers the program that saved it (`app`, the path of its executable)
//! and the programs the owner allowed always (`allowed`). Another program reading, changing or deleting it makes the
//! owner choose in a card: allow once (this run of the program, until the keyring locks), always, or deny.
//!
//! A program is known by `/proc/<pid>/exe` of the bus connection: firm for a real app (Chrome, Discord, Mael), coarse
//! for scripts (every Python script is /usr/bin/python3). The file it runs must be the file at that path as this
//! service sees it (device and inode), or the program counts as unknown. A program on a FUSE filesystem (an
//! AppImage, mounted at a new random path each run) is known by the SHA-256 of its file instead (`program`).
//!
//! What this stops: an honest app reading passwords another app saved, without the owner knowing. What it does
//! not stop (review 2026-11-11, docs/REVIEW-2026-11-11.md): a hostile program of the same user can pose as another
//! one, for example by connecting and then starting the saver's program while it keeps the connection, or by
//! loading code into it (LD_PRELOAD). Telling those apart needs a sandbox identity (Flatpak) or another user id.
//! The service itself is undumpable (PR_SET_DUMPABLE), which keeps ptrace by the same user out.

use crate::service::Shared;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use zbus::Connection;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Use {
    Read,
    Change,
    Delete,
}

#[derive(Default)]
pub struct Access {
    /// unique bus name -> its program (None: could not be told)
    exes: Mutex<HashMap<String, Option<String>>>,
    /// (unique bus name, item) allowed for that connection's life: "Allow once"
    once: Mutex<HashSet<(String, u64)>>,
    /// one card at a time
    asking: tokio::sync::Mutex<()>,
}

const ONCE: &str = "Allow once";
const ALWAYS: &str = "Always allow";
const DENY: &str = "Deny";

impl Access {
    /// Forgets an app that left the bus (its "allow once" ends with it).
    pub fn forget(&self, name: &str) {
        self.exes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(name);
        self.once
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(n, _)| n != name);
    }

    /// Forgets every "allow once" grant (called when the keyring locks, including on screen lock).
    pub fn clear_once(&self) {
        self.once.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub async fn exe_of(&self, conn: &Connection, caller: &str) -> Option<String> {
        if let Some(e) = self
            .exes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(caller)
        {
            return e.clone();
        }
        let exe = async {
            let dbus = zbus::fdo::DBusProxy::new(conn).await.ok()?;
            let pid = dbus
                .get_connection_unix_process_id(caller.try_into().ok()?)
                .await
                .ok()?;
            let proc_exe = std::path::PathBuf::from(format!("/proc/{pid}/exe"));
            // hashing a program is slow enough to keep off the thread that answers the bus: 0.13 s for the 243 MB
            // Epic Games launcher (sha256sum, the file already in memory), more read cold from its AppImage
            tokio::task::spawn_blocking(move || program(&proc_exe))
                .await
                .ok()?
        }
        .await;
        self.exes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(caller.to_string(), exe.clone());
        exe
    }
}

/// How the program a process runs (`/proc/<pid>/exe`) is named in an item's `app` and `allowed`: its path, or for a
/// program on a FUSE filesystem "sha256:<hash of the file>/<file name>".
///
/// An AppImage mounts itself with FUSE at a new random path on every run (the Epic Games launcher runs as
/// /tmp/.mount_EpicGa<6 random letters>/usr/bin/EpicGamesLauncher), so an "Always allow" kept under that path never
/// matched the next run. On FUSE the path is also a weak name: the owner's own processes serve those files and can
/// mount anything at a free path. The hash names the same file on every run, and only a program with the very same
/// contents gets it; an update of the app changes it, and the owner is asked again once. It never equals a path,
/// which starts with "/".
fn program(proc_exe: &std::path::Path) -> Option<String> {
    let p = std::fs::read_link(proc_exe).ok()?;
    if !same_file(proc_exe, &p) {
        return None;
    }
    if !on_fuse(proc_exe)? {
        return Some(p.to_string_lossy().into_owned());
    }
    use sha2::Digest;
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    // the same file (device, inode, size, change time) keeps its hash: a launcher asks many times per run
    type FileId = (u64, u64, u64, i64, i64);
    static SEEN: std::sync::Mutex<Vec<(FileId, String)>> = std::sync::Mutex::new(Vec::new());
    let file = std::fs::File::open(proc_exe).ok()?;
    let m = file.metadata().ok()?;
    let key = (m.dev(), m.ino(), m.size(), m.ctime(), m.ctime_nsec());
    if let Some((_, name)) = SEEN.lock().ok()?.iter().find(|(k, _)| *k == key) {
        return Some(name.clone());
    }
    // a FUSE server is the owner's own process and could serve an endless file: stop at the limit, unknown program
    if m.size() > MAX_HASHED {
        return None;
    }
    let mut h = sha2::Sha256::new();
    let read = std::io::copy(&mut file.take(MAX_HASHED + 1), &mut h).ok()?;
    if read > MAX_HASHED {
        return None;
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let name = format!("sha256:{hex}/{}", p.file_name()?.to_string_lossy());
    let mut seen = SEEN.lock().ok()?;
    if seen.len() >= 64 {
        seen.remove(0);
    }
    seen.push((key, name.clone()));
    Some(name)
}

/// Largest program file hashed (1 GiB); a bigger one counts as unknown.
const MAX_HASHED: u64 = 1 << 30;

/// Whether the file at `path` is on a FUSE filesystem.
fn on_fuse(path: &std::path::Path) -> Option<bool> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statfs reads the NUL-terminated path and fills the zeroed struct it is given, nothing else
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut fs) } != 0 {
        return None;
    }
    Some(fs.f_type == libc::FUSE_SUPER_MAGIC)
}

/// Whether the program a process runs (`/proc/<pid>/exe`, opened as the file itself) is the file at `path` as
/// this service sees it: same device and inode. Not so when the program was deleted or replaced since it started
/// ("(deleted)" in the link), or when the process sees another file at that path (its own mount namespace).
fn same_file(proc_exe: &std::path::Path, path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(proc_exe), std::fs::metadata(path)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// Whether `exe` may use an item saved by `app` with `allowed` programs, without asking.
pub fn trusted(exe: Option<&str>, app: Option<&str>, allowed: &[String]) -> bool {
    match exe {
        Some(e) => app == Some(e) || allowed.iter().any(|a| a == e),
        None => false,
    }
}

fn name_of(exe: Option<&str>) -> String {
    match exe {
        Some(e) => std::path::Path::new(e)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| e.to_string()),
        None => "An unknown program".into(),
    }
}

fn short(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(max).collect::<String>())
    }
}

/// The ids of `ids` the caller may use for `what`, asking the owner about the rest in one card.
pub async fn permit(
    sh: &Arc<Shared>,
    conn: &Connection,
    caller: &str,
    ids: &[u64],
    what: Use,
) -> Vec<u64> {
    let exe = sh.access.exe_of(conn, caller).await;
    let need = |sh: &Arc<Shared>| -> Vec<(u64, String, Option<String>)> {
        let st = sh.st();
        let once = sh.access.once.lock().unwrap_or_else(|e| e.into_inner());
        ids.iter()
            .filter_map(|&id| {
                let it = st.item_for_access(id)?;
                if trusted(exe.as_deref(), it.app.as_deref(), &it.allowed)
                    || once.contains(&(caller.to_string(), id))
                {
                    None
                } else {
                    Some((id, it.label.clone(), it.app.clone()))
                }
            })
            .collect()
    };
    if need(sh).is_empty() {
        return ids.to_vec();
    }
    let _card = sh.access.asking.lock().await;
    // decided while this one waited for the card before it?
    let need = need(sh);
    if need.is_empty() {
        return ids.to_vec();
    }
    let who = name_of(exe.as_deref());
    let verb = match what {
        Use::Read => "read",
        Use::Change => "change",
        Use::Delete => "delete",
    };
    let title = if let [(_, label, app)] = need.as_slice() {
        let by = app
            .as_deref()
            .map(|a| name_of(Some(a)))
            .unwrap_or_else(|| "an earlier keyring".into());
        format!(
            "{who} wants to {verb} \"{}\", saved by {by}",
            short(label, 40)
        )
    } else {
        format!(
            "{who} wants to {verb} {} passwords other apps saved",
            need.len()
        )
    };
    let mut choices = vec![ONCE];
    if exe.is_some() {
        choices.push(ALWAYS);
    }
    choices.push(DENY);
    let answer = crate::service::ask_choice(sh, &title, &choices).await;
    let denied: HashSet<u64> = match answer.as_deref() {
        Some(ONCE) => {
            let mut once = sh.access.once.lock().unwrap_or_else(|e| e.into_inner());
            for (id, _, _) in &need {
                once.insert((caller.to_string(), *id));
            }
            HashSet::new()
        }
        Some(ALWAYS) if exe.is_some() => {
            let e = exe.clone().unwrap_or_default();
            let wanted: HashSet<u64> = need.iter().map(|(id, _, _)| *id).collect();
            let saved = sh.st().allow_always(&wanted, &e);
            if let Err(err) = saved {
                eprintln!("infynitae-keyring: remembering an always-allow: {err:?}");
            }
            HashSet::new()
        }
        _ => need.iter().map(|(id, _, _)| *id).collect(),
    };
    ids.iter()
        .copied()
        .filter(|id| !denied.contains(id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_saver_and_the_allowed_are_trusted() {
        let chrome = "/opt/google/chrome/chrome";
        let allowed = vec!["/usr/bin/mael".to_string()];
        assert!(trusted(Some(chrome), Some(chrome), &[]));
        assert!(trusted(Some("/usr/bin/mael"), Some(chrome), &allowed));
        assert!(!trusted(Some("/usr/bin/python3"), Some(chrome), &allowed));
        // imported items have no saver: everyone asks once
        assert!(!trusted(Some(chrome), None, &[]));
        // a program that cannot be told is never trusted, even for an item with no saver
        assert!(!trusted(None, None, &[]));
    }

    #[test]
    fn a_program_is_known_only_by_the_file_it_runs() {
        let me = std::path::Path::new("/proc/self/exe");
        let real = std::fs::read_link(me).unwrap();
        assert!(same_file(me, &real));
        // the same name pointing at another file (a replaced binary, another mount namespace) is not it
        assert!(!same_file(me, std::path::Path::new("/bin/sh")));
        assert!(!same_file(me, std::path::Path::new("/nonexistent/x")));
    }

    #[test]
    fn a_program_off_fuse_is_known_by_its_path() {
        // a program on a FUSE mount, known by its hash, is checked in tests/bus.sh (tests/fuse_one.py)
        let me = std::path::Path::new("/proc/self/exe");
        assert_eq!(on_fuse(me), Some(false));
        let path = std::fs::read_link(me).unwrap();
        assert_eq!(program(me), Some(path.to_string_lossy().into_owned()));
    }

    #[test]
    fn card_titles_fit_the_card() {
        let long = "x".repeat(300);
        let t = format!(
            "{} wants to read \"{}\", saved by {}",
            name_of(Some("/usr/bin/some-long-app-name")),
            short(&long, 40),
            name_of(Some("/opt/google/chrome/chrome"))
        );
        assert!(t.len() < 159, "{}", t.len());
        assert_eq!(name_of(None), "An unknown program");
    }

    #[test]
    fn clear_once_drops_temporary_grants() {
        let access = Access::default();
        {
            let mut once = access.once.lock().unwrap();
            once.insert((":1.42".to_string(), 7));
            once.insert((":1.99".to_string(), 8));
        }
        access.clear_once();
        assert!(access.once.lock().unwrap().is_empty());
    }
}
