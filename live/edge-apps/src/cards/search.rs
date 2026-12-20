//! What the launcher's search finds besides apps (`apps/results`, placed under the apps list): open
//! windows, settings rows, clipboard history, replay clips, recordings, recent files and files by
//! name. Grouped by kind, a few rows each, only while something is typed.
//!
//! Each kind is searched on the keystroke from what is already in memory: the edge's window list,
//! the System window's settings tables, and what `SearchSource` read once when the panel opened (the
//! clipboard card's history, the names in CLIPS_DIR and RECORDINGS_DIR, recently-used.xbel). Files
//! by name come from plocate on a thread of its own (`crate::locate`), killed by the next
//! keystroke. When the panel closes the card drops all of it.

use crate::app::App;
use crate::card::{Action, Button, Card, Cx, Data, Event, Hits, Rect, Source, Status, Window};
use crate::cards::clipboard::CopyOwn;
use crate::cards::{apps, clipboard};
use crate::locate::Located;
use crate::provider::{CardKind, Size};
use crate::ui::{self, Row};
use cairo::Context;
use infynitae_settings::config::parse_config;
use infynitae_settings::pages::{self, Page};
use std::any::Any;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const KIND: CardKind = CardKind {
    id: "results",
    title: "Search results",
    about: "Windows, settings, clipboard, clips, recordings and files matching the search",
    sizes: &[Size::M],
    default: Size::M,
    half: false,
    // "located" is not fetched (no source answers to it): plocate's answers come under that key
    sources: &["search", "located"],
};

/// Rows shown per kind.
const PER_KIND: usize = 4;
/// Names kept per folder and from the recent-files list, newest first.
const MAX_FILES: usize = 1000;
const SUB_H: f64 = 22.0;
const HIT_BASE: u32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Calculator,
    Windows,
    Settings,
    Clipboard,
    Clips,
    Recordings,
    Recent,
    Files,
}

impl Kind {
    fn heading(self) -> &'static str {
        match self {
            Kind::Calculator => "Calculator",
            Kind::Windows => "Windows",
            Kind::Settings => "Settings",
            Kind::Clipboard => "Clipboard",
            Kind::Clips => "Clips",
            Kind::Recordings => "Recordings",
            Kind::Recent => "Recent files",
            Kind::Files => "Files",
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Kind::Calculator => "calc",
            Kind::Windows => "windows",
            Kind::Settings => "settings",
            Kind::Clipboard => "clipboard",
            Kind::Clips => "clips",
            Kind::Recordings => "recordings",
            Kind::Recent => "recent",
            Kind::Files => "files",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Open {
    Window(u64),
    /// the System window on this page
    Setting(Page),
    /// the command that copies it back (cliphist fallback)
    Copy(String),
    /// plain text copied natively over Wayland (`ext_data_control_v1`)
    CopyText(String),
    /// shell-socket request that copies it back via the compositor's clipboard
    CopyOwn(String),
    Path(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Item {
    name: String,
    /// the second line: the app, the settings card, the time, the folder
    note: String,
    open: Open,
}

/// A file or clipboard entry with its text in lower case once, so a keystroke only compares.
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    item: Item,
    lower: String,
}

impl Entry {
    fn new(item: Item) -> Entry {
        let lower = item.name.to_lowercase();
        Entry { item, lower }
    }
}

/// What the source read when the panel opened.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchData {
    clipboard: Vec<Entry>,
    clips: Vec<Entry>,
    recordings: Vec<Entry>,
    recent: Vec<Entry>,
    /// program names from settings `needs` that are currently executable on PATH
    programs: HashSet<String>,
}

pub struct SearchSource {
    home: Option<PathBuf>,
    config: PathBuf,
    defaults: PathBuf,
    recent_file: PathBuf,
    clipboard: clipboard::ClipboardSource,
}

impl Default for SearchSource {
    fn default() -> Self {
        let home = crate::paths::home();
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home.as_ref().map(|h| h.join(".local/share")))
            .unwrap_or_default();
        SearchSource {
            config: crate::config::config_path().unwrap_or_default(),
            defaults: home
                .as_ref()
                .map(|h| h.join("infynitae/config/config"))
                .unwrap_or_default(),
            recent_file: data_home.join("recently-used.xbel"),
            home,
            clipboard: Default::default(),
        }
    }
}

impl Source for SearchSource {
    fn fetch(&mut self) -> Data {
        Box::new(self.read())
    }

    /// Once each time the panel opens.
    fn every(&self) -> Option<std::time::Duration> {
        None
    }
}

impl SearchSource {
    fn read(&mut self) -> SearchData {
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
        let user = parse_config(&read(&self.config));
        let defaults = parse_config(&read(&self.defaults));
        let home = self.home.as_deref();
        let folder = |key: &str| {
            user.get(key)
                .or_else(|| defaults.get(key))
                .filter(|v| !v.trim().is_empty())
                .map(|v| crate::paths::expand_home_with(v, home))
        };
        let in_folder = |key: &str| folder(key).map_or_else(Vec::new, |d| files_newest_first(&d));
        let clip = self.clipboard.read();
        let path_env = self
            .clipboard
            .path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| std::env::var("PATH").unwrap_or_default());
        let mut programs = HashSet::new();
        for &prog in settings_needed_programs() {
            if crate::cards::quick::has_program(&path_env, prog) {
                programs.insert(prog.to_string());
            }
        }
        SearchData {
            clipboard: clip
                .items
                .into_iter()
                .filter_map(|c| {
                    let open = if clip.own {
                        Open::CopyOwn(c.copy_own()?)
                    } else {
                        Open::Copy(c.copy())
                    };
                    Some(Entry::new(Item {
                        open,
                        name: c.preview,
                        note: c.time,
                    }))
                })
                .collect(),
            clips: in_folder("CLIPS_DIR"),
            recordings: in_folder("RECORDINGS_DIR"),
            recent: parse_xbel(&read(&self.recent_file), home),
            programs,
        }
    }
}

/// `/home/a/Videos` as `~/Videos`.
fn short(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn path_item(path: &Path, note: String) -> Option<Entry> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    Some(Entry::new(Item {
        name,
        note,
        open: Open::Path(path.to_string_lossy().into_owned()),
    }))
}

/// The files (not folders) in `dir`, newest first, with their day and time as the note.
fn files_newest_first(dir: &Path) -> Vec<Entry> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok().filter(|m| m.is_file())?;
            Some((m.modified().ok()?, e.path()))
        })
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files
        .into_iter()
        .take(MAX_FILES)
        .filter_map(|(t, p)| {
            let when = chrono::DateTime::<chrono::Local>::from(t)
                .format("%Y-%m-%d %H:%M")
                .to_string();
            path_item(&p, when)
        })
        .collect()
}

/// The value of `name="..."` in an element's opening tag.
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let pat = format!("{name}=\"");
    let mut from = 0;
    while let Some(i) = tag[from..].find(&pat) {
        let at = from + i;
        let start = at + pat.len();
        // at 0: the split on "<bookmark " took the space before the first attribute
        if at == 0 || tag[..at].ends_with(char::is_whitespace) {
            let len = tag[start..].find('"')?;
            return Some(&tag[start..start + len]);
        }
        from = start;
    }
    None
}

fn unescape_xml(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// `file:///a%20b` as `/a b`; None for other schemes or a broken escape.
fn file_uri_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = rest.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok().filter(|p| p.starts_with('/'))
}

/// The local files in a recently-used.xbel, newest first by when they were last changed or
/// opened, with their folder as the note.
fn parse_xbel(text: &str, home: Option<&Path>) -> Vec<Entry> {
    let mut found: Vec<(&str, String)> = Vec::new();
    for chunk in text.split("<bookmark ").skip(1) {
        let tag = &chunk[..chunk.find('>').unwrap_or(chunk.len())];
        let Some(href) = attr(tag, "href") else {
            continue;
        };
        let Some(path) = file_uri_path(&unescape_xml(href)) else {
            continue;
        };
        // ISO 8601 in UTC: newer sorts later as text
        let when = [attr(tag, "visited"), attr(tag, "modified")]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or("");
        found.push((when, path));
    }
    found.sort_by(|a, b| b.0.cmp(a.0));
    found
        .into_iter()
        .take(MAX_FILES)
        .filter_map(|(_, p)| {
            let path = Path::new(&p);
            let note = path.parent().map(|d| short(d, home)).unwrap_or_default();
            path_item(path, note)
        })
        .collect()
}

struct SettingRow {
    name: &'static str,
    page: Page,
    needs: &'static [&'static str],
    lower: String,
}

/// The System window's settings rows with their lowercase names, built once per process.
fn indexed_settings_rows() -> &'static [SettingRow] {
    static ROWS: OnceLock<Vec<SettingRow>> = OnceLock::new();
    ROWS.get_or_init(|| {
        pages::rows()
            .map(|r| SettingRow {
                name: r.name,
                page: r.page,
                needs: r.needs,
                lower: r.name.to_lowercase(),
            })
            .collect()
    })
}

/// The distinct program names named in any settings row's `needs`.
fn settings_needed_programs() -> &'static [&'static str] {
    static NEEDED: OnceLock<Vec<&'static str>> = OnceLock::new();
    NEEDED.get_or_init(|| {
        let mut names = Vec::new();
        for row in indexed_settings_rows() {
            for &prog in row.needs {
                if !names.contains(&prog) {
                    names.push(prog);
                }
            }
        }
        names
    })
}

/// Case-insensitive substring check against an already-lowercased `lower_term`, avoiding heap
/// allocation on the common ASCII path.
pub(crate) fn contains_lower(hay: &str, lower_term: &str) -> bool {
    if lower_term.is_empty() {
        return true;
    }
    if hay.is_ascii() && lower_term.is_ascii() {
        let hb = hay.as_bytes();
        let nb = lower_term.as_bytes();
        if nb.len() > hb.len() {
            return false;
        }
        let first = nb[0];
        let first_upper = first.to_ascii_uppercase();
        let end = hb.len() - nb.len();
        let mut i = 0;
        while i <= end {
            let b = hb[i];
            if (b == first || b == first_upper)
                && hb[i + 1..i + nb.len()].eq_ignore_ascii_case(&nb[1..])
            {
                return true;
            }
            i += 1;
        }
        return false;
    }
    hay.to_lowercase().contains(lower_term)
}

fn ascii_lower_cow(s: &str) -> Cow<'_, str> {
    if s.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(s.to_ascii_lowercase())
    } else {
        Cow::Borrowed(s)
    }
}

/// O(1) lookup table matching `windows::resolve_app_name` / `simple::app_matches_window_id` when
/// scanning many windows against many installed apps.
struct AppIdIndex<'a> {
    by_stem: HashMap<Cow<'a, str>, usize>,
    by_last: HashMap<Cow<'a, str>, usize>,
}

impl<'a> AppIdIndex<'a> {
    fn new(apps: &'a [App]) -> Self {
        let mut by_stem = HashMap::with_capacity(apps.len() * 2);
        let mut by_last = HashMap::with_capacity(apps.len() * 2);
        let insert_token = |by_stem: &mut HashMap<Cow<'a, str>, usize>,
                            by_last: &mut HashMap<Cow<'a, str>, usize>,
                            cand: &'a str,
                            idx: usize| {
            let stem = cand.strip_suffix(".desktop").unwrap_or(cand);
            if !stem.is_empty() {
                by_stem.entry(ascii_lower_cow(stem)).or_insert(idx);
            }
            let last = stem.rsplit('.').next().unwrap_or(stem);
            if !last.is_empty() {
                by_last.entry(ascii_lower_cow(last)).or_insert(idx);
            }
        };
        for (i, app) in apps.iter().enumerate() {
            insert_token(&mut by_stem, &mut by_last, &app.id, i);
            if let Some(wm) = app.wm_class.as_deref() {
                insert_token(&mut by_stem, &mut by_last, wm, i);
            }
            if !app.name.is_empty() {
                let key = ascii_lower_cow(&app.name);
                by_stem.entry(key.clone()).or_insert(i);
                by_last.entry(key).or_insert(i);
            }
            let cmd_bin = app
                .exec
                .split_whitespace()
                .next()
                .unwrap_or("")
                .rsplit('/')
                .next()
                .unwrap_or("");
            if !cmd_bin.is_empty() {
                let key = ascii_lower_cow(cmd_bin);
                by_stem.entry(key.clone()).or_insert(i);
                by_last.entry(key).or_insert(i);
            }
        }
        Self { by_stem, by_last }
    }

    fn resolve<'b>(&self, apps: &'b [App], win: &'b Window) -> &'b str {
        let trimmed = win.app_id.trim();
        let w_stem = trimmed.strip_suffix(".desktop").unwrap_or(trimmed);
        if w_stem.is_empty() {
            return win.app_id.as_str();
        }
        let w_last = w_stem.rsplit('.').next().unwrap_or(w_stem);
        let lookup = |map: &HashMap<Cow<'a, str>, usize>, s: &str| -> Option<usize> {
            let key = ascii_lower_cow(s);
            map.get(key.as_ref()).copied()
        };
        let idx_stem = lookup(&self.by_stem, w_stem);
        let idx_last = (!w_last.is_empty())
            .then(|| lookup(&self.by_last, w_last))
            .flatten();
        let idx = match (idx_stem, idx_last) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        idx.map(|i| apps[i].name.as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(win.app_id.as_str())
    }
}

fn all_in(lower: &str, terms: &[String]) -> bool {
    terms.iter().all(|t| lower.contains(t.as_str()))
}

/// The first `PER_KIND` of `entries` holding every word, those starting with the first word ahead
/// (the order kept otherwise: newest first).
fn first_matches<'a>(entries: impl Iterator<Item = &'a Entry>, terms: &[String]) -> Vec<Item> {
    let first = terms[0].as_str();
    let tail = &terms[1..];
    let mut starts = Vec::with_capacity(PER_KIND);
    let mut rest = Vec::with_capacity(PER_KIND);
    for e in entries {
        if rest.len() == PER_KIND {
            // Once `rest` is full, only entries starting with the first word can still rank ahead.
            if e.lower.starts_with(first) && all_in(&e.lower, tail) {
                starts.push(&e.item);
                if starts.len() == PER_KIND {
                    break;
                }
            }
            continue;
        }
        if !all_in(&e.lower, terms) {
            continue;
        }
        if e.lower.starts_with(first) {
            starts.push(&e.item);
            if starts.len() == PER_KIND {
                break;
            }
        } else {
            rest.push(&e.item);
        }
    }
    starts
        .into_iter()
        .chain(rest)
        .take(PER_KIND)
        .cloned()
        .collect()
}

/// Inline calculator for `Super+W`: evaluates arithmetic (`1920 * 1080`, `(256 + 128) / 2`,
/// `2^10`, `15% of 80`, `50%`, `10 % 3`, `0xff`, `0b1010`) with zero external processes.
/// Returns `None` for plain numbers without an operator or radix prefix so file/app queries
/// like `2026` do not show a redundant calculator row.
fn eval_calc(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() || s.len() > 256 {
        return None;
    }
    let mut p = CalcParser {
        bytes: s.as_bytes(),
        pos: 0,
        depth: 0,
        nontrivial: false,
    };
    let val = p.parse_expr()?;
    p.skip_ws();
    if p.pos != p.bytes.len() || !p.nontrivial || !val.is_finite() {
        return None;
    }
    Some(format_calc(val))
}

fn calc_item(query: &str) -> Option<Item> {
    let value = eval_calc(query)?;
    Some(Item {
        name: format!("= {value}"),
        note: "Copy".to_string(),
        open: Open::CopyText(value),
    })
}

fn format_calc(v: f64) -> String {
    let v = if v == 0.0 { 0.0 } else { v };
    if v.abs() < 1e15 && (v - v.round()).abs() <= 1e-9 * v.abs().max(1.0) {
        let i = v.round() as i64;
        return i.to_string();
    }
    if v.abs() >= 1e15 || (v != 0.0 && v.abs() < 1e-6) {
        let raw = format!("{v:.6e}");
        if let Some((mant, exp)) = raw.split_once('e') {
            let trimmed = mant.trim_end_matches('0').trim_end_matches('.');
            return format!("{trimmed}e{exp}");
        }
        return raw;
    }
    let raw = format!("{v:.9}");
    let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
    if trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

struct CalcParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: u8,
    nontrivial: bool,
}

impl<'a> CalcParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn starts_with_str(&mut self, s: &str) -> bool {
        self.skip_ws();
        self.bytes[self.pos..].starts_with(s.as_bytes())
    }

    fn consume_word_ci(&mut self, word: &str) -> bool {
        self.skip_ws();
        let end = self.pos + word.len();
        if end > self.bytes.len() {
            return false;
        }
        if !self.bytes[self.pos..end].eq_ignore_ascii_case(word.as_bytes()) {
            return false;
        }
        if self.bytes.get(end).is_some_and(u8::is_ascii_alphanumeric) {
            return false;
        }
        self.pos = end;
        true
    }

    fn parse_expr(&mut self) -> Option<f64> {
        self.depth += 1;
        if self.depth > 64 {
            return None;
        }
        let res = self.parse_add();
        self.depth -= 1;
        let mut lhs = res?;
        // Support `15% of 80` (where `%` was already applied as `/ 100.0` by postfix `%` in unary)
        if self.nontrivial && self.consume_word_ci("of") {
            let rhs = self.parse_add()?;
            lhs *= rhs;
        }
        Some(lhs)
    }

    fn parse_add(&mut self) -> Option<f64> {
        let mut lhs = self.parse_mul()?;
        loop {
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    self.nontrivial = true;
                    lhs += self.parse_mul()?;
                }
                Some(b'-') => {
                    self.pos += 1;
                    self.nontrivial = true;
                    lhs -= self.parse_mul()?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<f64> {
        let mut lhs = self.parse_pow()?;
        loop {
            if self.starts_with_str("×") {
                self.pos += "×".len();
                self.nontrivial = true;
                lhs *= self.parse_pow()?;
            } else if self.starts_with_str("÷") {
                self.pos += "÷".len();
                self.nontrivial = true;
                let rhs = self.parse_pow()?;
                if rhs == 0.0 {
                    return None;
                }
                lhs /= rhs;
            } else {
                match self.peek() {
                    Some(b'*') => {
                        self.pos += 1;
                        self.nontrivial = true;
                        lhs *= self.parse_pow()?;
                    }
                    Some(b'/') => {
                        self.pos += 1;
                        self.nontrivial = true;
                        let rhs = self.parse_pow()?;
                        if rhs == 0.0 {
                            return None;
                        }
                        lhs /= rhs;
                    }
                    Some(b'%') => {
                        // Look ahead: if followed by an operand (digit, '.', '(', '+', '-'), treat as
                        // binary modulo (`10 % 3`); otherwise postfix percent (`50%`, `15% of 80`).
                        let save = self.pos;
                        self.pos += 1;
                        self.nontrivial = true;
                        let next = self.peek();
                        let is_binary_mod = matches!(next, Some(b'0'..=b'9' | b'.' | b'('));
                        if is_binary_mod {
                            let rhs = self.parse_pow()?;
                            if rhs == 0.0 {
                                return None;
                            }
                            lhs %= rhs;
                        } else {
                            let _ = save;
                            lhs /= 100.0;
                        }
                    }
                    _ => break,
                }
            }
        }
        Some(lhs)
    }

    fn parse_pow(&mut self) -> Option<f64> {
        let base = self.parse_unary()?;
        if self.peek() == Some(b'^') {
            self.pos += 1;
            self.nontrivial = true;
            let exp = self.parse_pow()?;
            let out = base.powf(exp);
            if !out.is_finite() {
                return None;
            }
            return Some(out);
        }
        Some(base)
    }

    fn parse_unary(&mut self) -> Option<f64> {
        match self.peek() {
            Some(b'+') => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(b'-') => {
                self.pos += 1;
                Some(-self.parse_unary()?)
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<f64> {
        if self.peek() == Some(b'(') {
            self.pos += 1;
            let v = self.parse_expr()?;
            if self.peek() != Some(b')') {
                return None;
            }
            self.pos += 1;
            return Some(v);
        }
        self.parse_number()
    }

    fn parse_number(&mut self) -> Option<f64> {
        self.skip_ws();
        let rest = &self.bytes[self.pos..];
        if rest.len() >= 2 && rest[0] == b'0' && (rest[1] == b'x' || rest[1] == b'X') {
            self.pos += 2;
            let mut acc: u64 = 0;
            let mut digits = 0usize;
            while self.pos < self.bytes.len() {
                let b = self.bytes[self.pos];
                if b == b'_' {
                    self.pos += 1;
                    continue;
                }
                let d = match b {
                    b'0'..=b'9' => (b - b'0') as u64,
                    b'a'..=b'f' => (b - b'a' + 10) as u64,
                    b'A'..=b'F' => (b - b'A' + 10) as u64,
                    _ => break,
                };
                acc = acc.checked_mul(16)?.checked_add(d)?;
                digits += 1;
                self.pos += 1;
            }
            if digits == 0 {
                return None;
            }
            self.nontrivial = true;
            return Some(acc as f64);
        }
        if rest.len() >= 2 && rest[0] == b'0' && (rest[1] == b'b' || rest[1] == b'B') {
            self.pos += 2;
            let mut acc: u64 = 0;
            let mut digits = 0usize;
            while self.pos < self.bytes.len() {
                let b = self.bytes[self.pos];
                if b == b'_' {
                    self.pos += 1;
                    continue;
                }
                let d = match b {
                    b'0' => 0u64,
                    b'1' => 1u64,
                    _ => break,
                };
                acc = acc.checked_mul(2)?.checked_add(d)?;
                digits += 1;
                self.pos += 1;
            }
            if digits == 0 {
                return None;
            }
            self.nontrivial = true;
            return Some(acc as f64);
        }
        let mut buf = String::new();
        let mut has_dot = false;
        let mut has_digit = false;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_digit() {
                buf.push(b as char);
                has_digit = true;
                self.pos += 1;
            } else if b == b'_' && has_digit {
                self.pos += 1;
            } else if b == b'.' && !has_dot {
                has_dot = true;
                buf.push('.');
                self.pos += 1;
            } else {
                break;
            }
        }
        if !has_digit {
            return None;
        }
        buf.parse::<f64>().ok().filter(|v| v.is_finite())
    }
}

#[derive(Default)]
pub struct ResultsCard {
    query: String,
    /// the query's words in lower case
    terms: Vec<String>,
    /// between a panel opening (its first Text) and its closing: data is kept only then
    shown: bool,
    data: Option<SearchData>,
    /// plocate's answer for `query`
    located: Vec<Entry>,
    found: Vec<(Kind, Vec<Item>)>,
}

impl ResultsCard {
    fn find(&mut self, cx: &Cx) {
        self.found.clear();
        if self.terms.is_empty() {
            return;
        }
        let mut groups = self.find_for_terms(cx, &self.terms);
        if groups.is_empty() {
            if let Some(mapped) = infynitae_ui::search::cyrillic_to_latin(&self.query) {
                let alt: Vec<String> = mapped.split_whitespace().map(str::to_lowercase).collect();
                if !alt.is_empty() {
                    groups = self.find_for_terms(cx, &alt);
                }
            }
        }
        if let Some(calc) = calc_item(&self.query) {
            groups.insert(0, (Kind::Calculator, vec![calc]));
        }
        self.found = groups;
    }

    fn find_for_terms(&self, cx: &Cx, terms: &[String]) -> Vec<(Kind, Vec<Item>)> {
        let mut groups: Vec<(Kind, Vec<Item>)> = Vec::new();

        let mut windows: Vec<Item> = Vec::with_capacity(PER_KIND);
        // Per-term candidate app indices whose non-empty name contains that term, computed lazily
        // only for a term actually missed by a window's title and app_id.
        let mut apps_for_term: Vec<Option<Vec<usize>>> = vec![None; terms.len()];
        let mut app_index: Option<AppIdIndex<'_>> = None;
        let mut resolved_directly = 0usize;
        for w in cx.windows {
            let mut all_in_title_or_id = true;
            let mut impossible = false;
            for (ti, t) in terms.iter().enumerate() {
                if !contains_lower(&w.title, t) && !contains_lower(&w.app_id, t) {
                    all_in_title_or_id = false;
                    let list = apps_for_term[ti].get_or_insert_with(|| {
                        cx.apps
                            .iter()
                            .enumerate()
                            .filter_map(|(i, a)| {
                                (!a.name.is_empty() && contains_lower(&a.name, t)).then_some(i)
                            })
                            .collect()
                    });
                    if list.is_empty()
                        || (list.len() <= 8
                            && !list.iter().any(|&ai| {
                                crate::app::app_matches_window_id(&cx.apps[ai], &w.app_id)
                            }))
                    {
                        impossible = true;
                        break;
                    }
                }
            }
            if impossible {
                continue;
            }
            let app = if let Some(index) = &app_index {
                index.resolve(cx.apps, w)
            } else if resolved_directly >= 16 && cx.apps.len() > 16 {
                let index = app_index.insert(AppIdIndex::new(cx.apps));
                index.resolve(cx.apps, w)
            } else {
                resolved_directly += 1;
                crate::cards::windows::resolve_app_name(cx.apps, w)
            };
            if all_in_title_or_id
                || terms.iter().all(|t| {
                    contains_lower(&w.title, t)
                        || contains_lower(app, t)
                        || contains_lower(&w.app_id, t)
                })
            {
                windows.push(Item {
                    name: if w.title.is_empty() {
                        app.to_string()
                    } else {
                        w.title.clone()
                    },
                    note: app.to_string(),
                    open: Open::Window(w.id),
                });
                if windows.len() == PER_KIND {
                    break;
                }
            }
        }
        groups.push((Kind::Windows, windows));
        groups.push((Kind::Settings, self.settings_matches(terms)));
        groups.extend(self.read_kinds(terms));
        groups.retain(|(_, items)| !items.is_empty());
        groups
    }

    fn settings_matches(&self, terms: &[String]) -> Vec<Item> {
        let mut settings: Vec<Item> = Vec::with_capacity(PER_KIND);
        for row in indexed_settings_rows() {
            if !row
                .needs
                .iter()
                .all(|n| self.data.as_ref().is_some_and(|d| d.programs.contains(*n)))
            {
                continue;
            }
            if all_in(&row.lower, terms) {
                settings.push(Item {
                    name: row.name.to_string(),
                    note: row.page.title().to_string(),
                    open: Open::Setting(row.page),
                });
                if settings.len() == PER_KIND {
                    break;
                }
            }
        }
        settings
    }

    /// The kinds read from disk or plocate, matched against `terms` (not empty).
    fn read_kinds(&self, terms: &[String]) -> Vec<(Kind, Vec<Item>)> {
        let mut groups = Vec::new();
        if let Some(d) = &self.data {
            groups.push((Kind::Clipboard, first_matches(d.clipboard.iter(), terms)));
            groups.push((Kind::Clips, first_matches(d.clips.iter(), terms)));
            groups.push((Kind::Recordings, first_matches(d.recordings.iter(), terms)));
            groups.push((Kind::Recent, first_matches(d.recent.iter(), terms)));
        }
        groups.push((Kind::Files, first_matches(self.located.iter(), terms)));
        groups
    }

    fn items(&self) -> impl Iterator<Item = &Item> {
        self.found.iter().flat_map(|(_, items)| items.iter())
    }

    fn open(item: &Item, out: &mut Vec<Action>) {
        match &item.open {
            Open::Window(id) => out.push(Action::Focus(*id)),
            Open::Setting(page) => {
                out.push(Action::RunBackground(
                    crate::cards::settings::open_system_page(page.id()),
                ));
                out.push(Action::ClosePanel);
            }
            Open::Copy(cmd) => {
                out.push(Action::RunBackground(cmd.clone()));
                out.push(Action::ClosePanel);
            }
            Open::CopyText(text) => {
                out.push(Action::CopyText(text.clone()));
                out.push(Action::ClosePanel);
            }
            Open::CopyOwn(req) => {
                out.push(Action::ShellCommand(req.clone()));
                out.push(Action::ClosePanel);
            }
            Open::Path(p) => out.push(Action::OpenUri(p.clone())),
        }
    }
}

impl Card for ResultsCard {
    fn apply(&mut self, key: &str, data: &dyn Any) -> bool {
        if !self.shown {
            return false;
        }
        if let (true, Some(d)) = (key == "search", data.downcast_ref::<SearchData>()) {
            self.data = Some(d.clone());
        } else if let (true, Some(l)) = (key == "located", data.downcast_ref::<Located>()) {
            if l.query != self.query.trim() {
                return false;
            }
            let home = crate::paths::home();
            self.located = l
                .paths
                .iter()
                .filter_map(|p| {
                    let path = Path::new(p);
                    let note = path
                        .parent()
                        .map(|d| short(d, home.as_deref()))
                        .unwrap_or_default();
                    path_item(path, note)
                })
                .collect();
        } else {
            return false;
        }
        // no Cx here: the windows found at the last keystroke stay as they were; settings refresh
        // once SearchData brings the PATH program set.
        if self.terms.is_empty() {
            return false;
        }
        let windows = self
            .found
            .iter()
            .find(|(k, _)| *k == Kind::Windows)
            .map(|(_, items)| items.clone())
            .unwrap_or_default();
        let mut groups = Vec::new();
        groups.push((Kind::Windows, windows));
        groups.push((Kind::Settings, self.settings_matches(&self.terms)));
        groups.extend(self.read_kinds(&self.terms));
        groups.retain(|(_, items)| !items.is_empty());
        if groups.is_empty() {
            if let Some(mapped) = infynitae_ui::search::cyrillic_to_latin(&self.query) {
                let alt: Vec<String> = mapped.split_whitespace().map(str::to_lowercase).collect();
                if !alt.is_empty() {
                    groups.push((Kind::Settings, self.settings_matches(&alt)));
                    groups.extend(self.read_kinds(&alt));
                    groups.retain(|(_, items)| !items.is_empty());
                }
            }
        }
        if let Some(calc) = calc_item(&self.query) {
            groups.insert(0, (Kind::Calculator, vec![calc]));
        }
        self.found = groups;
        true
    }

    fn status(&self, _cx: &Cx) -> Status {
        if self.found.is_empty() {
            Status::Hidden
        } else {
            Status::Ready
        }
    }

    fn header(&self, _cx: &Cx) -> bool {
        false
    }

    fn height(&self, _cx: &Cx, _width: f64) -> f64 {
        self.found
            .iter()
            .map(|(_, items)| SUB_H + items.len() as f64 * ui::ROW_H)
            .sum()
    }

    fn draw(&self, cr: &Context, cx: &Cx, body: Rect, hits: &mut Hits) {
        let clip = cr.clip_extents().ok();
        let visible = |top_y: f64, h: f64| {
            clip.is_none_or(|(_, top, _, bot)| top < bot && top_y + h > top && top_y < bot)
        };
        let mut y = body.1;
        let mut hit = HIT_BASE;
        for (kind, items) in &self.found {
            if visible(y, SUB_H) {
                apps::draw_subhead(cr, cx.theme, body, y, kind.heading());
            }
            y += SUB_H;
            for item in items {
                let row_r = (body.0, y, body.2, ui::ROW_H);
                if visible(y, ui::ROW_H) {
                    ui::row(
                        cr,
                        cx,
                        hits,
                        hit,
                        row_r,
                        &Row {
                            icon: None,
                            name: &item.name,
                            state: &item.note,
                            on: false,
                            right: 0.0,
                        },
                    );
                } else {
                    hits.add(hit, row_r);
                }
                hits.label(hit, format!("{} {}", kind.tag(), item.name));
                hit += 1;
                y += ui::ROW_H;
            }
        }
    }

    fn event(&mut self, ev: &Event, cx: &Cx, out: &mut Vec<Action>) -> bool {
        match ev {
            Event::Text(q) => {
                self.shown = true;
                if self.query == *q {
                    return false;
                }
                let same_words = self.query.trim() == q.trim();
                self.query = (*q).to_string();
                self.terms = q.split_whitespace().map(str::to_lowercase).collect();
                // a space typed after a word: plocate's answer stands
                if !same_words {
                    self.located.clear();
                    // the run for the query before is killed; an empty one only cancels
                    out.push(Action::Locate(self.query.trim().to_string()));
                }
                let had = !self.found.is_empty();
                self.find(cx);
                had || !self.found.is_empty()
            }
            Event::Enter => {
                let Some(first) = self.items().next() else {
                    return false;
                };
                Self::open(first, out);
                true
            }
            Event::Press {
                hit,
                button: Button::Left,
                ..
            } if *hit >= HIT_BASE => {
                let Some(item) = self.items().nth((*hit - HIT_BASE) as usize) else {
                    return false;
                };
                Self::open(item, out);
                true
            }
            _ => false,
        }
    }

    fn panel_closed(&mut self) {
        *self = ResultsCard::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::card::Window;
    use crate::cards::settings::tests::test_cx;
    use crate::theme::Theme;
    use std::time::{Duration, Instant};

    fn theme() -> Theme {
        Theme::from_config(&crate::config::Config::from_text(""))
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("edge-apps-search-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(name: &str, note: &str, open: Open) -> Entry {
        Entry::new(Item {
            name: name.into(),
            note: note.into(),
            open,
        })
    }

    fn file(name: &str, note: &str) -> Entry {
        entry(name, note, Open::Path(format!("/home/a/{name}")))
    }

    /// The card with a panel open (its first Text) and this data.
    fn open_card(data: SearchData, cx: &Cx) -> ResultsCard {
        let mut c = ResultsCard::default();
        c.event(&Event::Text(""), cx, &mut Vec::new());
        assert!(!c.apply("search", &data as &dyn Any), "nothing typed yet");
        c
    }

    fn type_q(c: &mut ResultsCard, q: &str, cx: &Cx) -> Vec<Action> {
        let mut out = Vec::new();
        c.event(&Event::Text(q), cx, &mut out);
        out
    }

    fn shown(c: &ResultsCard) -> Vec<(&'static str, Vec<&str>)> {
        c.found
            .iter()
            .map(|(k, items)| (k.heading(), items.iter().map(|i| i.name.as_str()).collect()))
            .collect()
    }

    fn enter(c: &mut ResultsCard, cx: &Cx) -> Vec<Action> {
        let mut out = Vec::new();
        c.event(&Event::Enter, cx, &mut out);
        out
    }

    #[test]
    fn windows_match_by_title_and_app_and_enter_focuses_the_first() {
        let th = theme();
        let apps = [App {
            id: "org.mozilla.firefox".into(),
            name: "Firefox".into(),
            icon: String::new(),
            exec: "firefox".into(),
            categories: vec![],
            wm_class: None,
            terminal: false,
        }];
        let windows = [
            Window {
                id: 7,
                title: "Bank statement".into(),
                app_id: "org.mozilla.firefox".into(),
                focused: false,
            },
            Window {
                id: 8,
                title: "notes.txt".into(),
                app_id: "foot".into(),
                focused: true,
            },
        ];
        let mut cx = test_cx(&th);
        cx.apps = &apps;
        cx.windows = &windows;
        let mut c = open_card(SearchData::default(), &cx);
        type_q(&mut c, "fire bank", &cx);
        assert_eq!(shown(&c), [("Windows", vec!["Bank statement"])]);
        assert_eq!(c.found[0].1[0].note, "Firefox");
        assert_eq!(enter(&mut c, &cx), [Action::Focus(7)]);
        type_q(&mut c, "NOTES", &cx);
        assert_eq!(shown(&c), [("Windows", vec!["notes.txt"])]);
    }

    #[test]
    fn a_settings_row_is_found_by_its_label_and_opens_its_system_window_page() {
        let th = theme();
        let cx = test_cx(&th);
        let mut c = open_card(SearchData::default(), &cx);
        type_q(&mut c, "reopen", &cx);
        assert_eq!(
            shown(&c),
            [(
                "Settings",
                vec!["Reopen apps", "Open a terminal when nothing was reopened"]
            )]
        );
        assert_eq!(c.found[0].1[0].note, "Default apps");
        assert_eq!(
            enter(&mut c, &cx),
            [
                Action::RunBackground(
                    "setsid -f ~/.local/bin/infynitae-tasks --page defaults >/dev/null 2>&1".into()
                ),
                Action::ClosePanel
            ]
        );
        // every page's table is in the index: the first row of each (when its programs exist)
        let all_programs = SearchData {
            programs: settings_needed_programs()
                .iter()
                .map(|p| (*p).to_string())
                .collect(),
            ..Default::default()
        };
        let mut c_all = open_card(all_programs, &cx);
        for page in Page::ALL {
            let Some(row) = pages::rows_of(page).next() else {
                continue;
            };
            type_q(&mut c_all, row.name, &cx);
            assert!(
                c_all.found[0].1.iter().any(|i| i.note == page.title()),
                "{}: {:?}",
                row.name,
                shown(&c_all)
            );
        }
    }

    #[test]
    fn settings_rows_needing_missing_programs_are_hidden() {
        let th = theme();
        let cx = test_cx(&th);
        let mut c = open_card(SearchData::default(), &cx);
        type_q(&mut c, "Game mode", &cx);
        assert!(
            shown(&c).is_empty(),
            "Game mode should be hidden without gamemoded: {:?}",
            shown(&c)
        );
        type_q(&mut c, "Replay keeps", &cx);
        assert!(
            shown(&c).is_empty(),
            "Replay keeps should be hidden without infynitae-recorder: {:?}",
            shown(&c)
        );

        // SearchSource reads PATH: rows appear once their binaries are executable on PATH
        let dir = temp_dir("needs-path");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for prog in ["gamemoded", "infynitae-recorder"] {
            let p = bin.join(prog);
            std::fs::write(&p, "#!/bin/sh\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let mut src = SearchSource {
            home: Some(dir.clone()),
            config: dir.join("config"),
            defaults: dir.join("defaults"),
            recent_file: dir.join("recent.xbel"),
            clipboard: clipboard::ClipboardSource {
                path: Some(bin.into_os_string()),
            },
        };
        let data = src.read();
        let mut c2 = open_card(data, &cx);
        type_q(&mut c2, "Game mode", &cx);
        assert_eq!(shown(&c2), [("Settings", vec!["Game mode"])]);
        type_q(&mut c2, "Replay keeps", &cx);
        assert_eq!(shown(&c2), [("Settings", vec!["Replay keeps the last"])]);
        // REPLAY_STORAGE also requires gpu-screen-recorder
        type_q(&mut c2, "Replay kept in", &cx);
        assert!(shown(&c2).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clipboard_clips_recordings_and_recent_files_are_grouped_in_that_order() {
        let th = theme();
        let cx = test_cx(&th);
        let data = SearchData {
            clipboard: vec![entry(
                "git push origin main",
                "10:02",
                Open::Copy("copy 1".into()),
            )],
            clips: vec![file("Clip 2026-11-20 push.mkv", "")],
            recordings: vec![file("push-ups.mkv", "")],
            recent: vec![file("push.md", "~/Documents")],
            ..Default::default()
        };
        let mut c = open_card(data, &cx);
        type_q(&mut c, "push", &cx);
        assert_eq!(
            shown(&c),
            [
                ("Clipboard", vec!["git push origin main"]),
                ("Clips", vec!["Clip 2026-11-20 push.mkv"]),
                ("Recordings", vec!["push-ups.mkv"]),
                ("Recent files", vec!["push.md"]),
            ]
        );
        // a clipboard item is copied back in the background and the panel closes
        assert_eq!(
            enter(&mut c, &cx),
            [Action::RunBackground("copy 1".into()), Action::ClosePanel]
        );
        // a press on the clip (the second row) opens it
        let mut out = Vec::new();
        c.event(
            &Event::Press {
                hit: HIT_BASE + 1,
                button: Button::Left,
                at: (0.0, 0.0),
            },
            &cx,
            &mut out,
        );
        assert_eq!(
            out,
            [Action::OpenUri("/home/a/Clip 2026-11-20 push.mkv".into())]
        );
        // a name starting with the word comes first; at most PER_KIND a kind
        let many = SearchData {
            recent: (0..9)
                .map(|i| file(&format!("old push {i}.txt"), ""))
                .chain([file("push list.txt", "")])
                .collect(),
            ..Default::default()
        };
        let mut c = open_card(many, &cx);
        type_q(&mut c, "push", &cx);
        assert_eq!(
            shown(&c),
            [(
                "Recent files",
                vec![
                    "push list.txt",
                    "old push 0.txt",
                    "old push 1.txt",
                    "old push 2.txt"
                ]
            )]
        );
    }

    #[test]
    fn plocate_answers_only_for_the_query_typed_now() {
        let th = theme();
        let cx = test_cx(&th);
        let mut c = open_card(SearchData::default(), &cx);
        assert_eq!(type_q(&mut c, "tax", &cx), [Action::Locate("tax".into())]);
        assert_eq!(
            type_q(&mut c, "taxes", &cx),
            [Action::Locate("taxes".into())]
        );
        // the answer for "tax" came late: dropped
        let late = Located {
            query: "tax".into(),
            paths: vec!["/home/a/tax.pdf".into()],
        };
        assert!(!c.apply("located", &late as &dyn Any));
        assert!(c.found.is_empty());
        let now = Located {
            query: "taxes".into(),
            paths: vec![
                "/home/a/Documents/taxes 2026.pdf".into(),
                // plocate matched the folder, not the name: not shown
                "/home/a/taxes/notes.txt".into(),
            ],
        };
        assert!(c.apply("located", &now as &dyn Any));
        assert_eq!(shown(&c), [("Files", vec!["taxes 2026.pdf"])]);
        // a space after the word asks nothing again and keeps the answer
        assert!(type_q(&mut c, "taxes ", &cx).is_empty());
        assert_eq!(shown(&c), [("Files", vec!["taxes 2026.pdf"])]);
        assert_eq!(
            enter(&mut c, &cx),
            [Action::OpenUri("/home/a/Documents/taxes 2026.pdf".into())]
        );
        // emptied: plocate is only cancelled and nothing shows
        assert_eq!(type_q(&mut c, "", &cx), [Action::Locate(String::new())]);
        assert_eq!(c.status(&cx), Status::Hidden);
        assert!(enter(&mut c, &cx).is_empty());
    }

    #[test]
    fn the_card_keeps_nothing_while_its_panel_is_closed() {
        let th = theme();
        let cx = test_cx(&th);
        let data = SearchData {
            recent: vec![file("a.txt", "")],
            ..Default::default()
        };
        let mut c = open_card(data.clone(), &cx);
        type_q(&mut c, "a.txt", &cx);
        assert_eq!(shown(&c), [("Recent files", vec!["a.txt"])]);
        c.panel_closed();
        assert!(c.data.is_none() && c.found.is_empty() && c.query.is_empty());
        // data that arrives after the closing is not kept
        assert!(!c.apply("search", &data as &dyn Any));
        assert!(c.data.is_none());
    }

    #[test]
    fn height_is_what_is_drawn() {
        let th = theme();
        let cx = test_cx(&th);
        let data = SearchData {
            clipboard: vec![entry("note one", "", Open::Copy("c".into()))],
            recent: (0..6).map(|i| file(&format!("note {i}"), "~")).collect(),
            ..Default::default()
        };
        let mut c = open_card(data, &cx);
        type_q(&mut c, "note", &cx);
        let h = c.height(&cx, 400.0);
        assert_eq!(h, 2.0 * SUB_H + 5.0 * ui::ROW_H);
        let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 400, 600).unwrap();
        let cr = Context::new(&surf).unwrap();
        let mut hits = Hits::new(None, None);
        c.draw(&cr, &cx, (0.0, 0.0, 400.0, h), &mut hits);
        let ids: Vec<u32> = hits.list.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, (HIT_BASE..HIT_BASE + 5).collect::<Vec<_>>());
        let bottom = hits.list.iter().map(|(_, r)| r.1 + r.3).fold(0.0, f64::max);
        assert_eq!(bottom, h);
    }

    #[test]
    fn draw_labels_each_hit_with_its_kind_and_name() {
        let th = theme();
        let mut cx = test_cx(&th);
        let win = [Window {
            id: 1,
            title: "find window".into(),
            app_id: "app".into(),
            focused: false,
        }];
        cx.windows = &win;
        let data = SearchData {
            clipboard: vec![entry("find clip", "", Open::Copy("find clip".into()))],
            clips: vec![file("find-clip.mkv", "")],
            recordings: vec![file("find-rec.mp4", "")],
            recent: vec![file("find-recent.txt", "")],
            ..Default::default()
        };
        let mut c = open_card(data, &cx);
        type_q(&mut c, "find", &cx);
        c.apply(
            "located",
            &crate::locate::Located {
                query: "find".into(),
                paths: vec!["/tmp/find-file.pdf".into()],
            } as &dyn Any,
        );
        let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 400, 600).unwrap();
        let cr = Context::new(&surf).unwrap();
        let mut hits = Hits::new(None, None);
        c.draw(&cr, &cx, (0.0, 0.0, 400.0, c.height(&cx, 400.0)), &mut hits);
        let labels: Vec<&str> = hits
            .texts
            .iter()
            .filter_map(|(id, text)| id.is_some().then_some(text.as_str()))
            .collect();
        assert_eq!(
            labels,
            vec![
                "windows find window",
                "clipboard find clip",
                "clips find-clip.mkv",
                "recordings find-rec.mp4",
                "recent find-recent.txt",
                "files find-file.pdf",
            ]
        );
        assert_eq!(labels.len(), hits.list.len());

        type_q(&mut c, "night", &cx);
        let mut setting_hits = Hits::new(None, None);
        c.draw(
            &cr,
            &cx,
            (0.0, 0.0, 400.0, c.height(&cx, 400.0)),
            &mut setting_hits,
        );
        assert!(
            setting_hits
                .texts
                .iter()
                .any(|(id, text)| *id == Some(HIT_BASE) && text == "settings Night light warmth"),
            "{:?}",
            setting_hits.texts
        );
    }

    #[test]
    fn the_source_reads_the_folders_from_the_config_and_the_recent_files_newest_first() {
        let home = temp_dir("source");
        let clips = home.join("Videos/Clips");
        let recs = home.join("Rec");
        std::fs::create_dir_all(clips.join("a folder")).unwrap();
        std::fs::create_dir_all(&recs).unwrap();
        std::fs::write(clips.join("older.mkv"), "").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(clips.join("older.mkv"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        std::fs::write(clips.join("newer.mkv"), "").unwrap();
        std::fs::write(recs.join("talk.mp4"), "").unwrap();
        // the owner's line wins over the default; a key only in the defaults is read from there
        std::fs::write(
            home.join("config"),
            format!("RECORDINGS_DIR=\"{}\"\n", recs.display()),
        )
        .unwrap();
        std::fs::write(
            home.join("defaults"),
            "CLIPS_DIR=\"$HOME/Videos/Clips\"\nRECORDINGS_DIR=\"$HOME/nowhere\"\n",
        )
        .unwrap();
        std::fs::write(
            home.join("recent.xbel"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0">
  <bookmark href="file://{h}/Docs/old%20plan.odt" added="2026-01-01T10:00:00Z" modified="2026-01-02T10:00:00Z" visited="2026-01-03T10:00:00Z">
  </bookmark>
  <bookmark href="https://example.org/page" added="2026-11-01T10:00:00Z" modified="2026-11-01T10:00:00Z" visited="2026-11-01T10:00:00Z"/>
  <bookmark href="file://{h}/Docs/R&amp;D.txt" added="2026-11-20T10:00:00Z" modified="2026-11-20T10:00:00Z" visited="2026-11-20T10:00:00Z"/>
</xbel>
"#,
                h = home.display()
            ),
        )
        .unwrap();
        let mut src = SearchSource {
            home: Some(home.clone()),
            config: home.join("config"),
            defaults: home.join("defaults"),
            recent_file: home.join("recent.xbel"),
            clipboard: clipboard::ClipboardSource {
                path: Some(home.join("no-bin").into_os_string()),
            },
        };
        let d = src.read();
        let names = |v: &[Entry]| v.iter().map(|e| e.item.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&d.clips), ["newer.mkv", "older.mkv"]);
        assert_eq!(names(&d.recordings), ["talk.mp4"]);
        assert_eq!(names(&d.recent), ["R&D.txt", "old plan.odt"]);
        assert_eq!(d.recent[0].item.note, "~/Docs");
        assert_eq!(
            d.recent[1].item.open,
            Open::Path(format!("{}/Docs/old plan.odt", home.display()))
        );
        assert!(d.clipboard.is_empty(), "cliphist is not on that PATH");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn enter_on_a_settings_row_closes_the_launcher_and_opens_the_system_window() {
        let mut sh = crate::shell::Shell::new(crate::config::Config::from_text(""), Vec::new());
        let apps = sh
            .panels
            .iter()
            .position(|p| p.panel.name == "apps")
            .unwrap();
        assert!(sh.open_panel(apps, false, Instant::now()));
        sh.type_text("x11 apps and");
        sh.actions.clear();
        assert!(sh.key(crate::shell::Key::Enter));
        assert_eq!(sh.open, None);
        let ran: Vec<&Action> = sh.actions.iter().map(|(a, _, _, _)| a).collect();
        assert_eq!(
            ran,
            [&Action::RunBackground(
                "setsid -f ~/.local/bin/infynitae-tasks --page defaults >/dev/null 2>&1".into()
            )]
        );
    }

    /// The budget: a keystroke's results in under 16 ms with 500 windows, 500 apps and 500 entries
    /// of each kind read from disk, through the whole launcher (its search, favorites, apps list and
    /// these results), typing and the frame drawn.
    #[test]
    fn a_keystroke_with_500_windows_apps_and_entries_is_typed_and_drawn_in_16_ms() {
        let apps: Vec<App> = (0..500)
            .map(|i| App {
                id: format!("app{i}"),
                name: format!("App number {i}"),
                icon: String::new(),
                exec: format!("app{i}"),
                categories: vec!["Utility".into()],
                wm_class: None,
                terminal: false,
            })
            .collect();
        let mut sh = crate::shell::Shell::new(crate::config::Config::from_text(""), apps);
        sh.windows = (0..500)
            .map(|i| Window {
                id: i,
                title: format!("Document {i} - Editor"),
                app_id: format!("app{i}"),
                focused: false,
            })
            .collect();
        let idx = sh
            .panels
            .iter()
            .position(|p| p.panel.name == "apps")
            .unwrap();
        assert!(sh.open_panel(idx, false, Instant::now()));
        let many = |what: &str| -> Vec<Entry> {
            (0..500)
                .map(|i| file(&format!("{what} {i} document.txt"), "~/Documents"))
                .collect()
        };
        let data = SearchData {
            clipboard: (0..500)
                .map(|i| entry(&format!("copied text {i}"), "", Open::Copy("c".into())))
                .collect(),
            clips: many("clip"),
            recordings: many("recording"),
            recent: many("recent"),
            ..Default::default()
        };
        assert!(!sh.apply("apps", "search", &data as &dyn Any));
        let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 1280, 800).unwrap();
        let cr = Context::new(&surf).unwrap();
        sh.draw(&cr, 1280.0, 800.0);
        let mut worst = Duration::ZERO;
        let mut query = String::new();
        // "document 1": every kind matches as the words grow
        for ch in "document 1".chars() {
            query.push(ch);
            let t = Instant::now();
            sh.type_text(&query);
            sh.draw(&cr, 1280.0, 800.0);
            worst = worst.max(t.elapsed());
        }
        let shown = sh.panels[idx].cards.iter().any(|pc| {
            pc.word.kind == "results" && pc.card.status(&test_cx(&theme())) == Status::Ready
        });
        assert!(shown, "the results card shows");
        eprintln!("slowest keystroke with 500 of each: {worst:?}");
        assert!(
            worst < Duration::from_millis(16),
            "slowest keystroke {worst:?}"
        );
    }

    #[test]
    fn app_id_index_matches_resolve_app_name_across_edge_cases() {
        let apps = vec![
            App {
                id: "org.mozilla.firefox.desktop".into(),
                name: "Firefox".into(),
                exec: "/usr/bin/firefox %u".into(),
                wm_class: Some("Firefox-Bin".into()),
                ..Default::default()
            },
            App {
                id: "org.mozilla.firefox".into(),
                name: "Second Firefox".into(),
                exec: "firefox".into(),
                ..Default::default()
            },
            App {
                id: "empty-name".into(),
                name: String::new(),
                exec: "emptybin".into(),
                ..Default::default()
            },
            App {
                id: "empty-name".into(),
                name: "Shadowed Name".into(),
                exec: "emptybin".into(),
                ..Default::default()
            },
            App {
                id: "foot".into(),
                name: "Foot Terminal".into(),
                exec: "/usr/bin/foot --server".into(),
                ..Default::default()
            },
        ];
        let index = AppIdIndex::new(&apps);
        let cases = [
            "org.mozilla.firefox",
            "ORG.MOZILLA.FIREFOX.desktop",
            "firefox",
            "firefox-bin",
            "  Firefox  ",
            "empty-name",
            "foot",
            "foo.",
            "",
            "   ",
            "unmatched.App",
        ];
        for (i, app_id) in cases.iter().enumerate() {
            let win = Window {
                id: i as u64,
                title: String::new(),
                app_id: (*app_id).into(),
                focused: false,
            };
            assert_eq!(
                index.resolve(&apps, &win),
                crate::cards::windows::resolve_app_name(&apps, &win),
                "app_id={app_id:?}"
            );
        }
    }

    #[test]
    fn contains_lower_matches_ascii_and_unicode() {
        assert!(contains_lower("Document 42", "document"));
        assert!(contains_lower("Document 42", "42"));
        assert!(contains_lower("Document 42", ""));
        assert!(!contains_lower("Doc", "document"));
        assert!(contains_lower("Übung Café", "übung"));
        assert!(contains_lower("Übung Café", "café"));
        assert!(contains_lower("İstanbul", "i\u{307}stanbul"));
    }

    #[test]
    fn window_search_resolves_app_name_across_many_windows_and_stays_fast() {
        let th = theme();
        let mut apps: Vec<App> = (0..50)
            .map(|i| App {
                id: format!("org.example.tool{i}"),
                name: format!("Tool Suite {i}"),
                exec: format!("tool{i}"),
                ..Default::default()
            })
            .collect();
        apps[45].name = "Special Browser".into();
        let windows: Vec<Window> = (0..50)
            .map(|i| Window {
                id: i,
                title: format!("Untitled {i}"),
                app_id: format!("tool{i}"),
                focused: false,
            })
            .collect();
        let mut cx = test_cx(&th);
        cx.apps = &apps;
        cx.windows = &windows;
        let mut c = open_card(SearchData::default(), &cx);
        // Matches via resolved app name at index 45 (>16 threshold).
        type_q(&mut c, "special", &cx);
        assert_eq!(shown(&c), [("Windows", vec!["Untitled 45"])]);
        assert_eq!(c.found[0].1[0].note, "Special Browser");
        // Matches >16 apps by name ("tool") and only window 49 by title ("49"), exercising AppIdIndex.
        type_q(&mut c, "tool suite 49", &cx);
        assert_eq!(shown(&c), [("Windows", vec!["Untitled 49"])]);
        assert_eq!(c.found[0].1[0].note, "Tool Suite 49");
    }

    #[test]
    fn clipped_results_draw_still_registers_offscreen_hits_and_labels() {
        let th = theme();
        let cx = test_cx(&th);
        let data = SearchData {
            clips: (0..4)
                .map(|i| file(&format!("find clip {i}"), ""))
                .collect(),
            recent: (0..4)
                .map(|i| file(&format!("find recent {i}"), "~"))
                .collect(),
            ..Default::default()
        };
        let mut c = open_card(data, &cx);
        type_q(&mut c, "find", &cx);
        let h = c.height(&cx, 400.0);
        let surf = cairo::ImageSurface::create(cairo::Format::ARgb32, 400, 120).unwrap();
        let cr = Context::new(&surf).unwrap();
        // Clip to the top 80 px so most rows sit below the clip rect.
        cr.rectangle(0.0, 0.0, 400.0, 80.0);
        cr.clip();
        let mut hits = Hits::new(None, None);
        c.draw(&cr, &cx, (0.0, 0.0, 400.0, h), &mut hits);
        assert_eq!(hits.list.len(), 8);
        assert_eq!(hits.texts.len(), 8);
        assert_eq!(
            hits.texts[7],
            (Some(HIT_BASE + 7), "recent find recent 3".into())
        );
    }

    #[test]
    fn inline_calculator_evaluates_and_rejects_plain_numbers() {
        assert_eq!(eval_calc("1920 * 1080").as_deref(), Some("2073600"));
        assert_eq!(eval_calc("(256 + 128) / 2").as_deref(), Some("192"));
        assert_eq!(eval_calc("0.1 + 0.2").as_deref(), Some("0.3"));
        assert_eq!(eval_calc("15% of 80").as_deref(), Some("12"));
        assert_eq!(eval_calc("50%").as_deref(), Some("0.5"));
        assert_eq!(eval_calc("10 % 3").as_deref(), Some("1"));
        assert_eq!(eval_calc("2^3^2").as_deref(), Some("512"));
        assert_eq!(eval_calc("0xff").as_deref(), Some("255"));
        assert_eq!(eval_calc("0b1010 + 5").as_deref(), Some("15"));
        assert_eq!(eval_calc("1_000 × 2 ÷ 4").as_deref(), Some("500"));
        assert_eq!(eval_calc("-3 + 3").as_deref(), Some("0"));
        // Plain numbers and invalid/unsafe expressions return None.
        assert_eq!(eval_calc("2026"), None);
        assert_eq!(eval_calc("3.14"), None);
        assert_eq!(eval_calc("1 / 0"), None);
        assert_eq!(eval_calc("10 % 0"), None);
        assert_eq!(eval_calc("999^999"), None);
        assert_eq!(eval_calc("firefox"), None);
        assert_eq!(
            eval_calc(&format!("{}1{}", "(".repeat(80), ")".repeat(80))),
            None
        );
    }

    #[test]
    fn inline_calculator_shows_first_and_enter_copies_answer() {
        let th = theme();
        let cx = test_cx(&th);
        let mut c = open_card(SearchData::default(), &cx);
        type_q(&mut c, "1920 * 1080", &cx);
        assert_eq!(shown(&c), [("Calculator", vec!["= 2073600"])]);
        // Async SearchData arrival must preserve the Calculator row.
        assert!(c.apply("search", &SearchData::default()));
        assert_eq!(shown(&c), [("Calculator", vec!["= 2073600"])]);
        let mut out = Vec::new();
        assert!(c.event(&Event::Enter, &cx, &mut out));
        assert_eq!(
            out,
            vec![Action::CopyText("2073600".into()), Action::ClosePanel]
        );
    }
}
