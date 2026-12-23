//! Persistent auto-saved notebook pages for `infynitae-calc`.
//!
//! Stored as plain UTF-8 files under `$XDG_STATE_HOME/infynitae/calc` (or
//! `$HOME/.local/state/infynitae/calc`):
//! - `index`: `<id>\t<title>` one per line, in display order, plus `active\t<id>` on the first line.
//! - `<id>.txt`: the raw UTF-8 scratchpad text of each page.
//!
//! Every write uses temp-file + atomic rename so a crash or power cut never truncates saved notes.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub id: String,
    pub title: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notebook {
    pub pages: Vec<Page>,
    pub active: usize,
}

impl Default for Notebook {
    fn default() -> Self {
        Self {
            pages: vec![Page {
                id: "quick".into(),
                title: "Quick".into(),
                text: String::new(),
            }],
            active: 0,
        }
    }
}

/// Default state directory: `$XDG_STATE_HOME/infynitae/calc` or `$HOME/.local/state/infynitae/calc`.
pub fn default_dir() -> Option<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("infynitae/calc"));
    }
    let home = env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".local/state/infynitae/calc"))
}

pub fn load(dir: &Path) -> Notebook {
    let index_path = dir.join("index");
    let Ok(raw) = fs::read_to_string(&index_path) else {
        return Notebook::default();
    };
    let mut active_id: Option<String> = None;
    let mut pages = Vec::new();
    for line in raw.lines() {
        let Some((a, b)) = line.split_once('\t') else {
            continue;
        };
        if a == "active" {
            active_id = Some(b.to_string());
            continue;
        }
        if !is_safe_id(a) {
            continue;
        }
        let text = fs::read_to_string(dir.join(format!("{a}.txt"))).unwrap_or_default();
        let title = if b.trim().is_empty() {
            "Untitled".to_string()
        } else {
            b.trim().to_string()
        };
        pages.push(Page {
            id: a.to_string(),
            title,
            text,
        });
    }
    if pages.is_empty() {
        return Notebook::default();
    }
    let active = active_id
        .as_deref()
        .and_then(|id| pages.iter().position(|p| p.id == id))
        .unwrap_or(0);
    Notebook { pages, active }
}

pub fn save(dir: &Path, nb: &Notebook) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let mut index = String::new();
    if let Some(p) = nb.pages.get(nb.active) {
        index.push_str("active\t");
        index.push_str(&p.id);
        index.push('\n');
    }
    for p in &nb.pages {
        let title = p.title.replace(['\t', '\n', '\r'], " ");
        index.push_str(&p.id);
        index.push('\t');
        index.push_str(title.trim());
        index.push('\n');
        write_atomic(&dir.join(format!("{}.txt", p.id)), p.text.as_bytes())?;
    }
    write_atomic(&dir.join("index"), index.as_bytes())?;
    // Remove orphaned `.txt` files for deleted pages.
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Some(s) = name.to_str() else { continue };
            let Some(stem) = s.strip_suffix(".txt") else {
                continue;
            };
            if is_safe_id(stem) && !nb.pages.iter().any(|p| p.id == stem) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}

/// Allocates a unique safe filename id for a newly created page.
pub fn next_page_id(existing: &[Page]) -> String {
    let mut n = existing.len() + 1;
    loop {
        let cand = format!("note-{n}");
        if !existing.iter().any(|p| p.id == cand) {
            return cand;
        }
        n += 1;
    }
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, data).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_saves_pages_active_index_and_prunes_deleted() {
        let dir = env::temp_dir().join(format!("infynitae-calc-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let mut nb = Notebook {
            pages: vec![
                Page {
                    id: "quick".into(),
                    title: "Quick".into(),
                    text: "2 + 2\n".into(),
                },
                Page {
                    id: "stalzone".into(),
                    title: "Stalzone".into(),
                    text: "loot = 250k\nloot / 4".into(),
                },
            ],
            active: 1,
        };
        save(&dir, &nb).unwrap();
        let loaded = load(&dir);
        assert_eq!(loaded, nb);

        nb.pages.remove(1);
        nb.active = 0;
        save(&dir, &nb).unwrap();
        assert!(!dir.join("stalzone.txt").exists());
        assert_eq!(load(&dir), nb);

        let _ = fs::remove_dir_all(&dir);
    }
}
