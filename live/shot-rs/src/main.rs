mod cli;
mod clipboard;
mod draw;
mod edit;
mod geom;
mod wayland;

pub mod look {
    pub use infynitae_ui::look::{Look, Rgba as Color};
}

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process;

struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    fn try_acquire(path: &Path) -> Result<Option<Self>, std::io::Error> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)?;
        // Non-blocking exclusive lock; kernel releases it automatically on drop or process exit.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            Ok(Some(Self { _file: file }))
        } else {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock
                || err.raw_os_error() == Some(libc::EWOULDBLOCK)
                || err.raw_os_error() == Some(libc::EAGAIN)
            {
                Ok(None)
            } else {
                Err(err)
            }
        }
    }
}

fn instance_lock_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.join("infynitae-shot.lock")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match cli::parse_args(&args) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("infynitae-shot: {err}");
            process::exit(2);
        }
    };

    let (mode, live, file) = match cmd {
        cli::Command::Help => {
            println!("{}", cli::help_text());
            process::exit(0);
        }
        cli::Command::Run { mode, live, file } => (mode, live, file),
    };

    // Prevent stacked screenshot overlays if the hotkey is pressed while a capture is already open.
    let instance_lock = match InstanceLock::try_acquire(&instance_lock_path()) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => process::exit(1),
        Err(_) => None,
    };

    let look = look::Look::load();
    let (png_bytes, save) = match wayland::run_wayland(mode, live, look) {
        Ok(wayland::Outcome::Plain(bytes) | wayland::Outcome::Save(bytes)) => (bytes, true),
        Ok(wayland::Outcome::Copy(bytes)) => (bytes, false),
        Ok(wayland::Outcome::Cancelled) => process::exit(1),
        Err(err) => {
            eprintln!("infynitae-shot: {err}");
            process::exit(1);
        }
    };

    // Release the lock before forking the background clipboard server so the next screenshot works.
    drop(instance_lock);

    if save {
        if let Err(err) = geom::write_png_file(&file, &png_bytes) {
            eprintln!("infynitae-shot: {err}");
            process::exit(1);
        }
    }

    clipboard::publish_and_fork_clipboard(save.then_some(file.as_path()), png_bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_lock_blocks_second_holder_until_dropped() {
        let path =
            std::env::temp_dir().join(format!("infynitae-shot-lock-test-{}.lock", process::id()));
        let _ = std::fs::remove_file(&path);

        let first = InstanceLock::try_acquire(&path)
            .expect("first acquire ok")
            .expect("first lock acquired");
        assert!(
            InstanceLock::try_acquire(&path)
                .expect("second acquire ok")
                .is_none(),
            "second instance must not stack while first is active"
        );

        drop(first);

        let third = InstanceLock::try_acquire(&path)
            .expect("third acquire ok")
            .expect("lock must be acquirable after first exits");
        drop(third);
        let _ = std::fs::remove_file(&path);
    }
}
