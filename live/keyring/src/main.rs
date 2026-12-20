//! infynitae-keyring: the Secret Service of the Infynitae desktop.
//!
//! ```text
//! infynitae-keyring serve [--replace]   run the service on the session bus (what the user unit starts)
//! infynitae-keyring init                make the keyring file, the password read from standard input
//! infynitae-keyring import              copy every item from the keyring serving the bus now (gnome-keyring)
//!                                       into the file; its password read from standard input
//! infynitae-keyring lock                lock it (forget the key until the next unlock)
//! infynitae-keyring pam-unlock          unlock with the password on standard input, through the control socket
//!                                       (what pam_exec runs at the lock screen; quiet, always exits 0)
//! infynitae-keyring status              where the file is, how many items, who serves the bus name
//! ```
//!
//! The keyring file: `$INFYNITAE_KEYRING_DIR/login.keyring`, else `$XDG_DATA_HOME/infynitae-keyring/login.keyring`
//! (`~/.local/share/...`). The password prompt: `infynitae-edge ask --secret TITLE`, or the program named by
//! `INFYNITAE_KEYRING_ASK` (the tests answer with a script).

mod access;
mod control;
mod dh;
mod import;
mod service;
mod store;

use futures_util::StreamExt;
use service::{
    CollectionObject, ServiceObject, Shared, ALIAS_PATH, BUS_NAME, LOGIN_PATH, SERVICE_PATH,
};
use std::io::Read;
use std::path::PathBuf;
use zbus::fdo::RequestNameFlags;
use zeroize::Zeroizing;

fn keyring_path() -> Result<PathBuf, String> {
    let dir = if let Some(d) = std::env::var_os("INFYNITAE_KEYRING_DIR") {
        PathBuf::from(d)
    } else if let Some(d) = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        PathBuf::from(d).join("infynitae-keyring")
    } else {
        let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
        PathBuf::from(home).join(".local/share/infynitae-keyring")
    };
    Ok(dir.join("login.keyring"))
}

fn ask_command() -> Vec<String> {
    match std::env::var("INFYNITAE_KEYRING_ASK") {
        Ok(p) if !p.is_empty() => vec![p],
        _ => vec!["infynitae-edge".into(), "ask".into()],
    }
}

/// No core dumps and no ptrace by other processes of the same user: the memory holds the key while unlocked.
fn harden() {
    // SAFETY: prctl with PR_SET_DUMPABLE takes an integer and touches no memory of ours
    let r = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    if r != 0 {
        eprintln!(
            "infynitae-keyring: could not turn off core dumps: {}",
            std::io::Error::last_os_error()
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("serve") => serve(args.iter().any(|a| a == "--replace")),
        Some("init") => init(),
        Some("import") => import(),
        Some("lock") => lock(),
        Some("pam-unlock") => {
            pam_unlock();
            Ok(())
        }
        Some("status") => status(),
        _ => {
            eprintln!("usage: infynitae-keyring serve [--replace] | init | import | lock | pam-unlock | status");
            std::process::exit(2);
        }
    };
    if let Err(e) = r {
        eprintln!("infynitae-keyring: {e}");
        std::process::exit(1);
    }
}

/// Holds the keyring folder's lock while it lives: one process at a time writes the file (the service, or an
/// import), so neither overwrites what the other just stored.
struct FolderLock(#[allow(dead_code)] std::fs::File);

fn lock_folder(file: &std::path::Path) -> Result<FolderLock, String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let dir = file.parent().ok_or("the keyring path has no folder")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(dir.join(".lock"))
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    use std::os::fd::AsRawFd;
    // SAFETY: flock on a descriptor this File owns
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!(
            "{} is in use by another infynitae-keyring (the service?): stop it first",
            dir.display()
        ));
    }
    Ok(FolderLock(f))
}

/// One line from standard input, read into a fixed buffer (no copies left behind by a growing string).
fn password_from_stdin() -> Result<Zeroizing<Vec<u8>>, String> {
    let mut buf = Zeroizing::new([0u8; 1024]);
    let mut n = 0;
    let mut stdin = std::io::stdin().lock();
    while n < buf.len() {
        match stdin.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) => return Err(format!("reading the password: {e}")),
        }
        if buf[..n].contains(&b'\n') {
            break;
        }
    }
    let end = buf[..n].iter().position(|&b| b == b'\n').unwrap_or(n);
    if end == 0 || end == buf.len() {
        return Err("give the password on one line of standard input (1 to 1023 bytes)".into());
    }
    let mut pw = Zeroizing::new(Vec::with_capacity(end));
    pw.extend_from_slice(&buf[..end]);
    Ok(pw)
}

fn init() -> Result<(), String> {
    harden();
    let path = keyring_path()?;
    let _lock = lock_folder(&path)?;
    if path.exists() {
        return Err(format!(
            "{} exists already; nothing was changed",
            path.display()
        ));
    }
    let pw = password_from_stdin()?;
    store::Keyring::create(&path, &pw, "Login", service::now()).map_err(|e| e.to_string())?;
    println!("made {}", path.display());
    Ok(())
}

fn import() -> Result<(), String> {
    harden();
    let path = keyring_path()?;
    let _lock = lock_folder(&path)?;
    if !path.exists() {
        return Err(format!(
            "{} is not made yet: run infynitae-keyring init first",
            path.display()
        ));
    }
    let pw = password_from_stdin()?;
    let mut k = store::Keyring::open(&path).map_err(|e| e.to_string())?;
    k.unlock(&pw).map_err(|e| e.to_string())?;
    let read = runtime()?.block_on(async {
        let conn = zbus::Connection::session()
            .await
            .map_err(|e| e.to_string())?;
        import::read_all(&conn).await
    })?;
    let (mut added, mut same) = (0, 0);
    let now = service::now();
    if let Some((_, c)) = k.unlocked.as_mut() {
        for it in read.items {
            // apps find their items by attributes: two with the same ones would be one item to them
            if c.items.iter().any(|x| x.attributes == it.attributes) {
                same += 1;
                continue;
            }
            let id = c.next_id;
            c.next_id += 1;
            c.items.push(store::Item {
                id,
                label: it.label,
                attributes: it.attributes,
                secret: it.secret.to_vec(),
                content_type: if it.content_type.is_empty() {
                    "text/plain".into()
                } else {
                    it.content_type
                },
                created: if it.created == 0 { now } else { it.created },
                modified: if it.modified == 0 { now } else { it.modified },
                // the saver is not known: the first program to use it asks once
                app: None,
                allowed: Vec::new(),
            });
            added += 1;
        }
        c.modified = now;
    }
    k.save()
        .map_err(|e| format!("writing {}: {e}", path.display()))?;
    println!(
        "imported {added} items from {} unlocked collections",
        read.collections
    );
    if same > 0 {
        println!("{same} left out: an item with the same attributes is here already (the first one kept)");
    }
    if read.locked > 0 {
        println!("{} left out: their collection is locked (unlock it in that keyring, then import again)", read.locked);
    }
    Ok(())
}

/// The password as pam_exec gives it (`expose_authtok`: the bytes, then a zero byte) or a line, to the service.
/// Never fails the login or the lock screen: a keyring that stays locked asks later in its own prompt.
fn pam_unlock() {
    harden();
    let mut buf = Zeroizing::new([0u8; 1024]);
    let mut n = 0;
    let mut stdin = std::io::stdin().lock();
    while n < buf.len() {
        match stdin.read(&mut buf[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
        if buf[..n].iter().any(|&b| b == 0 || b == b'\n') {
            break;
        }
    }
    let end = buf[..n]
        .iter()
        .position(|&b| b == 0 || b == b'\n')
        .unwrap_or(n);
    if end == 0 || end == buf.len() {
        return;
    }
    let mut body = Zeroizing::new(Vec::with_capacity(7 + end));
    body.extend_from_slice(b"unlock\n");
    body.extend_from_slice(&buf[..end]);
    match control::request(&body) {
        Ok(r) if r == "unlocked" || r == "none" => {}
        Ok(r) => eprintln!("infynitae-keyring: the keyring said {r}"),
        Err(e) => eprintln!("infynitae-keyring: {e}"),
    }
}

fn status() -> Result<(), String> {
    let path = keyring_path()?;
    match store::Keyring::open(&path) {
        Ok(k) => println!("{}: {} items", path.display(), k.index.items.len()),
        Err(store::Error::Io(_)) if !path.exists() => println!("{}: not made yet", path.display()),
        Err(e) => println!("{}: {e}", path.display()),
    }
    let rt = runtime()?;
    rt.block_on(async {
        let conn = zbus::Connection::session()
            .await
            .map_err(|e| e.to_string())?;
        let dbus = zbus::fdo::DBusProxy::new(&conn)
            .await
            .map_err(|e| e.to_string())?;
        match dbus
            .get_connection_unix_process_id(BUS_NAME.try_into().unwrap())
            .await
        {
            Ok(pid) => {
                let exe = std::fs::read_link(format!("/proc/{pid}/exe"))
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| "?".into());
                println!("{BUS_NAME} is served by pid {pid} ({exe})");
            }
            Err(_) => println!("{BUS_NAME} is not served"),
        }
        Ok(())
    })
}

fn lock() -> Result<(), String> {
    runtime()?.block_on(async {
        let conn = zbus::Connection::session()
            .await
            .map_err(|e| e.to_string())?;
        let login = zbus::zvariant::ObjectPath::try_from(LOGIN_PATH).unwrap();
        let reply = conn
            .call_method(
                Some(BUS_NAME),
                SERVICE_PATH,
                Some("org.freedesktop.Secret.Service"),
                "Lock",
                &(vec![login],),
            )
            .await
            .map_err(|e| e.to_string())?;
        let (locked, _prompt): (
            Vec<zbus::zvariant::OwnedObjectPath>,
            zbus::zvariant::OwnedObjectPath,
        ) = reply.body().deserialize().map_err(|e| e.to_string())?;
        println!(
            "{}",
            if locked.is_empty() {
                "nothing was locked"
            } else {
                "locked"
            }
        );
        Ok(())
    })
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
}

fn serve(replace: bool) -> Result<(), String> {
    harden();
    let path = keyring_path()?;
    let _lock = lock_folder(&path)?;
    let keyring = if path.exists() {
        Some(store::Keyring::open(&path).map_err(|e| format!("{}: {e}", path.display()))?)
    } else {
        None
    };
    let sh = Shared::new(path, keyring, ask_command());
    // several threads: an unlock's Argon2 runs on a blocking thread while the bus keeps answering
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async move {
        let e = |e: zbus::Error| e.to_string();
        let conn = zbus::connection::Builder::session()
            .map_err(e)?
            .serve_at(SERVICE_PATH, ServiceObject { sh: sh.clone() })
            .map_err(e)?
            .serve_at(LOGIN_PATH, CollectionObject { sh: sh.clone() })
            .map_err(e)?
            .serve_at(ALIAS_PATH, CollectionObject { sh: sh.clone() })
            .map_err(e)?
            .build()
            .await
            .map_err(e)?;
        service::sync_items(&sh, &conn).await.map_err(e)?;
        tokio::spawn(control::serve(sh.clone(), conn.clone(), control::bind()?));
        let mut flags = RequestNameFlags::DoNotQueue.into();
        if replace {
            flags |= RequestNameFlags::ReplaceExisting;
        }
        conn.request_name_with_flags(BUS_NAME, flags).await.map_err(|err| {
            format!("{BUS_NAME} is taken ({err}); gnome-keyring may be running: stop it, or start with --replace")
        })?;
        let dbus = zbus::fdo::DBusProxy::new(&conn).await.map_err(e)?;
        let mut owners = dbus.receive_name_owner_changed().await.map_err(e)?;
        let mut name_lost = dbus.receive_name_lost().await.map_err(e)?;
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(|err| err.to_string())?;
        loop {
            tokio::select! {
                sig = owners.next() => {
                    // the bus is gone (the session ended): nothing left to serve
                    let Some(sig) = sig else { return Err("the session bus closed".into()) };
                    // an app left the bus: its sessions go with it
                    let Ok(a) = sig.args() else { continue };
                    if a.new_owner().is_none() && a.name().starts_with(':') {
                        sh.access.forget(a.name());
                        let (gone, prompts) = {
                            let mut st = sh.state.lock().unwrap_or_else(|p| p.into_inner());
                            (st.forget_owner(a.name()), st.forget_prompts(a.name()))
                        };
                        for p in gone {
                            let _ = conn.object_server().remove::<service::SessionObject, _>(p.as_str()).await;
                        }
                        for p in prompts {
                            let _ = conn.object_server().remove::<service::PromptObject, _>(p.as_str()).await;
                        }
                    }
                }
                sig = name_lost.next() => {
                    let Some(sig) = sig else { return Err("the session bus closed".into()) };
                    if sig.args().map(|a| a.name() == BUS_NAME).unwrap_or(false) {
                        return Err(format!("{BUS_NAME} was taken over by another service"));
                    }
                }
                _ = term.recv() => return Ok(()),
                _ = tokio::signal::ctrl_c() => return Ok(()),
            }
        }
    })
}
