//! The two settings this helper reads from ~/.config/infynitae/config, and the programs it finds
//! on this PC: umu-run and Proton.

use std::path::{Path, PathBuf};

/// WINDOWS_APPS_PREFIX's default (config/config; tools/test-config-defaults compares them)
pub const DEFAULT_PREFIX: &str = "~/Games/Windows";
/// WINDOWS_APPS_PROTON's default: the newest Proton found
pub const DEFAULT_PROTON: &str = "auto";

pub struct Settings {
    pub prefix: PathBuf,
    /// "auto", a folder name under a Steam compatibility folder, or a path
    pub proton: String,
}

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// The value of KEY in a config file's text: the last `KEY=` line at the start of a line, its
/// quotes taken off, as the shell that sources the file would see a plain value.
pub fn value(text: &str, key: &str) -> Option<String> {
    let mut found = None;
    for line in text.lines() {
        let Some(rest) = line.strip_prefix(key).and_then(|r| r.strip_prefix('=')) else {
            continue;
        };
        let rest = rest.trim_end();
        let v = if let Some(q) = rest.strip_prefix('"') {
            q.split('"').next().unwrap_or("")
        } else if let Some(q) = rest.strip_prefix('\'') {
            q.split('\'').next().unwrap_or("")
        } else {
            rest.split_whitespace().next().unwrap_or("")
        };
        found = Some(v.to_string());
    }
    found
}

/// `~/x`, `$HOME/x` and `${HOME}/x` as a path in `home`; any other text as it is.
pub fn expand(v: &str, home: &Path) -> PathBuf {
    for lead in ["~/", "$HOME/", "${HOME}/"] {
        if let Some(rest) = v.strip_prefix(lead) {
            return home.join(rest);
        }
    }
    match v {
        "~" | "$HOME" | "${HOME}" => home.to_path_buf(),
        _ => PathBuf::from(v),
    }
}

impl Settings {
    /// From the config file's text; a missing or empty setting is its default.
    pub fn from_text(text: &str, home: &Path) -> Settings {
        let get = |k: &str, d: &str| {
            value(text, k)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| d.to_string())
        };
        Settings {
            prefix: expand(&get("WINDOWS_APPS_PREFIX", DEFAULT_PREFIX), home),
            proton: get("WINDOWS_APPS_PROTON", DEFAULT_PROTON),
        }
    }

    pub fn load(home: &Path) -> Settings {
        let path = home.join(".config/infynitae/config");
        // no config file yet (a fresh install) is the defaults; one that cannot be read is said
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                eprintln!(
                    "infynitae-winapp: cannot read {}: {e}; using the defaults",
                    path.display()
                );
                String::new()
            }
        };
        Settings::from_text(&text, home)
    }
}

/// umu-run: on PATH, else the copy Faugus Launcher keeps in its own folder.
pub fn find_umu(home: &Path, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    if let Some(p) = path_var {
        for dir in std::env::split_paths(p) {
            let c = dir.join("umu-run");
            if is_executable(&c) {
                return Some(c);
            }
        }
    }
    let faugus = home.join(".local/share/faugus-launcher/umu-run");
    is_executable(&faugus).then_some(faugus)
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// The folders Proton builds are installed in: each Steam's compatibilitytools.d (Proton-GE,
/// CachyOS builds) and steamapps/common (Valve's own), the native, the old ~/.steam and the
/// Flatpak Steam, and the system's compatibilitytools.d (distribution packages).
pub fn proton_dirs(home: &Path) -> Vec<PathBuf> {
    let mut steams = vec![
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
        home.join(".var/app/com.valvesoftware.Steam/data/Steam"),
    ];
    // ~/.steam/steam is usually a link to ~/.local/share/Steam: each Steam once
    let mut seen = Vec::new();
    steams.retain(|s| match s.canonicalize() {
        Ok(c) if !seen.contains(&c) => {
            seen.push(c);
            true
        }
        _ => false,
    });
    let mut dirs = Vec::new();
    for s in steams {
        dirs.push(s.join("compatibilitytools.d"));
        dirs.push(s.join("steamapps/common"));
    }
    dirs.push(PathBuf::from("/usr/share/steam/compatibilitytools.d"));
    dirs
}

/// The Proton folder to use, from the WINDOWS_APPS_PROTON value: "auto" is the folder in `dirs`
/// whose `proton` script changed last (a Proton update rewrites it), a path is that folder, any
/// other text the folder of that name in `dirs`. Err says what was not found.
pub fn pick_proton(choice: &str, dirs: &[PathBuf], home: &Path) -> Result<Option<PathBuf>, String> {
    if choice == "auto" {
        let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
        for d in dirs {
            let Ok(rd) = std::fs::read_dir(d) else {
                continue;
            };
            for e in rd.flatten() {
                let script = e.path().join("proton");
                let Ok(t) = std::fs::metadata(&script).and_then(|m| m.modified()) else {
                    continue;
                };
                if best.as_ref().is_none_or(|(bt, _)| t > *bt) {
                    best = Some((t, e.path()));
                }
            }
        }
        // none: umu-run fetches its own UMU-Proton
        return Ok(best.map(|(_, p)| p));
    }
    let candidates: Vec<PathBuf> = if choice.contains('/') || choice.starts_with('~') {
        vec![expand(choice, home)]
    } else {
        dirs.iter().map(|d| d.join(choice)).collect()
    };
    candidates
        .into_iter()
        .find(|c| c.join("proton").is_file())
        .map(Some)
        .ok_or_else(|| format!("No Proton named \"{choice}\" (WINDOWS_APPS_PROTON)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_as_the_shell_reads_them() {
        let text = "WINDOWS_APPS_PREFIX=\"~/Win\"\n    # WINDOWS_APPS_PROTON=\"x\"\nWINDOWS_APPS_PROTON='GE-Proton10-1' # note\n";
        assert_eq!(value(text, "WINDOWS_APPS_PREFIX").as_deref(), Some("~/Win"));
        assert_eq!(
            value(text, "WINDOWS_APPS_PROTON").as_deref(),
            Some("GE-Proton10-1")
        );
        assert_eq!(value(text, "WINDOWS_APPS"), None);
        // the last line wins, as when the shell sources the file
        assert_eq!(value("A=1\nA=2\n", "A").as_deref(), Some("2"));
    }

    #[test]
    fn defaults_and_home_expansion() {
        let home = Path::new("/home/u");
        let s = Settings::from_text("", home);
        assert_eq!(s.prefix, Path::new("/home/u/Games/Windows"));
        assert_eq!(s.proton, "auto");
        let s = Settings::from_text("WINDOWS_APPS_PREFIX=\"$HOME/W\"\n", home);
        assert_eq!(s.prefix, Path::new("/home/u/W"));
        let s = Settings::from_text("WINDOWS_APPS_PREFIX=\"\"\n", home);
        assert_eq!(s.prefix, Path::new("/home/u/Games/Windows"));
    }

    #[test]
    fn proton_newest_named_or_missing() {
        let t = std::env::temp_dir().join(format!("winapp-proton-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        let a = t.join("compat/GE-Proton9-1");
        let b = t.join("common/Proton 9.0");
        for d in [&a, &b] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("proton"), "").unwrap();
        }
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        std::fs::File::options()
            .write(true)
            .open(a.join("proton"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let dirs = vec![t.join("compat"), t.join("common"), t.join("missing")];
        let home = Path::new("/nonexistent");
        assert_eq!(pick_proton("auto", &dirs, home).unwrap(), Some(b.clone()));
        assert_eq!(pick_proton("GE-Proton9-1", &dirs, home).unwrap(), Some(a));
        assert_eq!(
            pick_proton(b.to_str().unwrap(), &dirs, home).unwrap(),
            Some(b)
        );
        assert!(pick_proton("Proton 1.0", &dirs, home).is_err());
        assert_eq!(
            pick_proton("auto", &[t.join("missing")], home).unwrap(),
            None
        );
        std::fs::remove_dir_all(&t).unwrap();
    }
}
