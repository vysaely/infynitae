//! Home, runtime, and state paths from environment variables, with one rule for unset or empty
//! values so callers never fall back to paths relative to the current working directory.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// `$HOME`, or `None` when `HOME` is unset or empty.
///
/// Unset and empty `HOME` are treated identically so callers never join a relative path onto an
/// empty `PathBuf` (which would resolve inside the current working directory).
pub fn home() -> Option<PathBuf> {
    home_from(std::env::var_os("HOME").as_deref())
}

pub(crate) fn home_from(val: Option<&OsStr>) -> Option<PathBuf> {
    val.filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// `$XDG_RUNTIME_DIR`, or `/tmp` when unset or empty.
pub fn runtime_dir() -> PathBuf {
    runtime_dir_from(std::env::var_os("XDG_RUNTIME_DIR").as_deref())
}

pub(crate) fn runtime_dir_from(val: Option<&OsStr>) -> PathBuf {
    val.filter(|s| !s.is_empty())
        .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from)
}

/// `name` inside [`runtime_dir`].
pub fn runtime_path(name: &str) -> PathBuf {
    runtime_dir().join(name)
}

/// `$XDG_STATE_HOME` when non-empty, otherwise `$HOME/.local/state`, or `None` when both
/// `XDG_STATE_HOME` and `HOME` are unset or empty.
pub fn state_dir() -> Option<PathBuf> {
    state_dir_from(
        std::env::var_os("XDG_STATE_HOME").as_deref(),
        home().as_deref(),
    )
}

pub(crate) fn state_dir_from(
    xdg_state_home: Option<&OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = xdg_state_home.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    home.filter(|h| !h.as_os_str().is_empty())
        .map(|h| h.join(".local/state"))
}

pub use infynitae_settings::config::checkout_dir;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_and_empty_home_return_none_and_do_not_make_relative_paths() {
        assert_eq!(home_from(None), None);
        assert_eq!(home_from(Some(OsStr::new(""))), None);
        assert_eq!(
            home_from(Some(OsStr::new("/home/alice"))),
            Some(PathBuf::from("/home/alice"))
        );

        for no_home in [None, Some(Path::new(""))] {
            assert_eq!(
                state_dir_from(None, no_home),
                None,
                "state_dir must be None when both XDG_STATE_HOME and HOME are unset/empty"
            );
            assert_eq!(
                state_dir_from(Some(OsStr::new("")), no_home),
                None,
                "empty XDG_STATE_HOME falls back to HOME, yielding None when HOME is missing"
            );
        }
    }

    #[test]
    fn runtime_and_state_dirs_follow_xdg_fallbacks() {
        assert_eq!(runtime_dir_from(None), PathBuf::from("/tmp"));
        assert_eq!(
            runtime_dir_from(Some(OsStr::new(""))),
            PathBuf::from("/tmp")
        );
        assert_eq!(
            runtime_dir_from(Some(OsStr::new("/run/user/1000"))),
            PathBuf::from("/run/user/1000")
        );

        let home = Some(Path::new("/home/alice"));
        assert_eq!(
            state_dir_from(None, home),
            Some(PathBuf::from("/home/alice/.local/state"))
        );
        assert_eq!(
            state_dir_from(Some(OsStr::new("")), home),
            Some(PathBuf::from("/home/alice/.local/state"))
        );
        assert_eq!(
            state_dir_from(Some(OsStr::new("/custom/state")), home),
            Some(PathBuf::from("/custom/state"))
        );
    }

    /// The installer's record, else `~/infynitae`.
    #[test]
    fn the_checkout_is_the_recorded_one_else_home_infynitae() {
        let home = std::env::temp_dir().join(format!("edge-checkout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".config/infynitae")).unwrap();
        assert_eq!(checkout_dir(&home), home.join("infynitae"));
        std::fs::write(home.join(".config/infynitae/checkout"), "").unwrap();
        assert_eq!(checkout_dir(&home), home.join("infynitae"));
        std::fs::write(
            home.join(".config/infynitae/checkout"),
            "/src/my infynitae\n",
        )
        .unwrap();
        assert_eq!(checkout_dir(&home), PathBuf::from("/src/my infynitae"));
        std::fs::remove_dir_all(&home).unwrap();
    }
}
