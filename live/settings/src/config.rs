//! Reading the config as the shell does, and the one command that changes a key. The edge's
//! Settings cards and the System window both write through `change_command`.

use crate::After;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// A config line's key and its raw value (`export ` allowed); a comment line gives a key starting
/// with `#` that matches nothing.
pub fn line_pair(raw: &str) -> Option<(&str, &str)> {
    let p = raw.trim_start_matches([' ', '\t']);
    let p = p.strip_prefix("export ").map_or(p, |r| r.trim_start());
    p.split_once('=')
}

/// Whether a switch's value means on: 1, true, yes or on in any case, the words the compositor
/// (`parse_bool`) and the shell (`infy_on` in live/config.sh) take.
pub fn is_on(v: &str) -> bool {
    ["1", "true", "yes", "on"]
        .iter()
        .any(|w| v.trim().eq_ignore_ascii_case(w))
}

/// A config value as the shell reads it: quoted parts joined (`'O'\''Reilly'` is `O'Reilly`,
/// as `settings.sh` writes an apostrophe), up to the first blank outside quotes.
pub fn value_text(v: &str) -> String {
    let mut out = String::new();
    let mut it = v.trim_end_matches(['\n', '\r']).chars();
    while let Some(c) = it.next() {
        match c {
            '\'' => out.extend(it.by_ref().take_while(|&c| c != '\'')),
            '"' => {
                while let Some(c) = it.next() {
                    match c {
                        '"' => break,
                        '\\' => match it.next() {
                            Some(n @ ('"' | '\\' | '$' | '`')) => out.push(n),
                            Some(n) => {
                                out.push('\\');
                                out.push(n);
                            }
                            None => out.push('\\'),
                        },
                        c => out.push(c),
                    }
                }
            }
            '\\' => out.extend(it.next()),
            ' ' | '\t' => break,
            c => out.push(c),
        }
    }
    out
}

/// A word quoted for sh.
pub fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// `KEY=value` lines as a map (values unquoted as the shell reads them).
pub fn parse_config(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let Some((k, v)) = line_pair(line) else {
            continue;
        };
        if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        out.insert(k.to_string(), value_text(v));
    }
    out
}

/// The Infynitae checkout the desktop scripts run from, as they resolve it: the one install.sh
/// recorded in `~/.config/infynitae/checkout` (its first line), else `~/infynitae`.
pub fn checkout_dir(home: &Path) -> PathBuf {
    std::fs::read_to_string(home.join(".config/infynitae/checkout"))
        .ok()
        .and_then(|s| {
            s.lines()
                .next()
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| home.join("infynitae"))
}

/// The config as the settings read it: the owner's lines, and the shipped defaults.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigData {
    pub now: HashMap<String, String>,
    pub default: HashMap<String, String>,
    /// every program name found on PATH (for `Setting::needs`)
    pub programs: HashSet<String>,
}

impl ConfigData {
    /// The owner's config, the checkout's `config/config` and the programs in `path` (a PATH
    /// value). A file that cannot be read gives no lines: a new install has no config yet.
    pub fn read(config: &Path, defaults: &Path, path: &str) -> ConfigData {
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
        let mut programs = HashSet::new();
        for dir in path.split(':').filter(|d| !d.is_empty()) {
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    if let Some(n) = e.file_name().to_str() {
                        programs.insert(n.to_string());
                    }
                }
            }
        }
        ConfigData {
            now: parse_config(&read(config)),
            default: parse_config(&read(defaults)),
            programs,
        }
    }

    /// The value in effect: the owner's line, else the default, else "".
    pub fn value(&self, key: &str) -> &str {
        self.now
            .get(key)
            .or_else(|| self.default.get(key))
            .map(String::as_str)
            .unwrap_or("")
    }

    pub fn has(&self, program: &str) -> bool {
        self.programs.contains(program)
    }
}

/// Shell snippet that resolves `_d` to the active Infynitae checkout: `$INFYNITAE_DIR` if set,
/// else the first line of `~/.config/infynitae/checkout`, else `~/infynitae`.
pub const RESOLVE_CHECKOUT_SH: &str = r#"_d="${INFYNITAE_DIR:-}"; if [ -z "$_d" ] && [ -r "$HOME/.config/infynitae/checkout" ]; then read -r _d < "$HOME/.config/infynitae/checkout"; fi; _d="${_d:-$HOME/infynitae}""#;

/// The command a change runs: the old value logged (Undo reads it), the new one set, then the
/// key's reload.
pub fn change_command(key: &str, old: Option<&str>, new: &str, after: After) -> String {
    let s = "sh \"$_d/live/settings.sh\"";
    let old = old.map_or("-".to_string(), sq);
    let mut cmd = format!(
        "{RESOLVE_CHECKOUT_SH}; {s} log {key} {old} && {s} set {key} {} >/dev/null 2>&1",
        sq(new)
    );
    if let After::Reload(part) = after {
        cmd += &format!(" && sh \"$_d/live/infynitae-reload\" {part} >/dev/null 2>&1");
    }
    cmd
}

pub const PLUS_LINE_EDITORS: &[&str] = &["nano", "vim", "nvim", "vi", "micro"];

/// Builds the terminal editor shell command, jumping to `+N` for editors that accept it and quoting
/// every value with `sq`.
pub fn open_file_command(editor: Option<&str>, path: &Path, line: Option<usize>) -> String {
    let ed = editor
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("nano");
    // EDITOR can carry its own arguments ("code --wait", "nvim -p"): each word quoted on its own
    let words: Vec<&str> = ed.split_whitespace().collect();
    let ed_words = words.iter().map(|w| sq(w)).collect::<Vec<_>>().join(" ");
    let first = words.first().copied().unwrap_or("nano");
    let bin = Path::new(first)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(first);
    let path_str = path.to_string_lossy();
    if let Some(n) = line.filter(|_| PLUS_LINE_EDITORS.contains(&bin)) {
        format!(
            "sh \"$HOME/.local/bin/xdg-terminal-exec\" {} {} {}",
            ed_words,
            sq(&format!("+{n}")),
            sq(&path_str),
        )
    } else {
        format!(
            "sh \"$HOME/.local/bin/xdg-terminal-exec\" {} {}",
            ed_words,
            sq(&path_str),
        )
    }
}

/// A key of `config/config`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub key: String,
    pub default_val: String,
    pub comment: String,
}

fn parse_key_value(line: &str) -> Option<(&str, String)> {
    let l = line.trim_start();
    if l.starts_with('#') {
        return None;
    }
    let (k, v) = l.split_once('=')?;
    let first = k.chars().next()?;
    if !(first.is_ascii_alphabetic() || first == '_')
        || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    Some((k, value_text(v)))
}

/// The keys of `config/config` that `keep` takes, in file order, each with its default and the
/// first comment line under it; a key set twice keeps its place and takes the later value.
pub fn file_entries(defaults_text: &str, keep: impl Fn(&str) -> bool) -> Vec<FileEntry> {
    let lines: Vec<&str> = defaults_text.lines().collect();
    let mut out: Vec<FileEntry> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();

    for (i, line) in lines.iter().enumerate() {
        let Some((key, default_val)) = parse_key_value(line) else {
            continue;
        };
        if !keep(key) {
            continue;
        }
        let mut comment = String::new();
        for next in lines.iter().skip(i + 1) {
            let trimmed = next.trim();
            let Some(after_hash) = trimmed.strip_prefix('#') else {
                break;
            };
            let text = after_hash.trim();
            if !text.is_empty() {
                comment = text.to_string();
                break;
            }
        }
        if let Some(&pos) = positions.get(key) {
            out[pos].default_val = default_val;
            out[pos].comment = comment;
        } else {
            positions.insert(key.to_string(), out.len());
            out.push(FileEntry {
                key: key.to_string(),
                default_val,
                comment,
            });
        }
    }
    out
}

/// Maps each active `KEY=...` in the owner's config file to its 1-based line number.
pub fn parse_user_lines(user_text: &str) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for (idx, line) in user_text.lines().enumerate() {
        if let Some((key, _)) = parse_key_value(line) {
            map.insert(key.to_string(), idx + 1);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_on_takes_the_compositors_words() {
        for w in ["1", "true", "TRUE", "yes", "Yes", "on", " ON "] {
            assert!(is_on(w), "{w:?}");
        }
        for w in ["0", "false", "no", "off", "", "enabled", "2"] {
            assert!(!is_on(w), "{w:?}");
        }
    }
}
