//! The Settings pages: which rows of the shared tables (live/settings) this machine shows, the
//! value each shows, and the value a click or a typed answer writes.

use infynitae_settings::config::{is_on, ConfigData};
use infynitae_settings::pages::{self, keys, Kind, Page, Row};
use infynitae_settings::{After, Control, HideRule, LookControl};
use std::path::Path;

/// A change to write: the key, its line before (none: the default applied), the new value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub key: String,
    pub old: Option<String>,
    pub new: String,
    pub after: After,
}

/// How a row is changed in this window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edit {
    Switch {
        on: &'static str,
        off: &'static str,
    },
    Pick(&'static [(&'static str, &'static str)]),
    Slide {
        min: f64,
        max: f64,
        step: f64,
    },
    Step {
        min: i64,
        max: i64,
    },
    /// typed in place: text, a colour, a font or theme name, a picture's path, a command
    Text,
    /// a shortcut, taken from the next keys pressed: the chords bound when the key is unset
    Chord(&'static [&'static str]),
}

pub fn edit(r: &Row) -> Edit {
    match r.kind {
        Kind::Set(Control::Switch { on, off }) | Kind::Look(LookControl::Switch { on, off }) => {
            Edit::Switch { on, off }
        }
        Kind::Set(Control::Pick(c)) | Kind::Look(LookControl::Pick(c)) => Edit::Pick(c),
        Kind::Set(Control::Slide { min, max, step, .. })
        | Kind::Look(LookControl::Slide { min, max, step, .. }) => Edit::Slide { min, max, step },
        Kind::Look(LookControl::Step { min, max }) => Edit::Step { min, max },
        Kind::Set(Control::Chord(defaults)) => Edit::Chord(defaults),
        Kind::Set(Control::Text)
        | Kind::Look(
            LookControl::Accent
            | LookControl::Color
            | LookControl::Found { .. }
            | LookControl::Wallpapers,
        )
        | Kind::App(_) => Edit::Text,
    }
}

/// Whether a Settings row edits a `#rrggbb` colour and should display a live swatch.
pub fn is_color(r: &Row) -> bool {
    matches!(r.kind, Kind::Look(LookControl::Accent | LookControl::Color))
}

/// Whether sysfs exposes a battery charge threshold (`BAT*/charge_control_end_threshold`).
fn has_battery_limit(power_supply: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(power_supply) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name().to_str().is_some_and(|n| n.starts_with("BAT"))
            && e.path().join("charge_control_end_threshold").exists()
    })
}

/// The rows of a Settings page this machine shows: those whose programs are on PATH and whose
/// part is installed (the wallpaper helper, Papirus icons, fc-list), as the edge cards showed them.
pub fn shown(page: Page, cfg: &ConfigData, home: &Path) -> Vec<Row> {
    shown_with_power(page, cfg, home, Path::new("/sys/class/power_supply"))
}

fn shown_with_power(page: Page, cfg: &ConfigData, home: &Path, power_supply: &Path) -> Vec<Row> {
    let wallpaper_bin = home.join(".local/bin/infynitae-wallpaper").is_file();
    let battery_limit = page == Page::Lock && has_battery_limit(power_supply);
    pages::rows_of(page)
        .filter(|r| {
            r.needs.iter().all(|n| cfg.has(n))
                && (r.heading != "Wallpaper" || wallpaper_bin)
                && (r.key != "BATTERY_LIMIT" || battery_limit)
                && part_is_there(r.hide, cfg, home, wallpaper_bin)
        })
        .collect()
}

/// Whether a config key with no Settings row on this machine should appear as a file-only search
/// entry: never a table row hidden because its program is absent, and never a recorder-only key
/// when the recorder extra is not installed.
pub fn shown_file_key(key: &str, cfg: &ConfigData) -> bool {
    if pages::rows().any(|r| r.key == key) {
        return false;
    }
    if matches!(
        key,
        "ENABLE_REPLAY_BUFFER" | "REPLAY_DIR" | "REPLAY_DISK_DIR" | "CLIPS_DIR" | "RECORDINGS_DIR"
    ) {
        return cfg.has("infynitae-recorder");
    }
    true
}

fn part_is_there(hide: HideRule, cfg: &ConfigData, home: &Path, wallpaper_bin: bool) -> bool {
    match hide {
        HideRule::None => true,
        HideRule::WallpaperBin => wallpaper_bin,
        HideRule::FcList => cfg.has("fc-list"),
        // as settings.sh resolves "auto": Papirus with a light scheme, else Papirus-Dark
        HideRule::PapirusIcons => match cfg.value("ICON_THEME") {
            "auto" | "" => {
                let theme = if cfg.value("COLOR_SCHEME") == "prefer-light" {
                    "Papirus"
                } else {
                    "Papirus-Dark"
                };
                [
                    home.join(".local/share/icons"),
                    home.join(".icons"),
                    Path::new("/usr/share/icons").to_path_buf(),
                ]
                .iter()
                .any(|d| d.join(theme).is_dir())
            }
            theme => theme.starts_with("Papirus"),
        },
    }
}

fn switch_on(value: &str, on: &str) -> bool {
    value.eq_ignore_ascii_case(on) || (on == "true" && is_on(value))
}

/// A slider's number as it is written: no decimals for whole steps.
fn number(v: f64, step: f64) -> String {
    let places = if step.fract() == 0.0 {
        0
    } else {
        format!("{step}").split('.').nth(1).map_or(0, str::len)
    };
    format!("{v:.places$}")
}

fn unit(r: &Row) -> &'static str {
    match r.kind {
        Kind::Set(Control::Slide { unit, .. }) | Kind::Look(LookControl::Slide { unit, .. }) => {
            unit
        }
        _ => "",
    }
}

/// Whether a switch row is on.
pub fn is_switched_on(r: &Row, cfg: &ConfigData) -> bool {
    match edit(r) {
        Edit::Switch { on, .. } => switch_on(cfg.value(r.key), on),
        _ => false,
    }
}

/// The value as the row shows it: a pick's word, a number with its unit, the text itself.
pub fn shown_value(r: &Row, cfg: &ConfigData) -> String {
    let v = cfg.value(r.key);
    match edit(r) {
        Edit::Switch { .. } => String::new(),
        Edit::Pick(choices) => choices
            .iter()
            .find(|(value, _)| *value == v)
            .map_or(v.to_string(), |(_, word)| (*word).to_string()),
        Edit::Slide { step, .. } => match v.parse::<f64>() {
            Ok(n) if r.key == "SURFACE_OPACITY" => format!("{} %", (n * 100.0).round() as i64),
            Ok(n) => format!("{}{}", number(n, step), unit(r)),
            Err(_) => v.to_string(),
        },
        Edit::Step { .. } | Edit::Text => v.to_string(),
        Edit::Chord(defaults) => keys::chords_of(&cfg.now, r.key, defaults)
            .iter()
            .map(|c| keys::chord_words(c))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// Where a slider stands, 0 to 1.
pub fn slide_part(r: &Row, cfg: &ConfigData) -> f64 {
    match edit(r) {
        Edit::Slide { min, max, .. } => cfg
            .value(r.key)
            .parse::<f64>()
            .map_or(0.0, |v| ((v - min) / (max - min)).clamp(0.0, 1.0)),
        _ => 0.0,
    }
}

fn change(r: &Row, cfg: &ConfigData, new: String) -> Option<Change> {
    (new != cfg.value(r.key)).then(|| Change {
        key: r.key.to_string(),
        old: cfg.now.get(r.key).cloned(),
        new,
        after: r.after,
    })
}

/// A switch turned the other way.
pub fn toggled(r: &Row, cfg: &ConfigData) -> Option<Change> {
    let Edit::Switch { on, off } = edit(r) else {
        return None;
    };
    let new = if is_switched_on(r, cfg) { off } else { on };
    change(r, cfg, new.to_string())
}

/// A pick's choice taken.
pub fn picked(r: &Row, cfg: &ConfigData, choice: usize) -> Option<Change> {
    let Edit::Pick(choices) = edit(r) else {
        return None;
    };
    change(r, cfg, choices.get(choice)?.0.to_string())
}

/// A slider set at `part` (0 to 1) of its length, on its step.
pub fn slid(r: &Row, cfg: &ConfigData, part: f64) -> Option<Change> {
    let Edit::Slide { min, max, step } = edit(r) else {
        return None;
    };
    let raw = min + part.clamp(0.0, 1.0) * (max - min);
    let v = if step > 0.0 {
        (min + ((raw - min) / step).round() * step).clamp(min, max)
    } else {
        raw
    };
    change(r, cfg, number(v, step))
}

/// A number stepped by `by`, kept between its ends.
pub fn stepped(r: &Row, cfg: &ConfigData, by: i64) -> Option<Change> {
    let Edit::Step { min, max } = edit(r) else {
        return None;
    };
    let now = cfg.value(r.key).parse::<i64>().unwrap_or(min);
    change(r, cfg, (now + by).clamp(min, max).to_string())
}

/// Nudges a setting control left (`dir < 0`) or right (`dir > 0`) via arrow keys.
pub fn nudged(r: &Row, cfg: &ConfigData, dir: i64) -> Option<Change> {
    if dir == 0 {
        return None;
    }
    match edit(r) {
        Edit::Switch { on, off } => change(r, cfg, if dir > 0 { on } else { off }.to_string()),
        Edit::Slide { min, max, step } => {
            let cur = cfg.value(r.key).parse::<f64>().unwrap_or(min);
            let delta = if step > 0.0 { step } else { (max - min) / 20.0 };
            let next = (cur + (dir as f64) * delta).clamp(min, max);
            let snapped = if step > 0.0 {
                (min + ((next - min) / step).round() * step).clamp(min, max)
            } else {
                next
            };
            change(r, cfg, number(snapped, step))
        }
        Edit::Step { .. } => stepped(r, cfg, dir),
        Edit::Pick(choices) if !choices.is_empty() => {
            let now = cfg.value(r.key);
            let cur = choices.iter().position(|(v, _)| *v == now).unwrap_or(0);
            let next = (cur as isize + dir as isize).rem_euclid(choices.len() as isize) as usize;
            picked(r, cfg, next)
        }
        _ => None,
    }
}

/// A shortcut given the keys just pressed, in place of the ones it had.
pub fn chorded(r: &Row, cfg: &ConfigData, chord: &str) -> Option<Change> {
    change(r, cfg, chord.to_string())
}

/// A typed answer.
pub fn typed(r: &Row, cfg: &ConfigData, text: &str) -> Option<Change> {
    change(r, cfg, text.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cfg(lines: &[(&str, &str)]) -> ConfigData {
        ConfigData {
            now: lines
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..ConfigData::default()
        }
    }

    fn row(key: &str) -> Row {
        pages::rows().find(|r| r.key == key).unwrap()
    }

    #[test]
    fn a_switch_on_turns_off() {
        let r = row("FOCUS_CYCLE_NAVIGATE");
        let c = toggled(&r, &cfg(&[("FOCUS_CYCLE_NAVIGATE", "yes")])).unwrap();
        assert_eq!(c.new, "false");
        assert_eq!(c.old.as_deref(), Some("yes"));
    }

    #[test]
    fn a_switch_without_a_line_has_no_old_value() {
        let r = row("FOCUS_CYCLE_NAVIGATE");
        assert_eq!(toggled(&r, &cfg(&[])).unwrap().old, None);
    }

    #[test]
    fn a_pick_shows_the_word_of_its_value() {
        let r = row("VRR_ENABLED");
        assert_eq!(
            shown_value(&r, &cfg(&[("VRR_ENABLED", "auto")])),
            "In fullscreen"
        );
    }

    #[test]
    fn picking_the_value_already_set_changes_nothing() {
        let r = row("VRR_ENABLED");
        assert_eq!(picked(&r, &cfg(&[("VRR_ENABLED", "auto")]), 0), None);
    }

    #[test]
    fn a_slider_writes_on_its_step() {
        let r = row("NIGHT_LIGHT_TEMP");
        let c = slid(&r, &cfg(&[("NIGHT_LIGHT_TEMP", "4000")]), 0.5).unwrap();
        assert_eq!(c.new, "4800");
    }

    #[test]
    fn a_slider_shows_its_number_with_the_unit() {
        let r = row("NIGHT_LIGHT_TEMP");
        assert_eq!(
            shown_value(&r, &cfg(&[("NIGHT_LIGHT_TEMP", "4000")])),
            "4000 K"
        );
    }

    #[test]
    fn a_step_stops_at_its_end() {
        let r = row("FONT_SIZE");
        assert_eq!(stepped(&r, &cfg(&[("FONT_SIZE", "24")]), 1), None);
        assert_eq!(
            stepped(&r, &cfg(&[("FONT_SIZE", "11")]), 1).unwrap().new,
            "12"
        );
    }

    #[test]
    fn a_row_needing_a_missing_program_is_not_shown() {
        let needs: Vec<Row> = pages::rows().filter(|r| !r.needs.is_empty()).collect();
        let r = needs.first().expect("a row that needs a program");
        let home = Path::new("/nonexistent");
        assert!(!shown(r.page, &cfg(&[]), home)
            .iter()
            .any(|s| s.key == r.key));
    }

    #[test]
    fn recording_rows_and_shortcuts_wait_for_infynitae_recorder() {
        let home = Path::new("/nonexistent");
        let empty = cfg(&[]);
        let rec_keys: Vec<&str> = shown(Page::Recording, &empty, home)
            .into_iter()
            .map(|r| r.key)
            .collect();
        assert_eq!(rec_keys, ["FREEZE_SCREENSHOT"]);
        let key_keys: Vec<&str> = shown(Page::Shortcuts, &empty, home)
            .into_iter()
            .map(|r| r.key)
            .collect();
        assert!(!key_keys.contains(&"BIND_SAVE_REPLAY"));
        assert!(!key_keys.contains(&"BIND_RECORD"));

        let mut with_rec = cfg(&[]);
        with_rec.programs.insert("infynitae-recorder".into());
        let rec_keys: Vec<&str> = shown(Page::Recording, &with_rec, home)
            .into_iter()
            .map(|r| r.key)
            .collect();
        assert!(rec_keys.contains(&"REPLAY_BUFFER_MINUTES"));
        assert!(rec_keys.contains(&"RECORD_FPS"));
        assert!(!rec_keys.contains(&"REPLAY_STORAGE"));

        let mut with_gsr = with_rec.clone();
        with_gsr.programs.insert("gpu-screen-recorder".into());
        let gsr_keys: Vec<&str> = shown(Page::Recording, &with_gsr, home)
            .into_iter()
            .map(|r| r.key)
            .collect();
        assert!(gsr_keys.contains(&"REPLAY_STORAGE"));

        // Hidden table rows and recorder-only config keys never leak into file-only search entries
        assert!(!shown_file_key("GAME_MODE", &empty));
        assert!(!shown_file_key("REPLAY_BUFFER_MINUTES", &empty));
        assert!(!shown_file_key("ENABLE_REPLAY_BUFFER", &empty));
        assert!(!shown_file_key("CLIPS_DIR", &empty));
        assert!(shown_file_key("ENABLE_REPLAY_BUFFER", &with_rec));
        assert!(shown_file_key("CLIPS_DIR", &with_rec));
    }

    /// Some change of the row away from its default, made the way a click or typed answer makes it.
    fn a_change(r: &Row, cfg: &ConfigData) -> Change {
        let c = match edit(r) {
            Edit::Switch { .. } => toggled(r, cfg),
            Edit::Pick(choices) => (0..choices.len()).find_map(|i| picked(r, cfg, i)),
            Edit::Slide { .. } => slid(r, cfg, 0.0).or_else(|| slid(r, cfg, 1.0)),
            Edit::Step { .. } => stepped(r, cfg, -1).or_else(|| stepped(r, cfg, 1)),
            Edit::Text => typed(r, cfg, "#203040"),
            Edit::Chord(_) => chorded(r, cfg, "SUPER+F12"),
        };
        c.unwrap_or_else(|| panic!("{}: no change from {:?}", r.key, cfg.value(r.key)))
    }

    /// Every row, changed as this window changes it, written by the checkout's settings.sh in a
    /// home of its own: its config line holds the new value and only a [reload] key asks for its
    /// part. The PATH holds the shell tools alone, so nothing reaches a running session.
    #[test]
    fn every_row_writes_its_line_and_asks_its_reload() {
        use infynitae_settings::config::{change_command, parse_config};
        let live = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let root =
            std::env::temp_dir().join(format!("infynitae_tasks_rows_{}", std::process::id()));
        let home = root.join("home");
        let checkout = home.join("infynitae");
        let bin = root.join("bin");
        for d in [checkout.join("live"), checkout.join("config"), bin.clone()] {
            std::fs::create_dir_all(&d).unwrap();
        }
        for f in ["settings.sh", "config.sh", "config-renames"] {
            std::fs::copy(live.join(f), checkout.join("live").join(f)).unwrap();
        }
        let defaults = live.join("../config/config");
        std::fs::copy(&defaults, checkout.join("config/config")).unwrap();
        std::fs::write(
            checkout.join("live/infynitae-reload"),
            "echo \"$*\" >> \"$HOME/reloads\"\n",
        )
        .unwrap();
        for tool in [
            "sh", "awk", "sed", "grep", "mktemp", "mv", "cat", "mkdir", "dirname", "basename",
            "rm", "cp", "date", "tail", "head", "tr", "cut", "wc", "sort", "uniq", "chmod",
            "touch", "ln", "readlink", "tee", "printf", "id", "ls", "find", "stat", "env",
        ] {
            if let Some(found) = ["/usr/bin", "/bin"]
                .iter()
                .map(|d| Path::new(d).join(tool))
                .find(|p| p.exists())
            {
                std::os::unix::fs::symlink(found, bin.join(tool)).unwrap();
            }
        }
        let config = home.join(".config/infynitae/config");
        let mut failed = Vec::new();
        for r in pages::rows() {
            let _ = std::fs::remove_file(&config);
            let _ = std::fs::remove_file(home.join("reloads"));
            let cfg = ConfigData::read(&config, &defaults, "");
            let c = a_change(&r, &cfg);
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(change_command(&c.key, c.old.as_deref(), &c.new, c.after))
                .env_clear()
                .env("HOME", &home)
                .env("INFYNITAE_DIR", &checkout)
                .env("PATH", &bin)
                .output()
                .unwrap();
            let written = parse_config(&std::fs::read_to_string(&config).unwrap_or_default());
            let reloads = std::fs::read_to_string(home.join("reloads")).unwrap_or_default();
            let asked = match c.after {
                After::Reload(part) => format!("{part}\n"),
                _ => String::new(),
            };
            if !out.status.success() || written.get(&c.key) != Some(&c.new) || reloads != asked {
                failed.push(format!(
                    "{}: wrote {:?} (wanted {:?}), reloads {reloads:?} (wanted {asked:?}), {}",
                    c.key,
                    written.get(&c.key),
                    c.new,
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
        let _ = std::fs::remove_dir_all(&root);
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    #[test]
    fn battery_limit_is_hidden_without_sysfs_charge_threshold() {
        let root = std::env::temp_dir().join(format!("infynitae_tasks_bat_{}", std::process::id()));
        let empty_power = root.join("empty");
        let laptop_power = root.join("laptop");
        std::fs::create_dir_all(&empty_power).unwrap();
        std::fs::create_dir_all(laptop_power.join("BAT0")).unwrap();
        std::fs::write(laptop_power.join("BAT0/charge_control_end_threshold"), "80").unwrap();
        let home = Path::new("/nonexistent");
        let c = cfg(&[]);
        assert!(!shown_with_power(Page::Lock, &c, home, &empty_power)
            .iter()
            .any(|r| r.key == "BATTERY_LIMIT"));
        assert!(shown_with_power(Page::Lock, &c, home, &laptop_power)
            .iter()
            .any(|r| r.key == "BATTERY_LIMIT"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
