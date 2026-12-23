//! The Display page's screens: each one's resolution, refresh rate, scale and turn. The
//! compositor says what each screen shows now; wlr-randr lists what it can show and changes it
//! at once, before the config line is written.

use std::process::{Command, Stdio};

use infynitae_settings::config::{change_command, sq, ConfigData};
use infynitae_settings::After;
use serde_json::Value;

const SCALES: &[&str] = &["1", "1.25", "1.5", "2"];
const TURNS: &[(&str, &str)] = &[
    ("normal", "Not turned"),
    ("90", "90"),
    ("180", "180"),
    ("270", "270"),
];

/// The scale key when there is one screen: the config's own line for it.
pub const SCALE_KEY: &str = "OUTPUT_SCALE";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub w: u32,
    pub h: u32,
    pub mhz: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    pub name: String,
    /// make and model, as the screen reports them
    pub model: String,
    pub now: Mode,
    pub scale: f64,
    pub transform: String,
    /// wlr-randr's list; empty without wlr-randr
    pub modes: Vec<Mode>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Resolution,
    Rate,
    Scale,
    Turned,
}

impl Field {
    pub const ALL: [Field; 4] = [Field::Resolution, Field::Rate, Field::Scale, Field::Turned];

    pub fn name(self) -> &'static str {
        match self {
            Field::Resolution => "Resolution",
            Field::Rate => "Refresh rate",
            Field::Scale => "Scale",
            Field::Turned => "Turned",
        }
    }
}

/// One field's choices for one screen: (config value, word), and the one in effect.
#[derive(Clone, Debug, PartialEq)]
pub struct Choices {
    pub key: String,
    pub words: Vec<(String, String)>,
    pub on: Option<usize>,
}

/// Runs both readers; wlr-randr missing only leaves the lists out.
pub fn read() -> Result<Vec<Screen>, String> {
    let out = |cmd: &str, args: &[&str]| {
        Command::new(cmd)
            .args(args)
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let snapshot = out("infynitae", &["msg", "snapshot"])
        .ok_or("Could not ask the compositor for its screens (infynitae msg snapshot)")?;
    let wlr = out("wlr-randr", &["--json"]).unwrap_or_default();
    parse(&snapshot, &wlr).ok_or_else(|| "The compositor's answer lists no screens".into())
}

fn mhz(hz: f64) -> u32 {
    if hz.is_finite() && hz > 0.0 {
        (hz * 1000.0).round() as u32
    } else {
        0
    }
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

/// The compositor's screens with wlr-randr's modes for each; None when the snapshot has none.
pub fn parse(snapshot: &str, wlr: &str) -> Option<Vec<Screen>> {
    let snap: Value = serde_json::from_str(snapshot).ok()?;
    let root = snap.get("snapshot").unwrap_or(&snap);
    let wlr: Value = serde_json::from_str(wlr).unwrap_or(Value::Null);
    let wlr = wlr.as_array().map(Vec::as_slice).unwrap_or_default();
    let known = |s: &str| !s.is_empty() && !s.eq_ignore_ascii_case("unknown");
    let screens: Vec<Screen> = root
        .get("outputs")?
        .as_array()?
        .iter()
        .filter(|o| known(text(o, "name")))
        .map(|o| {
            let name = text(o, "name");
            let listed = wlr.iter().find(|w| text(w, "name") == name);
            let model = [text(o, "make"), text(o, "model")]
                .into_iter()
                .filter(|s| known(s))
                .collect::<Vec<_>>()
                .join(" ");
            let size = |i| o["mode"].get(i).and_then(Value::as_u64).unwrap_or(0) as u32;
            let modes = listed
                .and_then(|w| w["modes"].as_array())
                .into_iter()
                .flatten()
                .map(|m| Mode {
                    w: m["width"].as_u64().unwrap_or(0) as u32,
                    h: m["height"].as_u64().unwrap_or(0) as u32,
                    mhz: mhz(m["refresh"].as_f64().unwrap_or(0.0)),
                })
                .filter(|m| m.w > 0 && m.h > 0)
                .collect();
            Screen {
                name: name.to_string(),
                model,
                now: Mode {
                    w: size(0),
                    h: size(1),
                    mhz: o["refresh_mhz"].as_u64().unwrap_or(0) as u32,
                },
                scale: o["scale"].as_f64().filter(|s| *s > 0.0).unwrap_or(1.0),
                transform: turn(text(o, "transform")).to_string(),
                modes,
            }
        })
        .collect();
    (!screens.is_empty()).then_some(screens)
}

/// "144", "59.95": a rate as the config and wlr-randr write it.
fn rate(mhz: u32) -> String {
    let centi = (mhz + 5) / 10;
    match centi % 100 {
        0 => format!("{}", centi / 100),
        c if c % 10 == 0 => format!("{}.{}", centi / 100, c / 10),
        c => format!("{}.{c:02}", centi / 100),
    }
}

fn same_scale(a: &str, b: f64) -> bool {
    a.trim().parse::<f64>().is_ok_and(|a| (a - b).abs() < 0.005)
}

fn turn(t: &str) -> &str {
    match t.trim() {
        "" | "0" => "normal",
        t if t.eq_ignore_ascii_case("normal") => "normal",
        t => t,
    }
}

impl Screen {
    /// "DP-1" or "eDP-1": the prefix of its config keys, OUTPUT_DP_1_* / OUTPUT_EDP_1_*.
    fn key(&self, what: &str) -> String {
        format!(
            "OUTPUT_{}_{what}",
            self.name.replace('-', "_").to_ascii_uppercase()
        )
    }

    pub fn title(&self) -> String {
        let Mode { w, h, mhz } = self.now;
        match (w > 0 && h > 0, mhz > 0) {
            (true, true) => format!("{}  {w}x{h}  {} Hz", self.name, rate(mhz)),
            (true, false) => format!("{}  {w}x{h}", self.name),
            _ => self.name.clone(),
        }
    }

    /// The field's choices, or None where this screen has nothing to choose: the lists need
    /// wlr-randr, and one refresh rate is no choice. `alone`: the only screen, whose scale is
    /// the config's OUTPUT_SCALE.
    pub fn choices(&self, field: Field, cfg: &ConfigData, alone: bool) -> Option<Choices> {
        let listed = !self.modes.is_empty();
        let (key, words, on): (String, Vec<(String, String)>, Option<usize>) = match field {
            Field::Resolution if listed => {
                let key = self.key("MODE");
                let mut words: Vec<(String, String)> = Vec::new();
                for m in &self.modes {
                    let r = format!("{}x{}", m.w, m.h);
                    if !words.iter().any(|(v, _)| *v == r) {
                        words.push((r.clone(), r));
                    }
                }
                let cfg_res = cfg.value(&key).trim().to_string();
                let now = format!("{}x{}", self.now.w, self.now.h);
                let shown = if cfg_res.is_empty() { now } else { cfg_res };
                let on = words.iter().position(|(v, _)| *v == shown);
                (key, words, on)
            }
            Field::Rate if listed => {
                let key = self.key("RATE");
                let mut words: Vec<(String, String)> = Vec::new();
                let here = self
                    .modes
                    .iter()
                    .filter(|m| (m.w, m.h) == (self.now.w, self.now.h));
                for m in here.filter(|m| m.mhz > 0) {
                    let r = rate(m.mhz);
                    if !words.iter().any(|(v, _)| *v == r) {
                        words.push((r.clone(), format!("{r} Hz")));
                    }
                }
                if words.len() < 2 {
                    return None;
                }
                let cfg_rate = cfg.value(&key).trim().trim_end_matches("Hz").trim();
                let want = match cfg_rate.parse::<f64>() {
                    Ok(hz) if !cfg_rate.is_empty() => mhz(hz),
                    _ => self.now.mhz,
                };
                let on = words.iter().position(|(v, _)| {
                    v.parse::<f64>()
                        .is_ok_and(|hz| mhz(hz).abs_diff(want) < 500)
                });
                (key, words, on)
            }
            Field::Scale => {
                let per_key = self.key("SCALE");
                let key = if alone && !cfg.now.contains_key(&per_key) {
                    SCALE_KEY.to_string()
                } else {
                    per_key
                };
                let words: Vec<(String, String)> = SCALES
                    .iter()
                    .map(|s| (s.to_string(), s.to_string()))
                    .collect();
                let want = cfg
                    .now
                    .get(&key)
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .unwrap_or(self.scale);
                let on = words.iter().position(|(v, _)| same_scale(v, want));
                (key, words, on)
            }
            Field::Turned => {
                let key = self.key("TRANSFORM");
                let words: Vec<(String, String)> = TURNS
                    .iter()
                    .map(|(v, w)| (v.to_string(), w.to_string()))
                    .collect();
                let cfg_turn = cfg.value(&key).trim().to_string();
                let want = if cfg_turn.is_empty() {
                    self.transform.clone()
                } else {
                    turn(&cfg_turn).to_string()
                };
                let on = words
                    .iter()
                    .position(|(v, _)| v.eq_ignore_ascii_case(&want));
                (key, words, on)
            }
            _ => return None,
        };
        Some(Choices { key, words, on })
    }

    /// What choosing `value` runs: the screen changes at once, then the config line is
    /// written. A new mode asks first whether to keep it, and goes back after 10 seconds
    /// without an answer: a mode the screen cannot show leaves nothing to click on.
    pub fn command(&self, field: Field, key: &str, old: Option<&str>, value: &str) -> String {
        let write = change_command(key, old, value, After::Save);
        let out = sq(&self.name);
        let wlr = |flag: &str| {
            format!(
                "wlr-randr --output {out} {flag} {} >/dev/null 2>&1 && {{ {write}; }}",
                sq(value)
            )
        };
        let mode = |new: String, clear_rate: bool| {
            let Mode { w, h, mhz } = self.now;
            let back = if mhz > 0 {
                format!("{w}x{h}@{}Hz", rate(mhz))
            } else {
                format!("{w}x{h}")
            };
            let keep_cmd = if clear_rate {
                let rate_key = self.key("RATE");
                format!(
                    "{write} && sh \"$_d/live/settings.sh\" unset {} >/dev/null 2>&1",
                    sq(&rate_key)
                )
            } else {
                write.clone()
            };
            format!(
                "wlr-randr --output {out} --mode {} >/dev/null 2>&1 || exit 1; \
                 if [ -x \"$HOME/.local/bin/infynitae-edge\" ]; then EDGE=\"$HOME/.local/bin/infynitae-edge\"; else EDGE=infynitae-edge; fi; \
                 if ! command -v \"$EDGE\" >/dev/null 2>&1 || [ ! -f \"${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}/infynitae-edge.features\" ]; then \
                 wlr-randr --output {out} --mode {} >/dev/null 2>&1 || true; exit 1; fi; \
                 ans=$(printf 'Keep\\nBack\\n' | timeout 10 \"$EDGE\" ask 'Keep this? 10' 2>/dev/null) || ans=''; \
                 if [ \"$ans\" = 'Keep' ]; then {{ {keep_cmd}; }}; \
                 else wlr-randr --output {out} --mode {} >/dev/null 2>&1 || true; fi",
                sq(&new),
                sq(&back),
                sq(&back),
            )
        };
        match field {
            Field::Resolution => mode(value.to_string(), true),
            Field::Rate => mode(format!("{}x{}@{value}Hz", self.now.w, self.now.h), false),
            Field::Scale | Field::Turned if self.modes.is_empty() => write,
            Field::Scale => wlr("--scale"),
            Field::Turned => wlr("--transform"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const SNAPSHOT: &str = r#"{"outputs":[{"name":"DP-1","make":"Dell","model":"U2720Q",
        "mode":[2560,1440],"refresh_mhz":143912,"scale":1.25,"transform":"normal"}]}"#;
    const WLR: &str = r#"[{"name":"DP-1","enabled":true,"modes":[
        {"width":2560,"height":1440,"refresh":143.912,"current":true},
        {"width":2560,"height":1440,"refresh":59.951},
        {"width":1920,"height":1080,"refresh":60.0}]}]"#;

    fn cfg(lines: &[(&str, &str)]) -> ConfigData {
        let now: HashMap<String, String> = lines
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        ConfigData {
            now,
            ..ConfigData::default()
        }
    }

    #[test]
    fn the_snapshot_and_wlr_randr_give_each_screen_and_its_modes() {
        let s = &parse(SNAPSHOT, WLR).unwrap()[0];
        assert_eq!(s.title(), "DP-1  2560x1440  143.91 Hz");
        assert_eq!(s.model, "Dell U2720Q");
        assert_eq!(s.modes.len(), 3);
        // without wlr-randr: the screen, no lists
        let alone = &parse(SNAPSHOT, "").unwrap()[0];
        assert!(alone.modes.is_empty());
        assert_eq!(parse("not json", WLR), None);
        assert_eq!(parse(r#"{"outputs":[]}"#, WLR), None);
    }

    #[test]
    fn each_field_offers_its_choices_with_the_one_in_effect() {
        let s = &parse(SNAPSHOT, WLR).unwrap()[0];
        let c = |f, cfg: &ConfigData| s.choices(f, cfg, true).unwrap();
        let none = cfg(&[]);
        let res = c(Field::Resolution, &none);
        assert_eq!(res.key, "OUTPUT_DP_1_MODE");
        assert_eq!(res.words.len(), 2);
        assert_eq!(res.on, Some(0));
        let rates = c(Field::Rate, &none);
        assert_eq!(
            rates.words[1],
            ("59.95".to_string(), "59.95 Hz".to_string())
        );
        assert_eq!(rates.on, Some(0));
        assert_eq!(
            c(Field::Rate, &cfg(&[("OUTPUT_DP_1_RATE", "60")])).on,
            Some(1)
        );
        let scale = c(Field::Scale, &none);
        assert_eq!((scale.key.as_str(), scale.on), (SCALE_KEY, Some(1)));
        let two = s.choices(Field::Scale, &none, false).unwrap();
        assert_eq!(two.key, "OUTPUT_DP_1_SCALE");
        assert_eq!(
            c(Field::Turned, &cfg(&[("OUTPUT_DP_1_TRANSFORM", "90")])).on,
            Some(1)
        );
        // the lists need wlr-randr; the scale does not
        let bare = &parse(SNAPSHOT, "").unwrap()[0];
        assert_eq!(bare.choices(Field::Resolution, &none, true), None);
        assert!(bare.choices(Field::Scale, &none, true).is_some());
    }

    #[test]
    fn a_new_mode_asks_to_keep_it_and_a_scale_changes_then_writes() {
        let s = &parse(SNAPSHOT, WLR).unwrap()[0];
        let rate = s.command(Field::Rate, "OUTPUT_DP_1_RATE", None, "59.95");
        assert!(
            rate.starts_with("wlr-randr --output 'DP-1' --mode '2560x1440@59.95Hz'"),
            "{rate}"
        );
        assert!(rate.contains("ask 'Keep this? 10'"), "{rate}");
        assert!(rate.contains("--mode '2560x1440@143.91Hz'"), "{rate}");
        let scale = s.command(Field::Scale, SCALE_KEY, Some("1.25"), "1.5");
        assert!(
            scale.starts_with("wlr-randr --output 'DP-1' --scale '1.5' >/dev/null 2>&1 && {"),
            "{scale}"
        );
        assert!(scale.contains("set OUTPUT_SCALE '1.5'"), "{scale}");
        let bare = &parse(SNAPSHOT, "").unwrap()[0];
        let only = bare.command(Field::Scale, SCALE_KEY, None, "2");
        assert!(!only.contains("wlr-randr"), "{only}");
        let turned = bare.command(Field::Turned, "OUTPUT_DP_1_TRANSFORM", None, "90");
        assert!(!turned.contains("wlr-randr"), "{turned}");
        assert!(
            turned.contains("set OUTPUT_DP_1_TRANSFORM '90'"),
            "{turned}"
        );
    }

    #[test]
    fn laptop_connector_keys_uppercase_and_zero_mhz_back_omits_rate() {
        let snap = r#"{"outputs":[{"name":"eDP-1","mode":[1920,1080],"refresh_mhz":0,"scale":1.5,"transform":"normal"}]}"#;
        let wlr = r#"[{"name":"eDP-1","modes":[{"width":1920,"height":1080,"refresh":60.0},{"width":1280,"height":720,"refresh":60.0}]}]"#;
        let s = &parse(snap, wlr).unwrap()[0];
        let res = s.choices(Field::Resolution, &cfg(&[]), true).unwrap();
        assert_eq!(res.key, "OUTPUT_EDP_1_MODE");
        let cmd = s.command(Field::Resolution, &res.key, None, "1280x720");
        assert!(cmd.contains("--mode '1920x1080'"), "{cmd}");
        assert!(!cmd.contains("@0Hz"), "{cmd}");
        assert!(cmd.contains("unset 'OUTPUT_EDP_1_RATE'"), "{cmd}");
        // Single-screen Scale prefers existing per-output key and uses live scale over shipped default.
        let mut with_default = cfg(&[]);
        with_default.default.insert(SCALE_KEY.into(), "1.0".into());
        let sc = s.choices(Field::Scale, &with_default, true).unwrap();
        assert_eq!(sc.key, SCALE_KEY);
        assert_eq!(sc.on, Some(2)); // live 1.5, not default 1.0
        let with_per = cfg(&[("OUTPUT_EDP_1_SCALE", "2")]);
        let sc2 = s.choices(Field::Scale, &with_per, true).unwrap();
        assert_eq!(sc2.key, "OUTPUT_EDP_1_SCALE");
        assert_eq!(sc2.on, Some(3));
    }
}
