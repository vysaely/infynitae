//! Remembered per-app window sizes across launches, independent of `SESSION_RESTORE`.
//!
//! When a normal (non-dialog, non-fullscreen, non-maximized) window closes or finishes an
//! interactive resize, its size is saved under its Wayland `app_id` so the next time that app
//! starts it opens at the size the user gave it instead of a tiny fallback. Stored in
//! `$XDG_STATE_HOME/infynitae/window-sizes` as plain `app_id WxH` lines (capped at 256 entries).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Minimum window size worth remembering: smaller sizes are usually splash screens, tiny tool
/// popups, or GTK 3 / Firefox unmaximized fallbacks (`240x292`).
const MIN_REMEMBER_W: i32 = 320;
const MIN_REMEMBER_H: i32 = 200;
const MAX_ENTRIES: usize = 256;

/// `$XDG_STATE_HOME/infynitae/window-sizes`, else `~/.local/state/infynitae/window-sizes`.
pub fn default_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state.join("infynitae/window-sizes"))
}

#[derive(Debug, Default)]
pub struct AppSizes {
    sizes: BTreeMap<String, (i32, i32)>,
    path: Option<PathBuf>,
}

impl AppSizes {
    /// In-memory only (used by tests and headless sessions so host state is never touched).
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Loads saved sizes from `path` (missing or corrupt lines are skipped) and persists future
    /// updates there.
    pub fn load(path: PathBuf) -> Self {
        let mut sizes = BTreeMap::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines() {
                if let Some((app, sz)) = parse_line(line)
                    && sizes.len() < MAX_ENTRIES
                {
                    sizes.insert(app, sz);
                }
            }
        }
        Self {
            sizes,
            path: Some(path),
        }
    }

    /// The remembered size for `app_id`, clamped to `room` if given.
    pub fn get(&self, app_id: &str, room: Option<(i32, i32)>) -> Option<(i32, i32)> {
        let key = sanitize_app_id(app_id)?;
        let &(w, h) = self.sizes.get(key)?;
        Some(match room {
            Some((rw, rh)) => (w.min(rw.max(1)), h.min(rh.max(1))),
            None => (w, h),
        })
    }

    /// Records `(w, h)` for `app_id` when it is large enough to be a real window and changed.
    pub fn record(&mut self, app_id: &str, size: (i32, i32)) {
        if size.0 < MIN_REMEMBER_W || size.1 < MIN_REMEMBER_H {
            return;
        }
        let Some(key) = sanitize_app_id(app_id) else {
            return;
        };
        if self.sizes.get(key) == Some(&size) {
            return;
        }
        if !self.sizes.contains_key(key)
            && self.sizes.len() >= MAX_ENTRIES
            && let Some(first) = self.sizes.keys().next().cloned()
        {
            self.sizes.remove(&first);
        }
        self.sizes.insert(key.to_owned(), size);
        if let Some(path) = &self.path {
            let _ = save_atomic(path, &self.sizes);
        }
    }
}

fn sanitize_app_id(app_id: &str) -> Option<&str> {
    let trimmed = app_id.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.bytes().any(|b| b <= b' ' || b == 0x7f)
    {
        return None;
    }
    Some(trimmed)
}

fn parse_line(line: &str) -> Option<(String, (i32, i32))> {
    let mut parts = line.split_whitespace();
    let app = sanitize_app_id(parts.next()?)?;
    let dims = parts.next()?;
    let (w_s, h_s) = dims.split_once('x')?;
    let w: i32 = w_s.parse().ok()?;
    let h: i32 = h_s.parse().ok()?;
    if w < MIN_REMEMBER_W || h < MIN_REMEMBER_H || w > 16384 || h > 16384 {
        return None;
    }
    Some((app.to_owned(), (w, h)))
}

fn save_atomic(path: &Path, sizes: &BTreeMap<String, (i32, i32)>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out = String::new();
    for (app, (w, h)) in sizes {
        use std::fmt::Write;
        let _ = writeln!(out, "{app} {w}x{h}");
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, out)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_persists_clamps_and_ignores_tiny_fallbacks() {
        let dir = std::env::temp_dir().join(format!("infynitae-app-sizes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("window-sizes");

        let mut store = AppSizes::load(path.clone());
        // Firefox's tiny 240x292 fallback must never be saved
        store.record("firefox", (240, 292));
        assert_eq!(store.get("firefox", None), None);

        store.record("firefox", (1400, 900));
        assert_eq!(store.get("firefox", None), Some((1400, 900)));
        assert_eq!(store.get("firefox", Some((1280, 720))), Some((1280, 720)));

        // Reload from disk
        let reloaded = AppSizes::load(path);
        assert_eq!(reloaded.get("firefox", None), Some((1400, 900)));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
