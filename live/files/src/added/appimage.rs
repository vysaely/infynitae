//! The name and icon an AppImage carries. Its own runtime takes single files out of it
//! (`--appimage-extract PATTERN`), without unpacking or mounting the rest; that is code from the
//! file, so it runs in bubblewrap with no network and nothing of the user's but the file.

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

/// Type 2 AppImages: an ELF program with "AI\x02" in the padding of its header. Only these know
/// `--appimage-extract`; any other file run with it would simply run.
pub fn is_type2(file: &Path) -> bool {
    super::head(file).is_some_and(|h| h.starts_with(b"\x7fELF") && h[8..11] == *b"AI\x02")
}

/// Whether `file`'s runtime loads libfuse 2 to mount itself, as those built before 2023 do; newer
/// ones carry their own. Without the library such an AppImage can be read but never starts.
pub fn needs_fuse2(file: &Path) -> bool {
    const LIBRARY: &[u8] = b"libfuse.so.2";
    // the runtime comes first and is under 1 MiB; the packed app follows
    let mut runtime = Vec::new();
    fs::File::open(file)
        .and_then(|f| f.take(1 << 20).read_to_end(&mut runtime))
        .is_ok()
        && runtime.windows(LIBRARY.len()).any(|w| w == LIBRARY)
}

pub fn has_fuse2() -> bool {
    // SAFETY: a constant, NUL-terminated name; the handle is closed at once and not used
    unsafe {
        let library = libc::dlopen(c"libfuse.so.2".as_ptr(), libc::RTLD_LAZY);
        !library.is_null() && libc::dlclose(library) == 0
    }
}

#[derive(Debug, Default)]
pub struct Metadata {
    pub name: Option<String>,
    pub categories: Option<String>,
    pub wm_class: Option<String>,
    /// the icon file's bytes and its extension
    pub icon: Option<(Vec<u8>, &'static str)>,
}

struct Extractor<'a> {
    bwrap: &'a Path,
    file: &'a Path,
    work: &'a Path,
}

impl Extractor<'_> {
    fn run(&self, pattern: &str) -> Result<(), String> {
        let mut cmd = Command::new(self.bwrap);
        cmd.args(["--unshare-all", "--die-with-parent", "--new-session"])
            .args(["--clearenv", "--ro-bind", "/usr", "/usr"]);
        // /bin, /lib and the rest as this system has them, so the runtime's loader is found
        for top in ["/bin", "/lib", "/lib64"] {
            if let Ok(target) = fs::read_link(top) {
                cmd.arg("--symlink").arg(target).arg(top);
            } else if Path::new(top).is_dir() {
                cmd.args(["--ro-bind", top, top]);
            }
        }
        let out = cmd
            .args(["--proc", "/proc", "--dev", "/dev", "--ro-bind"])
            .arg(self.file)
            .arg("/app.AppImage")
            .arg("--bind")
            .arg(self.work)
            .args(["/work", "--chdir", "/work", "/app.AppImage"])
            .args(["--appimage-extract", pattern])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .output()
            .map_err(|e| format!("Cannot run bubblewrap: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "Cannot read the AppImage: {}",
                super::last_line(&out.stderr, &out.status.to_string())
            ))
        }
    }

    /// Takes out `name` (a path inside the AppImage) and whatever its symlinks lead to; the file
    /// it ends at, or None when the AppImage has none.
    fn file_at(&self, name: &str) -> Result<Option<PathBuf>, String> {
        let root = self.work.join("squashfs-root");
        let mut name = PathBuf::from(name);
        for _ in 0..8 {
            let Some(pattern) = name.to_str() else {
                return Ok(None);
            };
            let path = root.join(&name);
            // taken out already (`*.desktop`): a runtime need not write over a link
            if fs::symlink_metadata(&path).is_err() {
                self.run(pattern)?;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return Ok(None);
            };
            if !meta.is_symlink() {
                return Ok(inside(&root, &path).filter(|p| p.is_file()));
            }
            let target = fs::read_link(&path).map_err(|e| format!("Cannot read a link: {e}"))?;
            match resolve(name.parent().unwrap_or(Path::new("")), &target) {
                Some(next) => name = next,
                None => return Ok(None),
            }
        }
        Ok(None)
    }
}

/// `path` with its folders' links followed, only when it stays under `root`: the links come from
/// the file and may point anywhere.
fn inside(root: &Path, path: &Path) -> Option<PathBuf> {
    let root = fs::canonicalize(root).ok()?;
    fs::canonicalize(path).ok().filter(|p| p.starts_with(&root))
}

/// A link's target as a path inside the AppImage; None when it leads outside.
fn resolve(from: &Path, target: &Path) -> Option<PathBuf> {
    let mut out = from.to_path_buf();
    for part in target.components() {
        match part {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

fn desktop_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .skip_while(|l| l.trim() != "[Desktop Entry]")
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == key))
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

fn icon_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG") {
        Some("png")
    } else if bytes
        .iter()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|&b| b == b'<')
    {
        Some("svg")
    } else {
        None
    }
}

/// Reads `file` (a type 2 AppImage with its exec bit set) using `work`, an empty folder.
pub fn read(bwrap: &Path, file: &Path, work: &Path) -> Result<Metadata, String> {
    let x = Extractor { bwrap, file, work };
    let mut meta = Metadata::default();
    // the AppImage format puts exactly one desktop file at the top
    x.run("*.desktop")?;
    let top = fs::read_dir(work.join("squashfs-root"))
        .ok()
        .and_then(|rd| {
            rd.filter_map(Result::ok)
                .filter_map(|e| e.file_name().into_string().ok())
                .find(|n| n.ends_with(".desktop"))
        });
    let mut icon_name = None;
    if let Some(top) = top {
        if let Some(path) = x.file_at(&top)? {
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("Cannot read the AppImage's desktop file: {e}"))?;
            let value = |key| desktop_value(&text, key).map(str::to_string);
            meta.name = value("Name");
            meta.categories = value("Categories");
            meta.wm_class = value("StartupWMClass");
            icon_name = value("Icon").filter(|n| !n.contains(['/', '*', '?', '[']));
        }
    }
    let mut candidates = Vec::new();
    if let Some(n) = icon_name {
        candidates.extend([format!("{n}.svg"), format!("{n}.png")]);
    }
    candidates.push(".DirIcon".to_string());
    for name in candidates {
        if let Some(path) = x.file_at(&name)? {
            let bytes = fs::read(&path).map_err(|e| format!("Cannot read the icon: {e}"))?;
            if let Some(ext) = icon_type(&bytes) {
                meta.icon = Some((bytes, ext));
                break;
            }
        }
    }
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_stay_inside_the_appimage() {
        let at = |from: &str, to: &str| resolve(Path::new(from), Path::new(to));
        assert_eq!(
            at("", "usr/share/a.desktop"),
            Some("usr/share/a.desktop".into())
        );
        assert_eq!(at("usr/share", "../a.png"), Some("usr/a.png".into()));
        assert_eq!(at("", "../etc/passwd"), None);
        assert_eq!(at("usr", "/etc/passwd"), None);
    }
}
