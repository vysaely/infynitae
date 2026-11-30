//! Waits for the prefix's Start menus to change (inotify: the kernel says when, nothing is read
//! on a timer). The Start menu folders are watched with every folder under them; a folder on the
//! way to one that does not exist yet (before the prefix is made, before a user folder) is
//! watched for that one name only, so ~/Games filling with other things wakes nothing.

use std::collections::HashMap;
use std::ffi::{CString, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::entries::START_MENU_PATH;

const TREE: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_CLOSE_WRITE
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;
const WAY: u32 = libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;
/// Quiet time after the last change before syncing: an installer writes its shortcuts one by one
const SETTLE_MS: i32 = 500;

/// What a watched folder is for: every change in it, or only these names appearing there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    Any,
    Names(Vec<OsString>),
}

/// Adds `want` for `dir` to `out`, merged with what `dir` is watched for already.
fn add(out: &mut Vec<(PathBuf, Want)>, dir: PathBuf, want: Want) {
    match (out.iter_mut().find(|(d, _)| *d == dir), want) {
        (None, w) => out.push((dir, w)),
        (Some((_, Want::Any)), _) => {}
        (Some((_, w)), Want::Any) => *w = Want::Any,
        (Some((_, Want::Names(have))), Want::Names(new)) => {
            for n in new {
                if !have.contains(&n) {
                    have.push(n);
                }
            }
        }
    }
}

/// The folders to watch for a prefix, and what each is for.
pub fn plan(prefix: &Path) -> Vec<(PathBuf, Want)> {
    let c = prefix.join("drive_c");
    let users = c.join("users");
    let mut targets = vec![c.join("ProgramData").join(START_MENU_PATH)];
    let mut out = Vec::new();
    if users.is_dir() {
        // a new user folder
        add(&mut out, users.clone(), Want::Any);
        if let Ok(rd) = std::fs::read_dir(&users) {
            for e in rd.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    targets.push(e.path().join("AppData/Roaming").join(START_MENU_PATH));
                }
            }
        }
    } else {
        targets.push(users);
    }
    for t in targets {
        if t.is_dir() {
            let mut todo = vec![t];
            while let Some(d) = todo.pop() {
                if let Ok(rd) = std::fs::read_dir(&d) {
                    for e in rd.flatten() {
                        if e.file_type().is_ok_and(|t| t.is_dir()) {
                            todo.push(e.path());
                        }
                    }
                }
                add(&mut out, d, Want::Any);
            }
        } else {
            // the deepest folder on the way that exists, for the next name on the way
            let mut child = t.as_path();
            while let Some(parent) = child.parent() {
                if parent.is_dir() {
                    if let Some(n) = child.file_name() {
                        add(
                            &mut out,
                            parent.to_path_buf(),
                            Want::Names(vec![n.to_os_string()]),
                        );
                    }
                    break;
                }
                child = parent;
            }
        }
    }
    out
}

struct Watches {
    fd: OwnedFd,
    want: HashMap<i32, Want>,
}

fn arm(prefix: &Path) -> io::Result<Watches> {
    // SAFETY: inotify_init1 takes flags only; the fd it returns is owned here
    let raw = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: raw is a new, open descriptor nothing else owns
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut want = HashMap::new();
    for (dir, w) in plan(prefix) {
        let mask = if w == Want::Any { TREE } else { WAY } | libc::IN_ONLYDIR;
        let Ok(c) = CString::new(dir.as_os_str().as_bytes()) else {
            continue;
        };
        // SAFETY: fd is open and c a NUL-terminated path
        let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), c.as_ptr(), mask) };
        if wd < 0 {
            // gone since plan() looked, or out of watches: the next change arms again
            eprintln!(
                "infynitae-winapp: cannot watch {}: {}",
                dir.display(),
                io::Error::last_os_error()
            );
            continue;
        }
        want.insert(wd, w);
    }
    Ok(Watches { fd, want })
}

/// Reads one batch of events; true when one of them matters.
fn read_events(w: &Watches) -> io::Result<bool> {
    let mut buf = [0u8; 16384];
    // SAFETY: buf is writable for its length
    let n = unsafe { libc::read(w.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::Interrupted {
            Ok(false)
        } else {
            Err(e)
        };
    }
    let hdr = std::mem::size_of::<libc::inotify_event>();
    let mut at = 0usize;
    let mut matters = false;
    while at + hdr <= n as usize {
        // SAFETY: the kernel wrote a whole inotify_event header at `at`
        let ev: libc::inotify_event =
            unsafe { std::ptr::read_unaligned(buf.as_ptr().add(at).cast()) };
        let name_bytes = &buf[at + hdr..at + hdr + ev.len as usize];
        let name = name_bytes.split(|&b| b == 0).next().unwrap_or(&[]);
        at += hdr + ev.len as usize;
        if ev.mask & (libc::IN_Q_OVERFLOW | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0 {
            matters = true;
            continue;
        }
        matters |= match w.want.get(&ev.wd) {
            Some(Want::Any) => true,
            Some(Want::Names(ns)) => ns.iter().any(|n| n.as_bytes() == name),
            None => false,
        };
    }
    Ok(matters)
}

/// True when the descriptor has events within `ms`.
fn ready(w: &Watches, ms: i32) -> io::Result<bool> {
    let mut p = libc::pollfd {
        fd: w.fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd
    let r = unsafe { libc::poll(&mut p, 1, ms) };
    if r < 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::Interrupted {
            Ok(false)
        } else {
            Err(e)
        };
    }
    Ok(r > 0)
}

/// Calls `sync` now and after each change to the Start menus, for ever.
pub fn run(prefix: &Path, mut sync: impl FnMut()) -> io::Result<()> {
    loop {
        // armed before the sync, so a change during it is not missed
        let w = arm(prefix)?;
        sync();
        loop {
            if read_events(&w)? {
                // until the installer has been quiet a moment
                while ready(&w, SETTLE_MS)? {
                    read_events(&w)?;
                }
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_follows_the_prefix_as_it_is_made() {
        let t = std::env::temp_dir().join(format!("winapp-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(&t).unwrap();
        let prefix = t.join("Games/Windows");
        // nothing yet: the temporary folder, for "Games" only
        assert_eq!(
            plan(&prefix),
            [(t.clone(), Want::Names(vec!["Games".into()]))]
        );

        let users = prefix.join("drive_c/users");
        std::fs::create_dir_all(&users).unwrap();
        let pd = prefix.join("drive_c/ProgramData").join(START_MENU_PATH);
        let mine = users
            .join("steamuser/AppData/Roaming")
            .join(START_MENU_PATH);
        std::fs::create_dir_all(pd.join("Game")).unwrap();
        std::fs::create_dir_all(users.join("steamuser/AppData")).unwrap();
        let mut p = plan(&prefix);
        p.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            p,
            [
                (pd.clone(), Want::Any),
                (pd.join("Game"), Want::Any),
                (users.clone(), Want::Any),
                (
                    users.join("steamuser/AppData"),
                    Want::Names(vec!["Roaming".into()])
                ),
            ]
        );
        std::fs::create_dir_all(&mine).unwrap();
        assert!(plan(&prefix).contains(&(mine, Want::Any)));
        std::fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn a_new_shortcut_wakes_the_watch() {
        let t = std::env::temp_dir().join(format!("winapp-wake-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let pd = t.join("drive_c/ProgramData").join(START_MENU_PATH);
        std::fs::create_dir_all(&pd).unwrap();
        std::fs::create_dir_all(t.join("drive_c/users")).unwrap();
        let w = arm(&t).unwrap();
        assert!(!ready(&w, 0).unwrap());
        std::fs::write(pd.join("Game.lnk"), b"x").unwrap();
        assert!(ready(&w, 1000).unwrap());
        assert!(read_events(&w).unwrap());
        // a file beside the prefix's folders that is no Start menu: nothing
        while ready(&w, 0).unwrap() {
            read_events(&w).unwrap();
        }
        std::fs::write(t.join("drive_c/other.txt"), b"x").unwrap();
        assert!(!ready(&w, 100).unwrap());
        std::fs::remove_dir_all(&t).unwrap();
    }
}
