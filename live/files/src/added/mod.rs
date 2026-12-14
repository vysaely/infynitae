//! "Add to apps": a launcher entry for a program file where it is (AppImage, Windows program,
//! Android package, Flatpak file, executable), and "Remove from apps", which undoes it.
//!
//! Each added file has one entry, `infynitae-added-<name>.desktop`, naming it in
//! `X-Infynitae-File`. The launcher leaves an entry out while its file is not there
//! (live/edge-apps), and Files rewrites it when it moves or renames the file. Where another
//! installer makes the launcher entry (MSI, Android, Flatpak), ours is hidden and only records
//! what to remove.

mod appimage;
mod version;

use crate::desktop::{exec_arg, slug};
use crate::manager::launch::{find_executable, system_search_dirs};
use crate::manager::trash::trash_items;
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const PREFIX: &str = "infynitae-added-";
const FILE_KEY: &str = "X-Infynitae-File";
const PREFIX_KEY: &str = "X-Infynitae-Prefix";
const PACKAGE_KEY: &str = "X-Infynitae-Package";
const FLATPAK_KEY: &str = "X-Infynitae-Flatpak";
const GENERIC_ICON: &str = "application-x-executable";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    AppImage,
    Exe,
    Msi,
    Lnk,
    Apk,
    FlatpakBundle,
    FlatpakRef,
    Program { script: bool },
}

/// The first bytes of a regular file (never a pipe, which would block).
fn head(file: &Path) -> Option<[u8; 11]> {
    if !fs::metadata(file).ok()?.is_file() {
        return None;
    }
    let mut h = [0u8; 11];
    let mut f = fs::File::open(file).ok()?;
    let mut n = 0;
    while n < h.len() {
        match f.read(&mut h[n..]).ok()? {
            0 => break,
            k => n += k,
        }
    }
    Some(h)
}

/// What `file` is, if it is something that can be added.
pub fn kind_of(file: &Path) -> Option<Kind> {
    let meta = fs::metadata(file).ok().filter(|m| m.is_file())?;
    let ext = file
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    match ext.as_deref() {
        Some("appimage") => return Some(Kind::AppImage),
        Some("exe") => return Some(Kind::Exe),
        Some("msi") => return Some(Kind::Msi),
        Some("lnk") => return Some(Kind::Lnk),
        Some("apk") => return Some(Kind::Apk),
        Some("flatpak") => return Some(Kind::FlatpakBundle),
        Some("flatpakref") => return Some(Kind::FlatpakRef),
        _ => {}
    }
    // disks without Unix permissions mark every file executable, so the contents decide too
    if meta.permissions().mode() & 0o111 == 0 {
        return None;
    }
    if appimage::is_type2(file) {
        return Some(Kind::AppImage);
    }
    let h = head(file)?;
    if h.starts_with(b"\x7fELF") {
        Some(Kind::Program { script: false })
    } else if h.starts_with(b"#!") {
        Some(Kind::Program { script: true })
    } else {
        None
    }
}

/// Where entries go and where helpers are looked for.
#[derive(Clone, Debug)]
pub struct Env {
    pub home: PathBuf,
    pub data_home: PathBuf,
    pub search_dirs: Vec<PathBuf>,
}

impl Env {
    pub fn new(home: PathBuf, data_home: Option<PathBuf>) -> Self {
        let data_home = data_home
            .or_else(|| {
                std::env::var_os("XDG_DATA_HOME")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| home.join(".local/share"));
        Self {
            home,
            data_home,
            search_dirs: system_search_dirs(),
        }
    }

    fn applications(&self) -> PathBuf {
        self.data_home.join("applications")
    }

    fn icons(&self) -> PathBuf {
        self.data_home.join("infynitae/added-icons")
    }

    /// infynitae-windows-run keeps its C: drives and writes its shortcuts under HOME
    fn windows_prefixes(&self) -> PathBuf {
        self.home.join(".local/share/infynitae/windows")
    }

    fn windows_shortcuts(&self) -> PathBuf {
        self.home.join(".local/share/applications")
    }

    fn tool(&self, name: &str) -> Result<PathBuf, String> {
        find_executable(name, &self.search_dirs).ok_or_else(|| format!("{name} is not installed"))
    }

    fn has(&self, names: &[&str]) -> bool {
        names.iter().all(|n| self.tool(n).is_ok())
    }

    /// The C: drive `file` is inside, by name.
    fn prefix_of(&self, file: &Path) -> Option<String> {
        let rest = file.strip_prefix(self.windows_prefixes()).ok()?;
        let mut parts = rest.components();
        let name = parts.next()?.as_os_str().to_str()?;
        (parts.next()?.as_os_str() == "drive_c").then(|| name.to_string())
    }

    pub fn runs_windows(&self) -> bool {
        self.has(&["infynitae-windows-run", "umu-run", "bwrap"])
    }

    /// Whether the menu offers `file`: Windows, Android and Flatpak files only where what runs
    /// them is installed.
    pub fn offers(&self, kind: Kind, file: &Path) -> bool {
        match kind {
            Kind::Exe | Kind::Msi => self.runs_windows(),
            // a shortcut only means something inside its own C: drive
            Kind::Lnk => self.runs_windows() && self.prefix_of(file).is_some(),
            Kind::Apk => self.has(&["infynitae-android-run", "waydroid"]),
            Kind::FlatpakBundle | Kind::FlatpakRef => self.has(&["flatpak"]),
            Kind::AppImage | Kind::Program { .. } => true,
        }
    }

    /// Our entries: (path, text).
    fn records(&self) -> Vec<(PathBuf, String)> {
        let Ok(rd) = fs::read_dir(self.applications()) else {
            return Vec::new();
        };
        rd.filter_map(Result::ok)
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.starts_with(PREFIX) && n.ends_with(".desktop")
            })
            .filter_map(|e| Some((e.path(), fs::read_to_string(e.path()).ok()?)))
            .collect()
    }

    fn record_of(&self, file: &Path) -> Option<(PathBuf, String)> {
        let file = file.to_str()?;
        self.records()
            .into_iter()
            .find(|(_, text)| field(text, FILE_KEY) == Some(file))
    }

    pub fn is_added(&self, file: &Path) -> bool {
        self.record_of(file).is_some()
    }

    /// A new entry's path for a file called `stem`.
    fn free_entry(&self, stem: &str) -> PathBuf {
        let base = format!("{PREFIX}{}", slug(stem));
        let mut path = self.applications().join(format!("{base}.desktop"));
        let mut n = 2;
        while path.exists() {
            path = self.applications().join(format!("{base}-{n}.desktop"));
            n += 1;
        }
        path
    }
}

fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
}

pub fn name_of(file: &Path) -> String {
    file.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn stem_of(file: &Path) -> String {
    file.file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn last_line(stderr: &[u8], otherwise: &str) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or(otherwise)
        .to_string()
}

fn quoted(path: &Path) -> Result<String, String> {
    path.to_str().and_then(exec_arg).ok_or_else(|| {
        format!(
            "Rename \"{}\": its path has a character a launcher entry cannot hold (\" ` $ \\)",
            name_of(path)
        )
    })
}

/// A string value of an entry stays on its line: control characters as spaces.
fn value(v: &str) -> String {
    v.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

struct Launcher {
    name: String,
    /// None: a hidden record
    exec: Option<String>,
    icon: Option<String>,
    terminal: bool,
    extra: Vec<(&'static str, String)>,
}

fn write(entry: &Path, text: &str) -> Result<(), String> {
    let tmp = entry.with_extension("tmp");
    entry
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::write(&tmp, text))
        .and_then(|()| fs::rename(&tmp, entry))
        .map_err(|e| format!("Cannot write {}: {e}", entry.display()))
}

fn write_entry(entry: &Path, file: &Path, l: &Launcher) -> Result<(), String> {
    let file = file.to_str().ok_or("The file's name is not valid text")?;
    let mut text = format!(
        "[Desktop Entry]\nType=Application\nName={}\n",
        value(&l.name)
    );
    match &l.exec {
        Some(exec) => text.push_str(&format!("Exec={exec}\n")),
        None => text.push_str("NoDisplay=true\n"),
    }
    if let Some(icon) = &l.icon {
        text.push_str(&format!("Icon={icon}\n"));
    }
    if l.terminal {
        text.push_str("Terminal=true\n");
    }
    for (key, v) in &l.extra {
        text.push_str(&format!("{key}={}\n", value(v)));
    }
    text.push_str(&format!("{FILE_KEY}={file}\n"));
    write(entry, &text)
}

fn save_icon(env: &Env, entry: &Path, bytes: &[u8], ext: &str) -> Result<String, String> {
    let path = env.icons().join(format!("{}.{ext}", stem_of(entry)));
    fs::create_dir_all(env.icons())
        .and_then(|()| fs::write(&path, bytes))
        .map_err(|e| format!("Cannot save the icon: {e}"))?;
    path.into_os_string()
        .into_string()
        .map_err(|_| "The icon folder's name is not valid text".to_string())
}

/// Sets the exec bit for everyone who may read the file, and for its owner.
fn make_executable(file: &Path) -> Result<(), String> {
    let meta = fs::metadata(file).map_err(|e| format!("Cannot open {}: {e}", name_of(file)))?;
    let mode = meta.permissions().mode();
    let wanted = mode | 0o100 | ((mode & 0o444) >> 2);
    if wanted == mode {
        return Ok(());
    }
    fs::set_permissions(file, fs::Permissions::from_mode(wanted))
        .map_err(|e| format!("Cannot make {} executable: {e}", name_of(file)))
}

/// Moves `file` into ~/Applications, also from another disk.
fn move_to_applications(env: &Env, file: &Path) -> Result<PathBuf, String> {
    let dir = env.home.join("Applications");
    let to = dir.join(file.file_name().ok_or("Not a file")?);
    if to == file {
        return Ok(to);
    }
    let failed = |e: std::io::Error| format!("Cannot move to {}: {e}", dir.display());
    fs::create_dir_all(&dir).map_err(failed)?;
    if to.symlink_metadata().is_ok() {
        return Err(format!("{} is already there", to.display()));
    }
    match fs::rename(file, &to) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            let part = dir.join(format!(".{}.part", name_of(file)));
            if let Err(e) = fs::copy(file, &part).and_then(|_| fs::rename(&part, &to)) {
                // the copy is ours; the failure to report is the one above
                let _ = fs::remove_file(&part);
                return Err(failed(e));
            }
            fs::remove_file(file)
                .map_err(|e| format!("Copied, but cannot remove {}: {e}", file.display()))?;
        }
        Err(e) => return Err(failed(e)),
    }
    Ok(to)
}

/// A new empty folder of ours, removed when dropped.
struct WorkDir(PathBuf);

impl WorkDir {
    fn new() -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("infynitae-add-{}-{n}", std::process::id()));
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| format!("Cannot make a temporary folder: {e}"))?;
        Ok(Self(path))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.0) {
            eprintln!("infynitae-files: cannot remove {}: {e}", self.0.display());
        }
    }
}

/// Runs a helper to its end. Its errors go to a file, not a pipe: what it leaves running
/// (Wine, the Android session) would hold a pipe open.
fn run(tool: &Path, args: &[&std::ffi::OsStr], work: &WorkDir) -> Result<(), String> {
    let log = work.0.join("errors");
    let file = fs::File::create(&log).map_err(|e| format!("Cannot write a log: {e}"))?;
    let status = Command::new(tool)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(file)
        .status()
        .map_err(|e| format!("Cannot run {}: {e}", tool.display()))?;
    if status.success() {
        return Ok(());
    }
    let errors = fs::read(&log).map_err(|e| format!("Cannot read the log: {e}"))?;
    Err(last_line(&errors, &status.to_string()))
}

/// An application or package id as a helper printed it: nothing that could read as an option.
fn id(text: &str) -> Option<String> {
    let t = text.trim();
    let plain = !t.is_empty()
        && !t.starts_with('-')
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    plain.then(|| t.to_string())
}

fn flatpak_apps(flatpak: &Path) -> Result<Vec<String>, String> {
    let out = Command::new(flatpak)
        .args(["list", "--user", "--app", "--columns=application"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Cannot run flatpak: {e}"))?;
    if !out.status.success() {
        return Err(last_line(&out.stderr, "flatpak list failed"));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(id)
        .collect())
}

/// The files in `dir` infynitae-windows-run named for `prefix`'s shortcuts: their entries in
/// the applications folder, the icons Files saved for them in its own.
fn windows_shortcut_files(dir: &Path, prefix: &str, ext: &str) -> Vec<PathBuf> {
    let start = format!("infynitae-windows-{prefix}_");
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.filter_map(Result::ok)
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(&start) && n.ends_with(ext)
        })
        .map(|e| e.path())
        .collect()
}

/// Gives a shortcut's entry from infynitae-windows-run the icon of its program, read as winapp
/// reads it. The entry's Exec ends with the shortcut's path; a shortcut that does not start a
/// program in the drive (7-Zip's help file) or whose program has no icon keeps the entry as it is.
fn add_shortcut_icon(env: &Env, prefix: &str, entry: &Path) -> Result<(), String> {
    let text =
        fs::read_to_string(entry).map_err(|e| format!("Cannot read {}: {e}", entry.display()))?;
    let Some(lnk) = field(&text, "Exec")
        .and_then(|e| e.strip_suffix('"'))
        .and_then(|e| e.rsplit_once('"'))
        .map(|(_, path)| Path::new(path))
    else {
        return Ok(());
    };
    let Ok(shortcut) = crate::entries::read_shortcut(lnk, &env.windows_prefixes().join(prefix))
    else {
        return Ok(());
    };
    let Some(png) = fs::read(&shortcut.icon_from)
        .ok()
        .and_then(|bytes| crate::icon::png_from(&bytes, shortcut.icon_index))
    else {
        return Ok(());
    };
    let icon = save_icon(env, entry, &png, "png")?;
    write(entry, &format!("{text}Icon={icon}\n"))
}

/// What adding did: a sentence for the status line and where the file is now.
#[derive(Debug)]
pub struct Done {
    pub message: String,
    pub file: PathBuf,
}

/// Adds `file` to the apps. `move_it`: put an AppImage into ~/Applications first.
pub fn add(env: &Env, file: &Path, move_it: bool) -> Result<Done, String> {
    let kind = kind_of(file).ok_or_else(|| format!("{} cannot be added", name_of(file)))?;
    let q = quoted(file)?;
    let mut file = file.to_path_buf();
    let entry = match env.record_of(&file) {
        Some((path, _)) => path,
        None => env.free_entry(&stem_of(&file)),
    };
    let mut l = Launcher {
        name: stem_of(&file),
        exec: None,
        icon: Some(GENERIC_ICON.to_string()),
        terminal: false,
        extra: Vec::new(),
    };
    match kind {
        Kind::AppImage => {
            if !appimage::is_type2(&file) {
                return Err(format!("{} is not a type 2 AppImage", name_of(&file)));
            }
            if appimage::needs_fuse2(&file) && !appimage::has_fuse2() {
                return Err(format!(
                    "{} needs libfuse 2 to start: sudo pacman -S fuse2",
                    name_of(&file)
                ));
            }
            make_executable(&file)?;
            let bwrap = env
                .tool("bwrap")
                .map_err(|_| "Reading an AppImage needs bubblewrap: sudo pacman -S bubblewrap")?;
            let work = WorkDir::new()?;
            let meta = appimage::read(&bwrap, &file, &work.0)?;
            if let Some(name) = meta.name {
                l.name = name;
            }
            if let Some((bytes, ext)) = meta.icon {
                l.icon = Some(save_icon(env, &entry, &bytes, ext)?);
            }
            for (key, v) in [
                ("Categories", meta.categories),
                ("StartupWMClass", meta.wm_class),
            ] {
                l.extra.extend(v.map(|v| (key, v)));
            }
            // moved only once it has been read, so a file that cannot be added stays put
            let q = if move_it {
                quoted(&env.home.join("Applications").join(name_of(&file)))?;
                file = move_to_applications(env, &file)?;
                quoted(&file)?
            } else {
                q
            };
            // through Files, which sets the exec bit again on a new version of the file
            l.exec = Some(format!("infynitae-files --run-added {q}"));
        }
        Kind::Program { script } => {
            l.exec = Some(q);
            l.terminal = script;
        }
        Kind::Exe | Kind::Lnk => {
            env.tool("infynitae-windows-run")?;
            // a C: drive of its own, unless the file is already inside one
            let prefix = env.prefix_of(&file).unwrap_or_else(|| {
                stem_of(&entry)
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect()
            });
            if kind == Kind::Exe {
                let bytes =
                    fs::read(&file).map_err(|e| format!("Cannot read {}: {e}", name_of(&file)))?;
                if let Some(name) = version::program_name(&bytes) {
                    l.name = name;
                }
                if let Some(png) = crate::icon::png_from(&bytes, 0) {
                    l.icon = Some(save_icon(env, &entry, &png, "png")?);
                }
            }
            l.exec = Some(format!("infynitae-windows-run --prefix {prefix} {q}"));
            l.extra.push((PREFIX_KEY, prefix));
        }
        Kind::Msi => {
            let runner = env.tool("infynitae-windows-run")?;
            let prefix: String = stem_of(&entry)
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect();
            let work = WorkDir::new()?;
            let drive = env.windows_prefixes().join(&prefix);
            let new_drive = drive.symlink_metadata().is_err();
            let installed = run(
                &runner,
                &["--prefix".as_ref(), prefix.as_ref(), file.as_os_str()],
                &work,
            );
            let shortcuts = windows_shortcut_files(&env.windows_shortcuts(), &prefix, ".desktop");
            if shortcuts.is_empty() {
                // cancelled, failed or no program: without an entry, Files could not remove the
                // C: drive made for it
                if new_drive && drive.symlink_metadata().is_ok() {
                    trash_items(&[drive], Some(&env.data_home))?;
                }
                installed?;
                return Err(format!(
                    "{} finished without putting a program in the apps",
                    name_of(&file)
                ));
            }
            // In a new drive the shortcuts are this installer's, so it did install: Windows
            // installers also exit non-zero to ask for a restart. In an older drive they may be
            // from before.
            if !new_drive {
                installed?;
            }
            for shortcut in &shortcuts {
                add_shortcut_icon(env, &prefix, shortcut)?;
            }
            l.icon = None;
            l.extra.push((PREFIX_KEY, prefix));
        }
        Kind::Apk => {
            let runner = env.tool("infynitae-android-run")?;
            let work = WorkDir::new()?;
            let record = work.0.join("package");
            run(
                &runner,
                &["--record".as_ref(), record.as_os_str(), file.as_os_str()],
                &work,
            )?;
            let package = fs::read_to_string(&record)
                .map_err(|e| format!("infynitae-android-run named no package: {e}"))?;
            let Some(package) = id(&package) else {
                return Ok(Done {
                    message: format!(
                        "Installed or updated {}. Android did not say which app it is: remove it there",
                        name_of(&file)
                    ),
                    file: file.clone(),
                });
            };
            l.icon = None;
            l.extra.push((PACKAGE_KEY, package));
        }
        Kind::FlatpakBundle | Kind::FlatpakRef => {
            let flatpak = env.tool("flatpak")?;
            let from_ref = kind == Kind::FlatpakRef;
            let named = if from_ref {
                let text = fs::read_to_string(&file)
                    .map_err(|e| format!("Cannot read {}: {e}", name_of(&file)))?;
                let name = field(&text, "Name").and_then(id);
                Some(name.ok_or_else(|| format!("{} names no application", name_of(&file)))?)
            } else {
                None
            };
            let before = flatpak_apps(&flatpak)?;
            let work = WorkDir::new()?;
            let form = if from_ref { "--from" } else { "--bundle" };
            run(
                &flatpak,
                &[
                    "install".as_ref(),
                    "--user".as_ref(),
                    "--assumeyes".as_ref(),
                    "--noninteractive".as_ref(),
                    form.as_ref(),
                    file.as_os_str(),
                ],
                &work,
            )?;
            // a bundle does not say what is in it: it is what the list has now and had not before
            let app = match named {
                Some(app) => app,
                None => {
                    let new: Vec<String> = flatpak_apps(&flatpak)?
                        .into_iter()
                        .filter(|a| !before.contains(a))
                        .collect();
                    let [app] = new.as_slice() else {
                        return Ok(Done {
                            message: format!(
                                "Installed or updated {}. Remove it with flatpak uninstall",
                                name_of(&file)
                            ),
                            file: file.clone(),
                        });
                    };
                    app.clone()
                }
            };
            l.name = app.clone();
            l.icon = None;
            l.extra.push((FLATPAK_KEY, app));
        }
    }
    write_entry(&entry, &file, &l)?;
    let name = match kind {
        Kind::AppImage | Kind::Exe | Kind::Lnk | Kind::Program { .. } => l.name,
        _ => name_of(&file),
    };
    Ok(Done {
        message: format!("Added {name} to apps"),
        file,
    })
}

fn delete(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("Cannot remove {}: {e}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Our entry and the icon we saved for it.
fn delete_record(env: &Env, entry: &Path) -> Result<(), String> {
    delete(entry)?;
    for ext in ["png", "svg"] {
        delete(&env.icons().join(format!("{}.{ext}", stem_of(entry))))?;
    }
    Ok(())
}

/// Entries that run `file` itself, which a program can write on its first start (KeePassXC's
/// AppImage writes org.keepassxc.KeePassXC.desktop): they would keep it in the apps.
fn entries_running(env: &Env, file: &Path) -> Vec<PathBuf> {
    let (Some(file), Ok(rd)) = (file.to_str(), fs::read_dir(env.applications())) else {
        return Vec::new();
    };
    fn program(exec: &str) -> Option<&str> {
        match exec.strip_prefix('"') {
            Some(rest) => rest.split('"').next(),
            None => exec.split_whitespace().next(),
        }
    }
    rd.filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "desktop"))
        .filter(|p| {
            fs::read_to_string(p).is_ok_and(|text| {
                field(&text, "TryExec") == Some(file)
                    || field(&text, "Exec").and_then(program) == Some(file)
            })
        })
        .collect()
}

/// The icons in the user's own theme folder that only `entries` name: a program that writes its
/// entry writes its icon there too (KeePassXC: icons/hicolor/256x256/apps/keepassxc.png).
fn icons_only_of(env: &Env, entries: &[PathBuf]) -> Vec<PathBuf> {
    let icon = |p: &Path| {
        fs::read_to_string(p)
            .ok()
            .and_then(|text| field(&text, "Icon").map(str::to_owned))
    };
    let names: Vec<String> = entries
        .iter()
        .filter_map(|p| icon(p))
        .filter(|name| !name.is_empty() && !name.contains('/'))
        .collect();
    if names.is_empty() {
        return Vec::new();
    }
    let Ok(sizes) = fs::read_dir(env.data_home.join("icons/hicolor")) else {
        return Vec::new();
    };
    let others: Vec<String> = fs::read_dir(env.applications())
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "desktop") && !entries.contains(p))
        .filter_map(|p| icon(&p))
        .collect();
    let folders: Vec<PathBuf> = sizes
        .filter_map(Result::ok)
        .map(|e| e.path().join("apps"))
        .collect();
    let mut icons = Vec::new();
    for name in names.iter().filter(|name| !others.contains(name)) {
        for folder in &folders {
            for ext in ["png", "svg", "xpm"] {
                let path = folder.join(format!("{name}.{ext}"));
                if path.exists() {
                    icons.push(path);
                }
            }
        }
    }
    icons
}

/// Undoes `add`: the entry and its icon, and what an installer put in for it or the program
/// wrote for itself. The file stays.
pub fn remove(env: &Env, file: &Path) -> Result<Done, String> {
    let (entry, text) = env
        .record_of(file)
        .ok_or_else(|| format!("{} is not in the apps", name_of(file)))?;
    let work = WorkDir::new()?;
    if let Some(package) = field(&text, PACKAGE_KEY).and_then(id) {
        // the runner starts the session and checks the app is gone: Waydroid's `app remove`
        // does neither and exits 0 when Android refused. It can wait for the user's answer to
        // Android's uninstall question
        let android = env.tool("infynitae-android-run")?;
        run(&android, &["--remove".as_ref(), package.as_ref()], &work)?;
    }
    if let Some(app) = field(&text, FLATPAK_KEY).and_then(id) {
        let flatpak = env.tool("flatpak")?;
        run(
            &flatpak,
            &[
                "uninstall".as_ref(),
                "--user".as_ref(),
                "--assumeyes".as_ref(),
                "--noninteractive".as_ref(),
                app.as_ref(),
            ],
            &work,
        )?;
        // flatpak's uninstall takes the runtimes only once they are end-of-life: Extreme Tux
        // Racer left 1.6 GB of freedesktop 25.08. A runtime pinned with `flatpak pin` stays.
        run(
            &flatpak,
            &[
                "uninstall".as_ref(),
                "--user".as_ref(),
                "--unused".as_ref(),
                "--assumeyes".as_ref(),
                "--noninteractive".as_ref(),
            ],
            &work,
        )?;
    }
    if let Some(prefix) = field(&text, PREFIX_KEY).and_then(id) {
        let pfx_dir = env.windows_prefixes().join(&prefix);
        let shared = env
            .records()
            .into_iter()
            .any(|(p, t)| p != entry && field(&t, PREFIX_KEY) == Some(prefix.as_str()));
        // Remove a dedicated sandbox drive (infynitae-added-*) only when the file itself is not
        // inside it and no other added entry still shares that prefix.
        let own_prefix = prefix.starts_with(PREFIX) && !file.starts_with(&pfx_dir) && !shared;
        if kind_of(file) == Some(Kind::Msi) || own_prefix {
            let entries = windows_shortcut_files(&env.windows_shortcuts(), &prefix, ".desktop");
            let icons = windows_shortcut_files(&env.icons(), &prefix, ".png");
            for path in entries.iter().chain(&icons) {
                delete(path)?;
            }
        }
        if own_prefix {
            // the drive also holds the program's settings and saves: the Trash can give them back
            if pfx_dir.symlink_metadata().is_ok() {
                trash_items(std::slice::from_ref(&pfx_dir), Some(&env.data_home))?;
            }
        }
    }
    let own = entries_running(env, file);
    for path in icons_only_of(env, &own).iter().chain(&own) {
        delete(path)?;
    }
    delete_record(env, &entry)?;
    Ok(Done {
        message: format!("Removed {} from apps", name_of(file)),
        file: file.to_path_buf(),
    })
}

/// After Files moved or renamed `from` to `to` (a file, or a folder holding added files): the
/// entries follow.
pub fn follow(env: &Env, from: &Path, to: &Path) -> Result<(), String> {
    if from.symlink_metadata().is_ok() || to.symlink_metadata().is_err() {
        return Ok(());
    }
    for (entry, text) in env.records() {
        let Some(old) = field(&text, FILE_KEY).map(PathBuf::from) else {
            continue;
        };
        let new = match old.strip_prefix(from) {
            Ok(rest) if rest.as_os_str().is_empty() => to.to_path_buf(),
            Ok(rest) => to.join(rest),
            Err(_) => continue,
        };
        let (old_q, new_q) = (quoted(&old)?, quoted(&new)?);
        let mut out = String::new();
        for line in text.lines() {
            if line.starts_with(FILE_KEY) {
                out.push_str(&format!("{FILE_KEY}={}", new.display()));
            } else if let Some(exec) = line.strip_prefix("Exec=") {
                // the file is the last argument
                match exec.strip_suffix(&old_q) {
                    Some(start) => out.push_str(&format!("Exec={start}{new_q}")),
                    None => out.push_str(line),
                }
            } else {
                out.push_str(line);
            }
            out.push('\n');
        }
        write(&entry, &out)?;
    }
    Ok(())
}

/// After Files deleted `paths` for good: the entries of what was in them go.
pub fn forget_deleted(env: &Env, paths: &[PathBuf]) -> Result<(), String> {
    for (entry, text) in env.records() {
        let Some(file) = field(&text, FILE_KEY).map(Path::new) else {
            continue;
        };
        if paths.iter().any(|p| file.starts_with(p)) && file.symlink_metadata().is_err() {
            delete_record(env, &entry)?;
        }
    }
    Ok(())
}

fn asked_file(env: &Env) -> PathBuf {
    env.data_home.join("infynitae/added-asked")
}

/// Whether opening `file` should first ask "run or add to apps": a Windows program, not added,
/// not asked about before.
pub fn should_ask(env: &Env, file: &Path) -> Result<bool, String> {
    if kind_of(file) != Some(Kind::Exe) || !env.runs_windows() || env.is_added(file) {
        return Ok(false);
    }
    match fs::read_to_string(asked_file(env)) {
        Ok(text) => Ok(!text.lines().any(|l| Path::new(l) == file)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(format!("Cannot read {}: {e}", asked_file(env).display())),
    }
}

pub fn remember_asked(env: &Env, file: &Path) -> Result<(), String> {
    use std::io::Write;
    let list = asked_file(env);
    list.parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::OpenOptions::new().create(true).append(true).open(&list))
        .and_then(|mut f| writeln!(f, "{}", file.display()))
        .map_err(|e| format!("Cannot write {}: {e}", list.display()))
}

/// `infynitae-files --run-added FILE [ARGS]`, what an added AppImage's entry runs: sets the exec
/// bit a downloaded new version comes without, then becomes the program. The AppImage mounts
/// itself as always, so what names programs by their file (the keyring) sees no difference.
pub fn run_added(file: &Path, args: &[std::ffi::OsString]) -> String {
    if let Err(e) = make_executable(file) {
        return e;
    }
    let e = Command::new(file).args(args).exec();
    format!("Cannot start {}: {e}", name_of(file))
}

#[cfg(test)]
mod tests;
