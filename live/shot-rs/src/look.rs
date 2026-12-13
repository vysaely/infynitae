use std::env;
use std::fs;
use std::path::PathBuf;

/// RGBA color encoded as normalised floating-point channels for Cairo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl Color {
    pub const fn rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: r as f64 / 255.0,
            g: g as f64 / 255.0,
            b: b as f64 / 255.0,
            a: a as f64 / 255.0,
        }
    }

    pub const fn rgb8(r: u8, g: u8, b: u8) -> Self {
        Self::rgba8(r, g, b, 255)
    }

    pub fn set_source_with_alpha(self, cr: &cairo::Context, alpha: f64) {
        cr.set_source_rgba(self.r, self.g, self.b, self.a * alpha);
    }
}

/// Visual tokens loaded from `~/.cache/infynitae/look`, falling back to the edge's defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub card: Color,
    pub edge: Color,
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent_text: Color,
    /// LOOK_CORNERS: the corner of cards and toolbars
    pub corners: u32,
    /// LOOK_SMALL_RADIUS: the corner of small parts (buttons, fields, this helper's size label)
    pub small_corners: u32,
    /// LOOK_FONT: the typeface family
    pub font: String,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            card: Color::rgb8(0x11, 0x13, 0x17),
            edge: Color::rgba8(0x33, 0x3b, 0x54, 0xe6),
            text: Color::rgb8(0xee, 0xf2, 0xf8),
            muted: Color::rgb8(0xa7, 0xab, 0xb0),
            accent: Color::rgb8(0x7a, 0xa2, 0xf7),
            accent_text: Color::rgb8(0x7a, 0xa2, 0xf7),
            corners: 8,
            small_corners: 4,
            font: "sans-serif".to_string(),
        }
    }
}

impl Look {
    /// Loads the look file from `$XDG_CACHE_HOME/infynitae/look` or `$HOME/.cache/infynitae/look`.
    /// Missing files or malformed lines keep the edge defaults.
    pub fn load() -> Self {
        let Some(path) = look_path() else {
            return Self::default();
        };
        let Ok(content) = fs::read_to_string(path) else {
            return Self::default();
        };
        Self::parse(&content)
    }

    pub fn parse(content: &str) -> Self {
        let mut look = Self::default();
        let mut has_card = false;
        let mut has_text = false;
        let mut has_muted = false;
        let mut has_accent = false;
        let mut has_accent_text = false;
        let mut has_corners = false;
        let mut has_small = false;
        let mut card_alpha: Option<u8> = None;
        let mut edge_alpha: Option<u8> = None;
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, raw_val)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let val = strip_quotes(raw_val.trim());
            match key {
                "LOOK_CARD" => {
                    if let Some(c) = parse_hex_color(val) {
                        look.card = c;
                        has_card = true;
                    }
                }
                "LOOK_CARD_AA" => {
                    if let Ok(a) = u8::from_str_radix(val, 16) {
                        card_alpha = Some(a);
                    }
                }
                "LOOK_EDGE" => {
                    if let Some(c) = parse_hex_color(val) {
                        look.edge = c;
                    }
                }
                "LOOK_EDGE_AA" => {
                    if let Ok(a) = u8::from_str_radix(val, 16) {
                        edge_alpha = Some(a);
                    }
                }
                "LOOK_TEXT" => {
                    if let Some(c) = parse_hex_color(val) {
                        look.text = c;
                        has_text = true;
                    }
                }
                "LOOK_MUTED" => {
                    if let Some(c) = parse_hex_color(val) {
                        look.muted = c;
                        has_muted = true;
                    }
                }
                "LOOK_ACCENT" => {
                    if let Some(c) = parse_hex_color(val) {
                        look.accent = c;
                        has_accent = true;
                    }
                }
                "LOOK_ACCENT_TEXT" => {
                    if let Some(c) = parse_hex_color(val) {
                        look.accent_text = c;
                        has_accent_text = true;
                    }
                }
                "LOOK_CORNERS" => {
                    if let Ok(n) = val.parse::<u32>() {
                        look.corners = n.min(28);
                        has_corners = true;
                    }
                }
                "LOOK_SMALL_RADIUS" => {
                    if let Ok(n) = val.parse::<u32>() {
                        look.small_corners = n.min(28);
                        has_small = true;
                    }
                }
                "LOOK_FONT" if !val.is_empty() => look.font = val.to_string(),
                _ => {}
            }
        }
        if let Some(a) = card_alpha {
            look.card.a = a as f64 / 255.0;
        }
        if let Some(a) = edge_alpha {
            look.edge.a = a as f64 / 255.0;
        }
        if !has_muted && (has_text || has_card) {
            look.muted = Color {
                r: look.text.r + (look.card.r - look.text.r) * 0.32,
                g: look.text.g + (look.card.g - look.text.g) * 0.32,
                b: look.text.b + (look.card.b - look.text.b) * 0.32,
                a: 1.0,
            };
        }
        if !has_accent_text && has_accent {
            look.accent_text = look.accent;
        }
        if !has_small && has_corners {
            look.small_corners = ((look.corners * 55 + 50) / 100).min(28);
        }
        look
    }
}

fn look_path() -> Option<PathBuf> {
    if let Some(xdg) = env::var_os("XDG_CACHE_HOME").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("infynitae/look"));
    }
    env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(|h| PathBuf::from(h).join(".cache/infynitae/look"))
}

fn strip_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

/// Parses `#RRGGBB` or `#RRGGBBAA` hex colours.
pub fn parse_hex_color(s: &str) -> Option<Color> {
    let hex = s.strip_prefix('#')?;
    let r = u8::from_str_radix(hex.get(0..2)?, 16).ok()?;
    let g = u8::from_str_radix(hex.get(2..4)?, 16).ok()?;
    let b = u8::from_str_radix(hex.get(4..6)?, 16).ok()?;
    match hex.len() {
        6 => Some(Color::rgb8(r, g, b)),
        8 => {
            let a = u8::from_str_radix(hex.get(6..8)?, 16).ok()?;
            Some(Color::rgba8(r, g, b, a))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_look_uses_defaults() {
        let parsed = Look::parse("");
        assert_eq!(parsed, Look::default());
    }

    #[test]
    fn parses_valid_and_ignores_invalid_lines() {
        let input = r##"
# generated by settings
LOOK_CARD="#1e2030"
LOOK_EDGE=not-a-color
LOOK_TEXT="#c0caf580"
LOOK_ACCENT='#ff9e64'
LOOK_SMALL_RADIUS="notanumber"
NO_EQUALS_HERE
LOOK_UNRELATED="#000000"
LOOK_EDGE="#292e42"
LOOK_SMALL_RADIUS="7"
LOOK_FONT="Inter"
"##;
        let parsed = Look::parse(input);
        assert_eq!(parsed.card, Color::rgb8(0x1e, 0x20, 0x30));
        assert_eq!(parsed.edge, Color::rgb8(0x29, 0x2e, 0x42));
        assert_eq!(parsed.text, Color::rgba8(0xc0, 0xca, 0xf5, 0x80));
        assert_eq!(parsed.accent, Color::rgb8(0xff, 0x9e, 0x64));
        assert_eq!(parsed.small_corners, 7);
        assert_eq!(parsed.font, "Inter");
    }

    #[test]
    fn invalid_hex_preserves_defaults() {
        let input = r##"
LOOK_CARD="#12345"
LOOK_EDGE="#gggggg"
LOOK_TEXT="ff0000"
LOOK_ACCENT="#123456789"
LOOK_SMALL_RADIUS="-5"
LOOK_FONT=""
"##;
        let parsed = Look::parse(input);
        assert_eq!(parsed, Look::default());
    }
}
