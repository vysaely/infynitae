//! Settings: Advanced (docs/EDGE_SETTINGS.md, `settings/advanced`): the "Advanced" section of
//! config/config, the last group of `settings/all` and closed until opened like every group.

use crate::provider::{CardKind, Size};

pub const KIND: CardKind = CardKind {
    id: "advanced",
    title: "Advanced",
    about: "Workarounds for apps and drivers, commands for built-in parts",
    sizes: &[Size::S, Size::M],
    default: Size::S,
    half: false,
    sources: &["config"],
};

pub use infynitae_settings::pages::advanced::TABLE;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cards::settings_rows::parse_config;
    use crate::cards::settings_rows::{After, Control};

    /// The table is the config's Advanced section, key for key and in its order, each with a
    /// default its control has and the section's tag (or the key's own).
    #[test]
    fn the_table_is_the_advanced_section_of_config_config() {
        let text =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/config"))
                .unwrap();
        let section = text
            .split("# ═══ Advanced ")
            .nth(1)
            .expect("an Advanced section in config/config");
        let keys: Vec<&str> = section
            .lines()
            .filter_map(|l| l.split_once('=').map(|(k, _)| k))
            .filter(|k| k.chars().all(|c| c.is_ascii_uppercase() || c == '_'))
            .collect();
        assert_eq!(keys, TABLE.iter().map(|s| s.key).collect::<Vec<_>>());

        let def = parse_config(&text);
        for s in TABLE {
            let v = &def[s.key];
            match s.control {
                Control::Switch { on, off } => assert!(v == on || v == off, "{} = {v}", s.key),
                Control::Pick(o) => assert!(o.iter().any(|(x, _)| x == v), "{} = {v}", s.key),
                Control::Slide { min, max, .. } => {
                    let n: f64 = v.parse().unwrap();
                    assert!((min..=max).contains(&n), "{} = {v}", s.key);
                }
                Control::Text | Control::Chord(_) => {}
            }
            let block: Vec<&str> = section
                .lines()
                .skip_while(|l| !l.starts_with(&format!("{}=", s.key)))
                .skip(1)
                .take_while(|l| l.trim_start().starts_with('#'))
                .collect();
            let use_tag = block.iter().any(|l| l.contains("[use]"));
            assert_eq!(s.after == After::Use, use_tag, "tag for {}", s.key);
        }
    }
}
