//! The Shortcuts page: the compositor's actions with their built-in chords
//! (`crates/infynitae-core/src/input/keys.rs`, `ACTION_NAMES`), each one `BIND_*` line of the
//! config, and the owner's own `EXEC_*` commands. The edge's shortcut list (Super+/) reads the same.

use crate::{After, Control, Setting};
use std::collections::HashMap;

const MOD_ORDER: [&str; 4] = ["SUPER", "CTRL", "ALT", "SHIFT"];

/// A shortcut row: the `BIND_*` key, its name, the chords the compositor binds when the key is unset.
const fn bind(key: &'static str, name: &'static str, defaults: &'static [&'static str]) -> Setting {
    bind_needs(key, name, defaults, &[])
}

const fn bind_needs(
    key: &'static str,
    name: &'static str,
    defaults: &'static [&'static str],
    needs: &'static [&'static str],
) -> Setting {
    Setting {
        key,
        name,
        says: "",
        control: Control::Chord(defaults),
        after: After::Save,
        more: false,
        needs,
        also: &[],
    }
}

const WINDOWS: &[Setting] = &[
    bind("BIND_WINDOWS", "List open windows", &["SUPER+L"]),
    bind("BIND_FIT", "Fit window to view", &["SUPER+F"]),
    bind(
        "BIND_FULLSCREEN",
        "Toggle window fullscreen",
        &["SUPER+SHIFT+F"],
    ),
    bind("BIND_CLOSE", "Close focused window", &["SUPER+SHIFT+C"]),
    bind(
        "BIND_FORCE_CLOSE",
        "Force close window",
        &["SUPER+SHIFT+DELETE"],
    ),
    bind("BIND_FOCUS_NEXT", "Focus next window", &["SUPER+TAB"]),
    bind(
        "BIND_FOCUS_LEFT",
        "Focus window on the left",
        &["SUPER+LEFT"],
    ),
    bind(
        "BIND_FOCUS_RIGHT",
        "Focus window on the right",
        &["SUPER+RIGHT"],
    ),
    bind("BIND_FOCUS_UP", "Focus window above", &["SUPER+UP"]),
    bind("BIND_FOCUS_DOWN", "Focus window below", &["SUPER+DOWN"]),
    bind(
        "BIND_TEARING",
        "Allow fullscreen tearing",
        &["SUPER+SHIFT+O", "SUPER+SHIFT+T"],
    ),
    bind("BIND_KEEP_ON_TOP", "Keep window on top", &["SUPER+SHIFT+K"]),
    bind("BIND_WINDOW_MENU", "Open window menu", &["SUPER+M"]),
    bind(
        "BIND_CLUSTER_LAYOUT",
        "Pull cluster together",
        &["SUPER+SHIFT+G"],
    ),
    bind("BIND_CLUSTER_BY_APP", "Sort cluster by app", &[]),
];

const CANVAS: &[Setting] = &[
    bind(
        "BIND_OVERVIEW",
        "Toggle canvas overview",
        &["SUPER+SHIFT+TAB"],
    ),
    bind("BIND_RECENTER", "Recenter and reset zoom", &["SUPER+SPACE"]),
    bind(
        "BIND_RECENTER_KEEP_ZOOM",
        "Recenter, keep zoom",
        &["SUPER+SHIFT+SPACE"],
    ),
    bind("BIND_BACK", "Go back in view history", &[]),
];

const APPS: &[Setting] = &[
    bind("BIND_TERMINAL", "Open a terminal", &["SUPER+Q"]),
    bind("BIND_FILE_MANAGER", "Open file manager", &["SUPER+E"]),
    bind("BIND_LAUNCHER", "Open app launcher", &["SUPER+W"]),
    bind("BIND_CLIPBOARD", "Open clipboard history", &["SUPER+V"]),
    bind(
        "BIND_SYSTEM_MONITOR",
        "Open system monitor",
        &["SUPER+SHIFT+ESC"],
    ),
];

const SCREENSHOTS: &[Setting] = &[
    bind(
        "BIND_SCREENSHOT",
        "Capture full screenshot",
        &["SUPER+SHIFT+S", "PRINT"],
    ),
    bind(
        "BIND_REGION_SCREENSHOT",
        "Capture region screenshot",
        &["SUPER+S", "SUPER+SHIFT+R"],
    ),
    bind("BIND_PRIVACY", "Toggle privacy mode", &["SUPER+SHIFT+P"]),
    bind_needs(
        "BIND_SAVE_REPLAY",
        "Save the replay",
        &["SUPER+ALT+C"],
        &["infynitae-recorder"],
    ),
    bind_needs(
        "BIND_RECORD",
        "Toggle screen recording",
        &["SUPER+ALT+P", "SUPER+ALT+R"],
        &["infynitae-recorder"],
    ),
];

const SYSTEM: &[Setting] = &[
    bind("BIND_LOCK", "Lock the screen", &["SUPER+SHIFT+L"]),
    bind("BIND_CONTROL", "Open control panel", &["SUPER+A"]),
    bind("BIND_RELOAD", "Reload shell UI", &["SUPER+SHIFT+BACKSPACE"]),
    bind("BIND_IDLE_INHIBIT", "Stay awake", &["SUPER+SHIFT+I"]),
    bind(
        "BIND_SHORTCUTS",
        "Show keyboard shortcuts",
        &["SUPER+SLASH", "SUPER+F1"],
    ),
];

/// The page's headings, in order, with their rows.
pub const TABLES: [(&str, &[Setting]); 5] = [
    ("Windows", WINDOWS),
    ("Canvas", CANVAS),
    ("Apps", APPS),
    ("Screenshots and recording", SCREENSHOTS),
    ("System", SYSTEM),
];

/// A shortcut as the config has it now: a built-in action or an `EXEC_*` command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRow {
    pub key: String,
    pub name: String,
    pub chords: Vec<String>,
    /// the command of an `EXEC_*` row
    pub exec_command: Option<String>,
    /// the heading it is listed under
    pub heading: &'static str,
}

/// Every shortcut with the chords `config` gives it: the built-in actions in table order, then
/// the `EXEC_*` commands by key.
pub fn shortcut_rows(config: &HashMap<String, String>) -> Vec<KeyRow> {
    let mut out: Vec<KeyRow> = TABLES
        .iter()
        .flat_map(|(heading, table)| table.iter().map(move |s| (*heading, s)))
        .map(|(heading, s)| {
            let Control::Chord(defaults) = s.control else {
                unreachable!("the shortcut tables hold only chords")
            };
            KeyRow {
                key: s.key.to_string(),
                name: s.name.to_string(),
                chords: chords_of(config, s.key, defaults),
                exec_command: None,
                heading,
            }
        })
        .collect();
    let mut exec: Vec<(&String, &String)> =
        config.iter().filter(|(k, _)| is_safe_exec_key(k)).collect();
    exec.sort();
    for (key, val) in exec {
        let (chord, command) = match val.split_once(':') {
            Some((c, cmd)) => (normalize_chord(c), cmd.trim().to_string()),
            None => (String::new(), val.trim().to_string()),
        };
        out.push(KeyRow {
            key: key.clone(),
            name: if command.is_empty() {
                fallback_exec_name(key)
            } else {
                command.clone()
            },
            chords: if chord.is_empty() {
                vec![]
            } else {
                vec![chord]
            },
            exec_command: Some(command),
            heading: "Apps",
        });
    }
    out
}

/// The chords a `BIND_*` key binds: its config line's, else the built-in ones.
pub fn chords_of(config: &HashMap<String, String>, key: &str, defaults: &[&str]) -> Vec<String> {
    match config.get(key) {
        Some(v) => parse_bind_chords(v),
        None => defaults.iter().map(|c| (*c).to_string()).collect(),
    }
}

/// A chord as people read it: "Super+Shift+L".
pub fn chord_words(chord: &str) -> String {
    chord_cap_labels(chord).join("+")
}

fn is_safe_exec_key(key: &str) -> bool {
    key.strip_prefix("EXEC_")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

fn fallback_exec_name(key: &str) -> String {
    let raw = key.strip_prefix("EXEC_").unwrap_or(key);
    let mut s = raw.replace('_', " ").to_lowercase();
    if let Some(first) = s.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    s
}

/// Normalizes a config key name into canonical `keys.rs` spelling.
fn canonical_key_token(token: &str) -> Option<&'static str> {
    let upper = token.trim().to_ascii_uppercase();
    Some(match upper.as_str() {
        "ESC" | "ESCAPE" => "ESC",
        "1" => "1",
        "2" => "2",
        "3" => "3",
        "4" => "4",
        "5" => "5",
        "6" => "6",
        "7" => "7",
        "8" => "8",
        "9" => "9",
        "0" => "0",
        "MINUS" => "MINUS",
        "EQUAL" => "EQUAL",
        "BACKSPACE" => "BACKSPACE",
        "TAB" => "TAB",
        "Q" => "Q",
        "W" => "W",
        "E" => "E",
        "R" => "R",
        "T" => "T",
        "Y" => "Y",
        "U" => "U",
        "I" => "I",
        "O" => "O",
        "P" => "P",
        "BRACKETLEFT" => "BRACKETLEFT",
        "BRACKETRIGHT" => "BRACKETRIGHT",
        "RETURN" | "ENTER" => "RETURN",
        "A" => "A",
        "S" => "S",
        "D" => "D",
        "F" => "F",
        "G" => "G",
        "H" => "H",
        "J" => "J",
        "K" => "K",
        "L" => "L",
        "SEMICOLON" => "SEMICOLON",
        "APOSTROPHE" => "APOSTROPHE",
        "GRAVE" => "GRAVE",
        "BACKSLASH" => "BACKSLASH",
        "Z" => "Z",
        "X" => "X",
        "C" => "C",
        "V" => "V",
        "B" => "B",
        "N" => "N",
        "M" => "M",
        "COMMA" => "COMMA",
        "PERIOD" | "DOT" => "PERIOD",
        "SLASH" => "SLASH",
        "SPACE" => "SPACE",
        "F1" => "F1",
        "F2" => "F2",
        "F3" => "F3",
        "F4" => "F4",
        "F5" => "F5",
        "F6" => "F6",
        "F7" => "F7",
        "F8" => "F8",
        "F9" => "F9",
        "F10" => "F10",
        "F11" => "F11",
        "F12" => "F12",
        "PRINT" => "PRINT",
        "HOME" => "HOME",
        "UP" => "UP",
        "PAGEUP" => "PAGEUP",
        "LEFT" => "LEFT",
        "RIGHT" => "RIGHT",
        "END" => "END",
        "DOWN" => "DOWN",
        "PAGEDOWN" => "PAGEDOWN",
        "INSERT" => "INSERT",
        "DELETE" => "DELETE",
        "BTN_LEFT" | "MOUSE_LEFT" => "BTN_LEFT",
        "BTN_RIGHT" | "MOUSE_RIGHT" => "BTN_RIGHT",
        "BTN_MIDDLE" | "MOUSE_MIDDLE" => "BTN_MIDDLE",
        "BTN_SIDE" | "MOUSE_SIDE" => "BTN_SIDE",
        "BTN_EXTRA" | "MOUSE_EXTRA" => "BTN_EXTRA",
        _ => return None,
    })
}

/// Normalizes a config chord (`logo + shift + enter` -> `SUPER+SHIFT+RETURN`).
pub fn normalize_chord(text: &str) -> String {
    let mut mods = [false; 4];
    let mut key: Option<&str> = None;
    for raw in text.split('+') {
        let up = raw.trim().to_ascii_uppercase();
        if up.is_empty() {
            continue;
        }
        match up.as_str() {
            "SUPER" | "LOGO" | "WIN" | "MOD4" => mods[0] = true,
            "CTRL" | "CONTROL" => mods[1] = true,
            "ALT" => mods[2] = true,
            "SHIFT" => mods[3] = true,
            _ => {
                if key.is_some() {
                    return String::new();
                }
                key = canonical_key_token(&up);
                if key.is_none() {
                    return String::new();
                }
            }
        }
    }
    let Some(k) = key else {
        return String::new();
    };
    let mut parts: Vec<&str> = MOD_ORDER
        .iter()
        .zip(mods)
        .filter_map(|(&name, on)| on.then_some(name))
        .collect();
    parts.push(k);
    parts.join("+")
}

fn parse_bind_chords(value: &str) -> Vec<String> {
    let t = value.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    t.split(',')
        .map(normalize_chord)
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn cap_label(token: &str) -> &str {
    match token {
        "SUPER" => "Super",
        "CTRL" => "Ctrl",
        "ALT" => "Alt",
        "SHIFT" => "Shift",
        "RETURN" | "ENTER" => "Enter",
        "BACKSPACE" => "Backspace",
        "ESC" | "ESCAPE" => "Esc",
        "DELETE" => "Del",
        "INSERT" => "Ins",
        "PAGEUP" => "PgUp",
        "PAGEDOWN" => "PgDn",
        "HOME" => "Home",
        "END" => "End",
        "TAB" => "Tab",
        "SPACE" => "Space",
        "PRINT" => "Print",
        "LEFT" => "Left",
        "RIGHT" => "Right",
        "UP" => "Up",
        "DOWN" => "Down",
        "MINUS" => "-",
        "EQUAL" => "=",
        "BRACKETLEFT" => "[",
        "BRACKETRIGHT" => "]",
        "SEMICOLON" => ";",
        "APOSTROPHE" => "'",
        "GRAVE" => "`",
        "BACKSLASH" => "\\",
        "COMMA" => ",",
        "PERIOD" => ".",
        "SLASH" => "/",
        "BTN_LEFT" => "Left click",
        "BTN_RIGHT" => "Right click",
        "BTN_MIDDLE" => "Middle click",
        "BTN_SIDE" => "Mouse back",
        "BTN_EXTRA" => "Mouse forward",
        other => other,
    }
}

pub fn chord_cap_labels(chord: &str) -> Vec<&str> {
    chord
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(cap_label)
        .collect()
}

pub fn row_matches(row: &KeyRow, words: &[String]) -> bool {
    if words.len() >= 2 {
        let joined_chord = normalize_chord(&words.join("+"));
        if joined_chord.contains('+') {
            return row.chords.iter().any(|c| c == &joined_chord);
        }
    }
    let mut hay = row.name.to_lowercase();
    for chord in &row.chords {
        hay.push(' ');
        hay.push_str(&chord.to_ascii_lowercase());
        hay.push(' ');
        hay.push_str(&chord.replace('+', " ").to_ascii_lowercase());
        for cap in chord_cap_labels(chord) {
            hay.push(' ');
            hay.push_str(&cap.to_lowercase());
        }
        // Keep RETURN/ENTER and ESC/ESCAPE both searchable.
        if chord.contains("RETURN") {
            hay.push_str(" return");
        }
        if chord.contains("ESC") {
            hay.push_str(" escape");
        }
        if chord.contains("DELETE") {
            hay.push_str(" delete");
        }
    }
    words.iter().all(|w| hay.contains(w))
}

pub fn row_value_for_chord(row: &KeyRow, chord: &str) -> String {
    match &row.exec_command {
        Some(cmd) => format!("{chord}:{cmd}"),
        None => {
            if chord.is_empty() {
                "none".to_string()
            } else {
                chord.to_string()
            }
        }
    }
}

pub fn swap_target_value(other: &KeyRow, taken_chord: &str, replacement: &str) -> String {
    if let Some(cmd) = &other.exec_command {
        let chord = if replacement.is_empty() {
            taken_chord
        } else {
            replacement
        };
        return format!("{chord}:{cmd}");
    }
    let mut updated = Vec::new();
    for c in &other.chords {
        if c == taken_chord {
            if !replacement.is_empty() && !updated.iter().any(|u| u == replacement) {
                updated.push(replacement.to_string());
            }
        } else if !updated.iter().any(|u| u == c) {
            updated.push(c.clone());
        }
    }
    if updated.is_empty() {
        "none".to_string()
    } else {
        updated.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(lines: &[(&str, &str)]) -> HashMap<String, String> {
        lines
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn by_key<'a>(rows: &'a [KeyRow], key: &str) -> &'a KeyRow {
        rows.iter().find(|r| r.key == key).unwrap()
    }

    #[test]
    fn unset_keys_take_the_built_in_chords_and_names_hold_no_key_words() {
        let rows = shortcut_rows(&HashMap::new());
        assert_eq!(by_key(&rows, "BIND_TERMINAL").chords, ["SUPER+Q"]);
        assert_eq!(
            by_key(&rows, "BIND_SHORTCUTS").chords,
            ["SUPER+SLASH", "SUPER+F1"]
        );
        assert!(by_key(&rows, "BIND_BACK").chords.is_empty());
        for (heading, _) in TABLES {
            assert!(rows.iter().any(|r| r.heading == heading), "{heading}");
        }
        for row in &rows {
            let lower = row.name.to_lowercase();
            for bad in ["super", "ctrl", "shift", "return", "escape", "bind_"] {
                assert!(!lower.split(' ').any(|w| w == bad), "{}: {bad}", row.name);
            }
        }
    }

    #[test]
    fn config_overrides_unbound_and_exec_rows_parse_cleanly() {
        let rows = shortcut_rows(&config(&[
            ("BIND_TERMINAL", "logo+return"),
            ("BIND_LOCK", "none"),
            ("EXEC_WEB", "SUPER+B:firefox https://example.com"),
            ("EXEC_Z", "ALT+M:mpc 'next'"),
        ]));
        assert_eq!(by_key(&rows, "BIND_TERMINAL").chords, ["SUPER+RETURN"]);
        assert!(by_key(&rows, "BIND_LOCK").chords.is_empty());
        let web = by_key(&rows, "EXEC_WEB");
        assert_eq!(web.name, "firefox https://example.com");
        assert_eq!(web.chords, ["SUPER+B"]);
        assert_eq!(web.heading, "Apps");
        assert_eq!(by_key(&rows, "EXEC_Z").chords, ["ALT+M"]);
    }

    #[test]
    fn a_search_finds_a_shortcut_by_name_or_by_its_keys() {
        let rows = shortcut_rows(&config(&[("BIND_TERMINAL", "SUPER+T")]));
        let found = |q: &str| -> Vec<&str> {
            let words: Vec<String> = q.split(' ').map(str::to_string).collect();
            rows.iter()
                .filter(|r| row_matches(r, &words))
                .map(|r| r.key.as_str())
                .collect()
        };
        assert_eq!(found("awake"), ["BIND_IDLE_INHIBIT"]);
        assert_eq!(found("super shift l"), ["BIND_LOCK"]);
        assert!(
            found("super q").is_empty(),
            "the old chord no longer matches"
        );
        assert_eq!(found("super t"), ["BIND_TERMINAL"]);
    }

    #[test]
    fn a_swap_gives_the_other_shortcut_the_replaced_chord() {
        let rows = shortcut_rows(&config(&[("EXEC_WEB", "SUPER+B:firefox")]));
        let windows = by_key(&rows, "BIND_SHORTCUTS");
        assert_eq!(
            swap_target_value(windows, "SUPER+F1", "SUPER+Q"),
            "SUPER+SLASH, SUPER+Q"
        );
        assert_eq!(swap_target_value(windows, "SUPER+F1", ""), "SUPER+SLASH");
        let web = by_key(&rows, "EXEC_WEB");
        assert_eq!(
            swap_target_value(web, "SUPER+B", ""),
            "SUPER+B:firefox",
            "swapping an empty chord onto EXEC_* must not produce invalid ':cmd'"
        );
        assert_eq!(normalize_chord("super + btn_left"), "SUPER+BTN_LEFT");
        assert_eq!(normalize_chord("alt + mouse_right"), "ALT+BTN_RIGHT");
        assert_eq!(chord_words("SUPER+BTN_LEFT"), "Super+Left click");
        let web = by_key(&rows, "EXEC_WEB");
        assert_eq!(
            swap_target_value(web, "SUPER+B", "SUPER+Q"),
            "SUPER+Q:firefox"
        );
        assert_eq!(row_value_for_chord(web, "ALT+W"), "ALT+W:firefox");
        assert_eq!(row_value_for_chord(by_key(&rows, "BIND_LOCK"), ""), "none");
    }
}
