//! What the launcher's search finds besides apps (`apps/results`, placed under the apps list):
//! open windows, settings rows, and files by name. Grouped by kind, a few rows each, only while
//! something is typed.
//!
//! Windows and settings are searched in memory on the keystroke (zero disk I/O on panel open;
//! `SearchSource` only checks which settings-required binaries exist on `$PATH`). Files by name
//! come from `plocate` on a debounced worker thread (`crate::locate`), ranked with `$HOME` user
//! folders and filename matches ahead of hidden/system paths. When the panel closes the card drops
//! its transient search state.

use crate::app::App;
use crate::card::{Action, Button, Card, Cx, Data, Event, Hits, Rect, Source, Status, Window};
use crate::cards::apps;
use crate::locate::{is_locatable, Located};
use crate::provider::{CardKind, Size};
use crate::ui::{self, Row};
use cairo::Context;
use infynitae_settings::pages::{self, Page};
use std::any::Any;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

pub const KIND: CardKind = CardKind {
    id: "results",
    title: "Search results",
    about: "Windows, settings and files matching the search",
    sizes: &[Size::M],
    default: Size::M,
    half: false,
    // "located" is not fetched (no source answers to it): plocate's answers come under that key
    sources: &["search", "located"],
};

/// Rows shown per kind.
const PER_KIND: usize = 4;
const SUB_H: f64 = 22.0;
const HIT_BASE: u32 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Windows,
    Settings,
    Files,
}

impl Kind {
    fn heading(self) -> &'static str {
        match self {
            Kind::Windows => "Windows",
            Kind::Settings => "Settings",
            Kind::Files => "Files",
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Kind::Windows => "windows",
            Kind::Settings => "settings",
            Kind::Files => "files",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Open {
    Window(u64),
    /// the System window on this page
    Setting(Page),
    Path(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Item {
    name: String,
    /// the second line: the app, the settings card, or the folder
    note: String,
    open: Open,
}

/// A located file entry with lowercased filename and tier rank metadata.
#[derive(Clone, Debug, PartialEq)]
struct FileEntry {
    item: Item,
    lower_name: String,
    /// 0 = normal path under `$HOME`, 1 = hidden/dotfile under `$HOME`, 2 = outside `$HOME`.
    home_tier: u8,
    path_len: usize,
}

/// Lightweight data read when the panel opens: only the small set of settings `needs` binaries
/// currently executable on `$PATH` (no config, clipboard, folder, or XBEL disk scans).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchData {
    programs: HashSet<String>,
}

#[derive(Default)]
pub struct SearchSource {
    /// Override `$PATH` for tests; `None` reads `std::env::var("PATH")`.
    path: Option<String>,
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
    fn read(&self) -> SearchData {
        let path_env = self
            .path
            .clone()
            .unwrap_or_else(|| std::env::var("PATH").unwrap_or_default());
        let mut programs = HashSet::new();
        for &prog in settings_needed_programs() {
            if crate::cards::quick::has_program(&path_env, prog) {
                programs.insert(prog.to_string());
            }
        }
        SearchData { programs }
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

/// Classifies a path relative to `$HOME`:
/// 0 = visible path under `$HOME`, 1 = path under `$HOME` with any hidden dot-component, 2 = outside.
fn home_tier(path: &Path, home: Option<&Path>) -> u8 {
    let Some(rel) = home.and_then(|h| path.strip_prefix(h).ok()) else {
        return 2;
    };
    let hidden = rel
        .components()
        .any(|c| c.as_os_str().to_string_lossy().starts_with('.'));
    if hidden {
        1
    } else {
        0
    }
}

fn file_entry(raw_path: &str, home: Option<&Path>) -> Option<FileEntry> {
    let path = Path::new(raw_path);
    let name = path.file_name()?.to_string_lossy().into_owned();
    let note = path.parent().map(|d| short(d, home)).unwrap_or_default();
    let lower_name = name.to_lowercase();
    Some(FileEntry {
        item: Item {
            name,
            note,
            open: Open::Path(raw_path.to_string()),
        },
        lower_name,
        home_tier: home_tier(path, home),
        path_len: raw_path.len(),
    })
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

/// O(1) lookup table matching `windows::resolve_app_name` / `app_matches_window_id` when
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

fn word_prefix(hay: &str, needle: &str) -> bool {
    hay.split(|c: char| !c.is_alphanumeric())
        .any(|w| w.starts_with(needle))
}

/// Filename match quality (lower is better):
/// 0 = exact filename (or stem), 1 = prefix, 2 = word prefix, 3 = substring.
fn filename_rank(lower_name: &str, terms: &[String]) -> u8 {
    let first = terms[0].as_str();
    let stem = lower_name
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(lower_name);
    if terms.len() == 1 && (lower_name == first || stem == first) {
        0
    } else if lower_name.starts_with(first) {
        1
    } else if word_prefix(lower_name, first) {
        2
    } else {
        3
    }
}

/// `(home_tier, filename_rank, path_len, original_index)` — lower sorts first.
type FileScore = (u8, u8, usize, usize);

/// Ranks located files with visible `$HOME` paths first, hidden `$HOME` paths second, and system
/// paths last; within each tier prefers stronger filename matches and shorter paths.
fn rank_file_matches(entries: &[FileEntry], terms: &[String]) -> Vec<Item> {
    if terms.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(FileScore, &Item)> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| all_in(&e.lower_name, terms))
        .map(|(idx, e)| {
            let key = (
                e.home_tier,
                filename_rank(&e.lower_name, terms),
                e.path_len,
                idx,
            );
            (key, &e.item)
        })
        .collect();
    if scored.len() > PER_KIND {
        scored.select_nth_unstable_by_key(PER_KIND - 1, |&(k, _)| k);
        scored.truncate(PER_KIND);
    }
    scored.sort_unstable_by_key(|&(k, _)| k);
    scored.into_iter().map(|(_, item)| item.clone()).collect()
}

#[derive(Default)]
pub struct ResultsCard {
    query: String,
    terms: Vec<String>,
    /// between a panel opening (its first Text) and its closing: data is kept only then
    shown: bool,
    data: Option<SearchData>,
    /// plocate's answer for `query`
    located: Vec<FileEntry>,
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
        groups.push((Kind::Files, rank_file_matches(&self.located, terms)));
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
            let mut seen = HashSet::with_capacity(l.paths.len());
            self.located = l
                .paths
                .iter()
                .filter(|p| seen.insert(p.as_str()))
                .filter_map(|p| file_entry(p, home.as_deref()))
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
        let mut groups = vec![
            (Kind::Windows, windows),
            (Kind::Settings, self.settings_matches(&self.terms)),
            (Kind::Files, rank_file_matches(&self.located, &self.terms)),
        ];
        groups.retain(|(_, items)| !items.is_empty());
        if groups.is_empty() {
            if let Some(mapped) = infynitae_ui::search::cyrillic_to_latin(&self.query) {
                let alt: Vec<String> = mapped.split_whitespace().map(str::to_lowercase).collect();
                if !alt.is_empty() {
                    groups.push((Kind::Settings, self.settings_matches(&alt)));
                    groups.push((Kind::Files, rank_file_matches(&self.located, &alt)));
                    groups.retain(|(_, items)| !items.is_empty());
                }
            }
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
                let trimmed = q.trim();
                let same_words = self.query.trim() == trimmed;
                self.query = (*q).to_string();
                self.terms = trimmed.split_whitespace().map(str::to_lowercase).collect();
                // a space typed after a word: plocate's answer stands
                if !same_words {
                    self.located.clear();
                    if is_locatable(trimmed) {
                        out.push(Action::Locate(trimmed.to_string()));
                    } else {
                        // empty query cancels any run in flight without spawning plocate
                        out.push(Action::Locate(String::new()));
                    }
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
    use std::path::PathBuf;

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

    fn open_card(data: SearchData, cx: &Cx) -> ResultsCard {
        let mut c = ResultsCard::default();
        let mut out = Vec::new();
        c.event(&Event::Text(""), cx, &mut out);
        c.apply("search", &data as &dyn Any);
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
    fn hidden_until_typed_and_matching_and_dropped_on_close() {
        let th = theme();
        let mut cx = test_cx(&th);
        let wins = [Window {
            id: 7,
            title: "Budget 2026".into(),
            app_id: "libreoffice-calc".into(),
            focused: false,
            minimized: false,
        }];
        cx.windows = &wins;

        let mut c = open_card(SearchData::default(), &cx);
        assert_eq!(c.status(&cx), Status::Hidden);

        // Single character still matches windows in memory, but cancels/skips plocate.
        assert_eq!(type_q(&mut c, "b", &cx), [Action::Locate(String::new())]);
        assert_eq!(shown(&c)[0], ("Windows", vec!["Budget 2026"]));

        assert_eq!(
            type_q(&mut c, "budget", &cx),
            [Action::Locate("budget".into())]
        );
        assert_eq!(c.status(&cx), Status::Ready);
        assert_eq!(enter(&mut c, &cx), [Action::Focus(7)]);

        c.panel_closed();
        assert_eq!(c.status(&cx), Status::Hidden);
        assert!(c.data.is_none());
        assert!(c.located.is_empty());
    }

    #[test]
    fn calculator_is_removed_and_math_shows_no_calculator_row() {
        let th = theme();
        let cx = test_cx(&th);
        let mut c = open_card(SearchData::default(), &cx);
        type_q(&mut c, "1920 * 1080", &cx);
        assert!(shown(&c).is_empty());
        assert!(enter(&mut c, &cx).is_empty());
    }

    #[test]
    fn settings_rows_respect_path_needs_and_open_system_page() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("path");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let th = theme();
        let cx = test_cx(&th);

        // Empty PATH: rows without `needs` still match, rows needing a binary stay hidden.
        let src_empty = SearchSource {
            path: Some(bin.to_string_lossy().into_owned()),
        };
        let mut c = open_card(src_empty.read(), &cx);
        type_q(&mut c, "border", &cx);
        assert!(
            shown(&c)
                .iter()
                .any(|(heading, items)| *heading == "Settings" && !items.is_empty()),
            "settings row without PATH needs should match: {:?}",
            shown(&c)
        );
        let acts = enter(&mut c, &cx);
        assert_eq!(acts.len(), 2);
        assert!(matches!(acts[0], Action::RunBackground(_)));
        assert_eq!(acts[1], Action::ClosePanel);

        // Putting a needed binary on PATH makes its settings rows searchable.
        if let Some(&prog) = settings_needed_programs().first() {
            let p = bin.join(prog);
            std::fs::write(&p, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            let src_with = SearchSource {
                path: Some(bin.to_string_lossy().into_owned()),
            };
            let data = src_with.read();
            assert!(data.programs.contains(prog));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn located_files_rank_visible_home_and_filename_prefix_first_and_drop_stale() {
        let th = theme();
        let cx = test_cx(&th);
        let home = crate::paths::home().unwrap_or_else(|| PathBuf::from("/home/tester"));
        let h = home.display();

        let mut c = open_card(SearchData::default(), &cx);
        assert_eq!(type_q(&mut c, "tax", &cx), [Action::Locate("tax".into())]);
        assert_eq!(
            type_q(&mut c, "taxes", &cx),
            [Action::Locate("taxes".into())]
        );

        // Stale answer for "tax" is dropped.
        let stale = Located {
            query: "tax".into(),
            paths: vec![format!("{h}/tax.txt")],
        };
        assert!(!c.apply("located", &stale as &dyn Any));

        // Fresh answer with system, hidden home, and visible home paths in worst order.
        let fresh = Located {
            query: "taxes".into(),
            paths: vec![
                "/usr/share/doc/taxes.md".into(),
                format!("{h}/.cache/taxes-backup.txt"),
                format!("{h}/Documents/my_taxes_draft.pdf"),
                format!("{h}/Documents/taxes.pdf"),
                format!("{h}/Documents/taxes.pdf"), // duplicate
                format!("{h}/Notes/taxes-2026.md"),
            ],
        };
        assert!(c.apply("located", &fresh as &dyn Any));
        let files = &shown(&c)[0];
        assert_eq!(files.0, "Files");
        assert_eq!(
            files.1,
            vec![
                "taxes.pdf",
                "taxes-2026.md",
                "my_taxes_draft.pdf",
                "taxes-backup.txt",
            ]
        );
        assert_eq!(
            enter(&mut c, &cx),
            [Action::OpenUri(format!("{h}/Documents/taxes.pdf"))]
        );
        assert_eq!(type_q(&mut c, "", &cx), [Action::Locate(String::new())]);
    }

    #[test]
    fn windows_resolve_app_name_and_cyrillic_layout_fallback() {
        let th = theme();
        let mut cx = test_cx(&th);
        let apps = [App {
            id: "firefox".into(),
            name: "Firefox".into(),
            exec: "firefox".into(),
            ..Default::default()
        }];
        let wins = [Window {
            id: 42,
            title: "Docs".into(),
            app_id: "firefox".into(),
            focused: false,
            minimized: false,
        }];
        cx.apps = &apps;
        cx.windows = &wins;

        let mut c = open_card(SearchData::default(), &cx);
        // "ашкуащч" is "firefox" typed on a Russian keyboard layout.
        type_q(&mut c, "ашкуащч", &cx);
        assert_eq!(shown(&c), [("Windows", vec!["Docs"])]);
        assert_eq!(enter(&mut c, &cx), [Action::Focus(42)]);
    }
}
