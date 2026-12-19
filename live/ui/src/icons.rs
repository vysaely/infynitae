//! Shared XDG icon-theme resolver and Cairo SVG/PNG renderer/cache for Infynitae UI apps
//! (`files`, `tasks`, `edge-apps`, `shot-rs`).
//!
//! Resolves icons from the user's active GTK icon theme (e.g. `Infynitae-Papirus-Dark` ->
//! `Papirus-Dark` -> `Papirus` -> `hicolor` -> common themes), including `places`, `mimetypes`,
//! `apps`, `devices`, `status`, `categories`, and `actions`. Loads `librsvg-2.so.2` lazily via
//! `dlopen` so binaries still start cleanly if librsvg is absent.

use cairo::{Context, Format, ImageSurface};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{c_char, c_double, c_int, c_void, CString};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime};

const ICON_SUBDIRS: &[&str] = &[
    // Places (sized first so Infynitae-Papirus-Dark recoloured folders win over scalable/Papirus)
    "48x48/places",
    "64x64/places",
    "32x32/places",
    "24x24/places",
    "16x16/places",
    "128x128/places",
    "scalable/places",
    "places/48",
    "places/scalable",
    // MIME types
    "48x48/mimetypes",
    "64x64/mimetypes",
    "32x32/mimetypes",
    "24x24/mimetypes",
    "16x16/mimetypes",
    "128x128/mimetypes",
    "scalable/mimetypes",
    "mimetypes/48",
    "mimetypes/scalable",
    // Apps
    "scalable/apps",
    "48x48/apps",
    "64x64/apps",
    "32x32/apps",
    "128x128/apps",
    "256x256/apps",
    "24x24/apps",
    "16x16/apps",
    "apps/48",
    "apps/64",
    "apps/scalable",
    "symbolic/apps",
    // Devices, status, categories, actions
    "48x48/devices",
    "32x32/devices",
    "24x24/devices",
    "16x16/devices",
    "scalable/devices",
    "24x24/status",
    "16x16/status",
    "scalable/status",
    "48x48/categories",
    "24x24/categories",
    "scalable/categories",
    "24x24/actions",
    "16x16/actions",
    "scalable/actions",
];

const ICON_EXTS: &[&str] = &["svg", "png"];

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".config")))
}

/// The icon theme chosen in GTK settings (`gtk-icon-theme-name`).
pub fn user_icon_theme() -> Option<String> {
    let cfg = config_dir()?;
    for f in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
        let Ok(text) = std::fs::read_to_string(cfg.join(f)) else {
            continue;
        };
        for l in text.lines() {
            if let Some((k, v)) = l.split_once('=') {
                if k.trim() == "gtk-icon-theme-name" {
                    let v = v.trim().trim_matches('"').trim();
                    if !v.is_empty() && !v.contains('/') && v != ".." {
                        return Some(v.to_string());
                    }
                }
            }
        }
    }
    None
}

pub fn icon_base_dirs() -> Vec<PathBuf> {
    let mut base_dirs: Vec<PathBuf> = Vec::new();
    if let Some(dh) = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
    {
        base_dirs.push(PathBuf::from(dh).join("icons"));
    } else if let Some(hp) = home_dir() {
        base_dirs.push(hp.join(".local/share/icons"));
        base_dirs.push(hp.join(".icons"));
        base_dirs.push(hp.join(".local/share/flatpak/exports/share/icons"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
    for part in data_dirs.split(':').filter(|p| !p.is_empty()) {
        base_dirs.push(PathBuf::from(part).join("icons"));
    }
    base_dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/icons"));
    base_dirs
}

fn theme_inherits(base_dirs: &[PathBuf], theme: &str) -> Vec<String> {
    for base in base_dirs {
        let index = base.join(theme).join("index.theme");
        let Ok(text) = std::fs::read_to_string(&index) else {
            continue;
        };
        let mut in_section = false;
        for raw in text.lines() {
            let line = raw.trim();
            if line.starts_with('[') {
                in_section = line == "[Icon Theme]";
                continue;
            }
            if !in_section {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                if k.trim() == "Inherits" {
                    return v
                        .split(',')
                        .map(str::trim)
                        .filter(|p| !p.is_empty() && !p.contains('/') && *p != "..")
                        .map(str::to_string)
                        .collect();
                }
            }
        }
        return Vec::new();
    }
    Vec::new()
}

pub fn theme_chain(base_dirs: &[PathBuf], user_theme: Option<&str>) -> Vec<String> {
    let mut themes = Vec::new();
    let mut seen = HashSet::new();
    let mut queue = VecDeque::new();
    if let Some(t) = user_theme.map(str::trim).filter(|s| !s.is_empty()) {
        queue.push_back(t.to_string());
    }
    while let Some(theme) = queue.pop_front() {
        if !seen.insert(theme.clone()) {
            continue;
        }
        for parent in theme_inherits(base_dirs, &theme) {
            if !seen.contains(&parent) {
                queue.push_back(parent);
            }
        }
        themes.push(theme);
    }
    for fallback in [
        "Papirus-Dark",
        "Papirus",
        "hicolor",
        "Adwaita",
        "breeze",
        "gnome",
    ] {
        if seen.insert(fallback.to_string()) {
            themes.push(fallback.to_string());
        }
    }
    themes
}

/// Pre-resolved icon search directories in theme-inheritance priority order.
#[derive(Clone, Debug)]
pub struct IconSearch {
    search_dirs: Vec<PathBuf>,
    pixmaps: Option<PathBuf>,
}

impl IconSearch {
    fn build_search_dirs(base_dirs: &[PathBuf], themes: &[String]) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for theme in themes {
            for base in base_dirs {
                let theme_dir = base.join(theme);
                if !theme_dir.is_dir() {
                    continue;
                }
                for sub in ICON_SUBDIRS {
                    let dir = theme_dir.join(sub);
                    if dir.is_dir() {
                        out.push(dir);
                    }
                }
            }
        }
        out
    }

    pub fn system() -> Self {
        let base_dirs = icon_base_dirs();
        let user_theme = user_icon_theme();
        let themes = theme_chain(&base_dirs, user_theme.as_deref());
        let search_dirs = Self::build_search_dirs(&base_dirs, &themes);
        let pixmaps = PathBuf::from("/usr/share/pixmaps");
        Self {
            search_dirs,
            pixmaps: pixmaps.is_dir().then_some(pixmaps),
        }
    }

    pub fn with_dirs(base_dirs: Vec<PathBuf>, user_theme: Option<&str>) -> Self {
        let themes = theme_chain(&base_dirs, user_theme);
        let search_dirs = Self::build_search_dirs(&base_dirs, &themes);
        Self {
            search_dirs,
            pixmaps: None,
        }
    }

    pub fn resolve(&self, icon: &str) -> Option<PathBuf> {
        let icon = icon.trim();
        if icon.is_empty() {
            return None;
        }
        let direct = Path::new(icon);
        if direct.is_absolute() {
            return direct.is_file().then(|| direct.to_path_buf());
        }
        let stem = icon
            .strip_suffix(".png")
            .or_else(|| icon.strip_suffix(".svg"))
            .unwrap_or(icon);

        for dir in &self.search_dirs {
            for ext in ICON_EXTS {
                let candidate = dir.join(format!("{stem}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }

        if let Some(pixmaps) = &self.pixmaps {
            for ext in ICON_EXTS {
                let candidate = pixmaps.join(format!("{stem}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    /// Resolves the first existing icon from a priority-ordered list of icon names.
    pub fn resolve_first(&self, names: &[&str]) -> Option<PathBuf> {
        for name in names {
            if let Some(path) = self.resolve(name) {
                return Some(path);
            }
        }
        None
    }
}

#[repr(C)]
struct RsvgRectangle {
    x: c_double,
    y: c_double,
    width: c_double,
    height: c_double,
}

struct RsvgFns {
    new_from_file: unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> *mut c_void,
    render_document: unsafe extern "C" fn(
        *mut c_void,
        *mut cairo::ffi::cairo_t,
        *const RsvgRectangle,
        *mut *mut c_void,
    ) -> c_int,
    g_object_unref: unsafe extern "C" fn(*mut c_void),
    g_error_free: Option<unsafe extern "C" fn(*mut c_void)>,
}

fn rsvg_fns() -> Option<&'static RsvgFns> {
    static RSVG: OnceLock<Option<RsvgFns>> = OnceLock::new();
    RSVG.get_or_init(|| unsafe {
        let rsvg_name = CString::new("librsvg-2.so.2").ok()?;
        let gobj_name = CString::new("libgobject-2.0.so.0").ok()?;
        let glib_name = CString::new("libglib-2.0.so.0").ok()?;
        let rsvg = libc::dlopen(rsvg_name.as_ptr(), libc::RTLD_LAZY);
        if rsvg.is_null() {
            return None;
        }
        let gobj = libc::dlopen(gobj_name.as_ptr(), libc::RTLD_LAZY);
        if gobj.is_null() {
            return None;
        }
        let glib = libc::dlopen(glib_name.as_ptr(), libc::RTLD_LAZY);

        let s_new = CString::new("rsvg_handle_new_from_file").ok()?;
        let s_render = CString::new("rsvg_handle_render_document").ok()?;
        let s_unref = CString::new("g_object_unref").ok()?;
        let s_err = CString::new("g_error_free").ok()?;

        let p_new = libc::dlsym(rsvg, s_new.as_ptr());
        let p_render = libc::dlsym(rsvg, s_render.as_ptr());
        let p_unref = libc::dlsym(gobj, s_unref.as_ptr());
        if p_new.is_null() || p_render.is_null() || p_unref.is_null() {
            return None;
        }
        let p_err = if !glib.is_null() {
            let p = libc::dlsym(glib, s_err.as_ptr());
            if p.is_null() {
                None
            } else {
                Some(std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*mut c_void),
                >(p))
            }
        } else {
            None
        };

        Some(RsvgFns {
            new_from_file: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> *mut c_void,
            >(p_new),
            render_document: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(
                    *mut c_void,
                    *mut cairo::ffi::cairo_t,
                    *const RsvgRectangle,
                    *mut *mut c_void,
                ) -> c_int,
            >(p_render),
            g_object_unref: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void)>(
                p_unref,
            ),
            g_error_free: p_err,
        })
    })
    .as_ref()
}

/// Renders an SVG or PNG icon file into a `px x px` Cairo `ImageSurface`.
pub fn load_icon_surface(path: &Path, px: i32) -> Option<ImageSurface> {
    if px <= 0 {
        return None;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("svg") => load_svg_surface(path, px),
        Some("png") => load_png_surface(path, px),
        _ => None,
    }
}

fn load_png_surface(path: &Path, px: i32) -> Option<ImageSurface> {
    let mut f = File::open(path).ok()?;
    let src = ImageSurface::create_from_png(&mut f).ok()?;
    let sw = src.width() as f64;
    let sh = src.height() as f64;
    if sw <= 0.0 || sh <= 0.0 {
        return None;
    }
    let dst = ImageSurface::create(Format::ARgb32, px, px).ok()?;
    let cr = Context::new(&dst).ok()?;
    let scale = (px as f64 / sw).min(px as f64 / sh);
    let ox = (px as f64 - sw * scale) * 0.5;
    let oy = (px as f64 - sh * scale) * 0.5;
    cr.translate(ox, oy);
    cr.scale(scale, scale);
    let _ = cr.set_source_surface(&src, 0.0, 0.0);
    cr.source().set_filter(cairo::Filter::Best);
    let _ = cr.paint();
    drop(cr);
    Some(dst)
}

fn load_svg_surface(path: &Path, px: i32) -> Option<ImageSurface> {
    let fns = rsvg_fns()?;
    let cpath = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    let mut err: *mut c_void = std::ptr::null_mut();
    let handle = unsafe { (fns.new_from_file)(cpath.as_ptr(), &mut err) };
    if !err.is_null() {
        if let Some(free) = fns.g_error_free {
            unsafe { free(err) };
        }
    }
    if handle.is_null() {
        return None;
    }
    let dst = match ImageSurface::create(Format::ARgb32, px, px) {
        Ok(s) => s,
        Err(_) => {
            unsafe { (fns.g_object_unref)(handle) };
            return None;
        }
    };
    let ok = if let Ok(cr) = Context::new(&dst) {
        let vp = RsvgRectangle {
            x: 0.0,
            y: 0.0,
            width: px as f64,
            height: px as f64,
        };
        let mut rerr: *mut c_void = std::ptr::null_mut();
        let res = unsafe { (fns.render_document)(handle, cr.to_raw_none(), &vp, &mut rerr) };
        if !rerr.is_null() {
            if let Some(free) = fns.g_error_free {
                unsafe { free(rerr) };
            }
        }
        res != 0
    } else {
        false
    };
    unsafe { (fns.g_object_unref)(handle) };
    ok.then_some(dst)
}

struct ThemeStamp {
    gtk3: Option<SystemTime>,
    gtk4: Option<SystemTime>,
    infynitae_places: Option<SystemTime>,
}

impl ThemeStamp {
    fn current() -> Self {
        let cfg = config_dir();
        let gtk3 = cfg
            .as_ref()
            .and_then(|c| std::fs::metadata(c.join("gtk-3.0/settings.ini")).ok())
            .and_then(|m| m.modified().ok());
        let gtk4 = cfg
            .as_ref()
            .and_then(|c| std::fs::metadata(c.join("gtk-4.0/settings.ini")).ok())
            .and_then(|m| m.modified().ok());
        let infynitae_places = home_dir()
            .and_then(|h| {
                std::fs::metadata(
                    h.join(".local/share/icons/Infynitae-Papirus-Dark/48x48/places/folder.svg"),
                )
                .ok()
            })
            .and_then(|m| m.modified().ok());
        Self {
            gtk3,
            gtk4,
            infynitae_places,
        }
    }

    fn same(&self, other: &Self) -> bool {
        self.gtk3 == other.gtk3
            && self.gtk4 == other.gtk4
            && self.infynitae_places == other.infynitae_places
    }
}

struct LocalIconCache {
    search: IconSearch,
    stamp: ThemeStamp,
    last_check: Instant,
    surfaces: HashMap<(String, i32), Option<ImageSurface>>,
}

impl LocalIconCache {
    fn new() -> Self {
        Self {
            search: IconSearch::system(),
            stamp: ThemeStamp::current(),
            last_check: Instant::now(),
            surfaces: HashMap::new(),
        }
    }

    fn maybe_refresh(&mut self) {
        if self.last_check.elapsed().as_secs() < 2 {
            return;
        }
        self.last_check = Instant::now();
        let now_stamp = ThemeStamp::current();
        if !self.stamp.same(&now_stamp) {
            self.stamp = now_stamp;
            self.search = IconSearch::system();
            self.surfaces.clear();
        }
    }

    fn get_or_load(&mut self, names: &[&str], px: i32) -> Option<ImageSurface> {
        self.maybe_refresh();
        let key_name = names.first().copied().unwrap_or("").to_string();
        if key_name.is_empty() || px <= 0 {
            return None;
        }
        let key = (key_name, px);
        if let Some(cached) = self.surfaces.get(&key) {
            return cached.clone();
        }
        if self.surfaces.len() >= 512 {
            self.surfaces.clear();
        }
        let surf = self
            .search
            .resolve_first(names)
            .and_then(|path| load_icon_surface(&path, px));
        self.surfaces.insert(key, surf.clone());
        surf
    }
}

thread_local! {
    static ICON_CACHE: RefCell<Option<LocalIconCache>> = const { RefCell::new(None) };
}

/// Draws the first matching themed icon from `names` at `(x, y)` with logical size `size` (using
/// `scale` for HiDPI rasterization) and `alpha`. Returns `true` if a themed icon was drawn.
pub fn draw_themed_icon(
    cr: &Context,
    names: &[&str],
    x: f64,
    y: f64,
    size: f64,
    scale: f64,
    alpha: f64,
) -> bool {
    let scale = scale.clamp(1.0, 4.0);
    let px = (size * scale).round().max(1.0) as i32;
    let surf = ICON_CACHE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let cache = slot.get_or_insert_with(LocalIconCache::new);
        cache.get_or_load(names, px)
    });
    let Some(surf) = surf else {
        return false;
    };
    let _ = cr.save();
    cr.translate(x.round(), y.round());
    let draw_scale = size / px as f64;
    cr.scale(draw_scale, draw_scale);
    let _ = cr.set_source_surface(&surf, 0.0, 0.0);
    if alpha >= 0.999 {
        let _ = cr.paint();
    } else {
        let _ = cr.paint_with_alpha(alpha.clamp(0.0, 1.0));
    }
    let _ = cr.restore();
    true
}

/// Returns priority-ordered XDG icon names for a file/folder entry.
pub fn entry_icon_names(mime: &str, name: &str, is_dir: bool) -> &'static [&'static str] {
    if is_dir {
        let lower = name.to_ascii_lowercase();
        return match lower.as_str() {
            "downloads" => &["folder-downloads", "folder-download", "folder"],
            "documents" => &["folder-documents", "folder"],
            "pictures" | "photos" => &["folder-pictures", "folder-images", "folder"],
            "music" => &["folder-music", "folder-sound", "folder"],
            "videos" => &["folder-videos", "folder"],
            "desktop" => &["user-desktop", "folder-desktop", "folder"],
            "templates" => &["folder-templates", "folder"],
            "public" => &["folder-publicshare", "folder"],
            "projects" | "src" | "code" => &["folder-development", "folder-script", "folder"],
            "games" => &["folder-games", "folder"],
            ".git" => &["folder-git", "folder"],
            _ => &["folder", "inode-directory"],
        };
    }

    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    // Extension fast-paths for developer/desktop files whose MIME might be generic text/octet-stream
    if let Some(ref e) = ext {
        match e.as_str() {
            "rs" => {
                return &[
                    "text-rust",
                    "text-x-rust",
                    "text-x-script",
                    "text-x-generic",
                ]
            }
            "py" => return &["text-x-python", "text-x-script", "text-x-generic"],
            "js" | "mjs" | "cjs" => {
                return &[
                    "text-x-javascript",
                    "application-javascript",
                    "text-x-script",
                ]
            }
            "ts" | "tsx" => return &["text-x-typescript", "text-x-javascript", "text-x-script"],
            "c" | "h" => return &["text-x-csrc", "text-x-c", "text-x-generic"],
            "cpp" | "cc" | "cxx" | "hpp" => {
                return &["text-x-c++src", "text-x-c++", "text-x-generic"]
            }
            "sh" | "bash" | "zsh" => {
                return &[
                    "application-x-shellscript",
                    "text-x-script",
                    "text-x-generic",
                ]
            }
            "json" | "jsonc" => return &["application-json", "text-x-script", "text-x-generic"],
            "toml" | "yaml" | "yml" | "ini" | "conf" | "cfg" => {
                return &["text-x-generic", "application-x-desktop", "text-plain"]
            }
            "md" | "markdown" => return &["text-x-markdown", "text-markdown", "text-x-generic"],
            "html" | "htm" => return &["text-html", "text-x-generic"],
            "css" | "scss" => return &["text-css", "text-x-generic"],
            "pdf" => return &["application-pdf", "x-office-document", "text-x-generic"],
            "zip" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "zst" | "7z" | "rar" => {
                return &[
                    "application-x-archive",
                    "package-x-generic",
                    "application-zip",
                ]
            }
            "iso" | "img" => {
                return &[
                    "application-x-cd-image",
                    "media-optical",
                    "application-x-archive",
                ]
            }
            "deb" | "rpm" | "pkg" => return &["application-x-deb", "package-x-generic"],
            "appimage" => return &["application-x-executable", "application-x-appimage"],
            "exe" | "msi" => {
                return &[
                    "application-x-ms-dos-executable",
                    "application-x-executable",
                ]
            }
            "desktop" => return &["application-x-desktop", "application-x-executable"],
            "ttf" | "otf" | "woff" | "woff2" => {
                return &["font-x-generic", "application-x-font-ttf"]
            }
            "flac" | "mp3" | "ogg" | "opus" | "wav" | "m4a" | "aac" => {
                return &["audio-x-generic", "audio-mpeg"]
            }
            "mp4" | "mkv" | "webm" | "mov" | "avi" | "flv" => {
                return &["video-x-generic", "video-mp4"]
            }
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "ico" | "avif" => {
                return &["image-x-generic", "image-png"]
            }
            "doc" | "docx" | "odt" | "rtf" => {
                return &["x-office-document", "application-msword", "text-x-generic"]
            }
            "xls" | "xlsx" | "ods" | "csv" => {
                return &["x-office-spreadsheet", "text-csv", "text-x-generic"]
            }
            "ppt" | "pptx" | "odp" => return &["x-office-presentation", "x-office-document"],
            _ => {}
        }
    }

    if mime.starts_with("image/") {
        &["image-x-generic", "image-png"]
    } else if mime.starts_with("video/") {
        &["video-x-generic", "video-mp4"]
    } else if mime.starts_with("audio/") {
        &["audio-x-generic", "audio-mpeg"]
    } else if mime == "application/pdf" {
        &["application-pdf", "x-office-document"]
    } else if mime.contains("zip")
        || mime.contains("tar")
        || mime.contains("gzip")
        || mime.contains("compressed")
        || mime.contains("archive")
    {
        &["application-x-archive", "package-x-generic"]
    } else if mime.contains("executable") || mime.contains("sharedlib") {
        &["application-x-executable", "application-octet-stream"]
    } else if mime.starts_with("font/") {
        &["font-x-generic"]
    } else if mime.starts_with("text/") || mime.contains("json") || mime.contains("xml") {
        &["text-x-generic", "text-plain"]
    } else {
        &["application-octet-stream", "unknown", "text-x-generic"]
    }
}

/// Priority-ordered XDG icon names for a sidebar Places folder.
pub fn place_folder_icon_names(name: &str, is_home: bool) -> &'static [&'static str] {
    if is_home {
        return &["user-home", "folder-home", "folder"];
    }
    entry_icon_names("", name, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_places_and_mimetypes_in_theme_order() {
        let tmp =
            std::env::temp_dir().join(format!("infynitae-ui-icons-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let child = tmp.join("Infynitae-Test");
        let parent = tmp.join("Parent-Test");
        std::fs::create_dir_all(child.join("48x48/places")).unwrap();
        std::fs::create_dir_all(parent.join("48x48/places")).unwrap();
        std::fs::create_dir_all(parent.join("48x48/mimetypes")).unwrap();
        std::fs::write(
            child.join("index.theme"),
            "[Icon Theme]\nName=Infynitae-Test\nInherits=Parent-Test\n",
        )
        .unwrap();
        let child_folder = child.join("48x48/places/folder.svg");
        let parent_folder = parent.join("48x48/places/folder.svg");
        let parent_pdf = parent.join("48x48/mimetypes/application-pdf.svg");
        std::fs::write(&child_folder, "<svg/>").unwrap();
        std::fs::write(&parent_folder, "<svg/>").unwrap();
        std::fs::write(&parent_pdf, "<svg/>").unwrap();

        let search = IconSearch::with_dirs(vec![tmp.clone()], Some("Infynitae-Test"));
        assert_eq!(search.resolve("folder"), Some(child_folder));
        assert_eq!(
            search.resolve_first(&["missing-icon", "application-pdf"]),
            Some(parent_pdf)
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn entry_icon_names_maps_common_types() {
        assert_eq!(
            entry_icon_names("", "Downloads", true)[0],
            "folder-downloads"
        );
        assert_eq!(entry_icon_names("", "main.rs", false)[0], "text-rust");
        assert_eq!(
            entry_icon_names("application/pdf", "doc.pdf", false)[0],
            "application-pdf"
        );
        assert_eq!(
            entry_icon_names("audio/flac", "track.flac", false)[0],
            "audio-x-generic"
        );
        assert_eq!(
            entry_icon_names("video/mp4", "clip.mp4", false)[0],
            "video-x-generic"
        );
    }
}
