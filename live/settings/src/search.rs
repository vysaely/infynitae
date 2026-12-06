//! The System window's search: every typed word must match a word of the result. A word matches
//! exactly, as the start of a word, or one letter off (typed words of 4 letters or more: one
//! letter missing, added, changed or two swapped). Where it matches weighs too: the label most,
//! then the row's other words, its page and heading, its choices, its config key.
//!
//! The index is the tables themselves (`settings`) and the Tasks pages; nothing is built at run
//! time. What the window adds (running processes, config keys no page shows) it passes as `Doc`s.

use crate::pages::{self, Page};
use crate::{Control, LookControl};

/// At most this many results.
pub const CAP: usize = 12;

const LABEL: u32 = 5;
const ALSO: u32 = 4;
const SECTION: u32 = 3;
const CHOICE: u32 = 2;
const KEY: u32 = 1;

/// Results show in this order, each group under its heading.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Settings,
    Tasks,
    Running,
}

/// What the search reads of one candidate.
#[derive(Clone, Copy, Debug, Default)]
pub struct Doc<'a> {
    pub label: &'a str,
    pub also: &'a [&'a str],
    /// the page's title and the heading above the row
    pub section: [&'a str; 2],
    /// (value, word) of a pick
    pub choices: &'a [(&'a str, &'a str)],
    pub key: &'a str,
}

/// One setting row as the search sees it.
#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub page: Page,
    /// the heading the row sits under on its page; "" for none
    pub heading: &'static str,
    pub label: &'static str,
    pub key: &'static str,
    pub also: &'static [&'static str],
    pub choices: &'static [(&'static str, &'static str)],
}

/// A result from the index.
#[derive(Clone, Copy, Debug)]
pub enum Static {
    Setting(Entry),
    Page(Page),
}

/// A ranked result.
#[derive(Clone, Copy, Debug)]
pub struct Found<T> {
    pub group: Group,
    pub score: u32,
    pub item: T,
}

fn row(page: Page, heading: &'static str, s: &crate::Setting) -> Entry {
    let choices = match s.control {
        Control::Pick(c) => c,
        _ => &[],
    };
    Entry {
        page,
        heading,
        label: s.name,
        key: s.key,
        also: s.also,
        choices,
    }
}

fn look_row(heading: &'static str, r: &crate::LookRow) -> Entry {
    let choices = match r.control {
        LookControl::Pick(c) => c,
        _ => &[],
    };
    Entry {
        page: Page::Appearance,
        heading,
        label: r.name,
        key: r.key,
        also: r.also,
        choices,
    }
}

/// Every setting row of every table.
pub fn settings() -> impl Iterator<Item = Entry> {
    let tables: [(Page, &'static [crate::Setting]); 9] = [
        (Page::Display, pages::display::TABLE),
        (Page::Windows, pages::windows::TABLE),
        (Page::Input, pages::input::TABLE),
        (Page::Apps, pages::apps::TABLE),
        (Page::Games, pages::games::TABLE),
        (Page::Recording, pages::recording::TABLE),
        (Page::Lock, pages::lock::TABLE),
        (Page::Privacy, pages::privacy::TABLE),
        (Page::Advanced, pages::advanced::TABLE),
    ];
    let looks: [(&'static str, &'static [crate::LookRow]); 3] = [
        ("", pages::look::TABLE_APPEARANCE),
        ("Wallpaper", pages::look::TABLE_WALLPAPER),
        ("Fonts, icons, cursor", pages::look::TABLE_FONTS),
    ];
    let found = pages::apps::FOUND.iter().map(|f| Entry {
        page: Page::Apps,
        heading: "",
        label: f.name,
        key: f.key,
        also: f.also,
        choices: &[],
    });
    tables
        .into_iter()
        .flat_map(|(page, t)| t.iter().map(move |s| row(page, "", s)))
        .chain(
            looks
                .into_iter()
                .flat_map(|(h, t)| t.iter().map(move |r| look_row(h, r))),
        )
        .chain(found)
}

/// The settings and the Tasks pages, as candidates for `rank`.
pub fn index() -> impl Iterator<Item = (Group, Static)> {
    settings()
        .map(|e| (Group::Settings, Static::Setting(e)))
        .chain(
            Page::ALL
                .into_iter()
                .filter(|p| p.is_task())
                .map(|p| (Group::Tasks, Static::Page(p))),
        )
}

impl Static {
    /// What the search reads of it.
    pub fn doc(&self) -> Doc<'static> {
        match self {
            Static::Setting(e) => Doc {
                label: e.label,
                also: e.also,
                section: [e.page.title(), e.heading],
                choices: e.choices,
                key: e.key,
            },
            Static::Page(p) => Doc {
                label: p.title(),
                also: p.also(),
                ..Doc::default()
            },
        }
    }
}

/// The typed words, lower case.
pub fn words(query: &str) -> Vec<String> {
    split(&query.to_lowercase()).map(str::to_string).collect()
}

fn split(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

/// 3 for the same word, 2 for its start, 1 for one letter off; both lower case.
fn fit(typed: &str, word: &str) -> u32 {
    if typed == word {
        3
    } else if word.starts_with(typed) {
        2
    } else if typed.chars().count() >= 4 && word.chars().count() >= 4 && one_off(typed, word) {
        1
    } else {
        0
    }
}

/// One letter missing, added, changed, or two next to each other swapped.
fn one_off(a: &str, b: &str) -> bool {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (short, long) = if a.len() <= b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    if long.len() - short.len() > 1 {
        return false;
    }
    let same_start = short
        .iter()
        .zip(long.iter())
        .take_while(|(x, y)| x == y)
        .count();
    if short.len() == long.len() {
        let i = same_start;
        // changed, or swapped with the next one
        short[i + 1..] == long[i + 1..]
            || (i + 1 < short.len()
                && short[i] == long[i + 1]
                && short[i + 1] == long[i]
                && short[i + 2..] == long[i + 2..])
    } else {
        short[same_start..] == long[same_start + 1..]
    }
}

/// The score of `doc` for the typed words; `None` when a word matches nothing.
pub fn score(typed: &[String], doc: &Doc) -> Option<u32> {
    let fields = std::iter::once((LABEL, doc.label))
        .chain(doc.also.iter().map(|a| (ALSO, *a)))
        .chain(doc.section.iter().map(|s| (SECTION, *s)))
        .chain(doc.choices.iter().map(|(_, w)| (CHOICE, *w)))
        .chain(std::iter::once((KEY, doc.key)));
    let lower: Vec<(u32, String)> = fields.map(|(w, t)| (w, t.to_lowercase())).collect();
    let mut total = 0;
    for t in typed {
        let best = lower
            .iter()
            .flat_map(|(weight, text)| split(text).map(move |w| weight * fit(t, w)))
            .max()
            .unwrap_or(0);
        if best == 0 {
            return None;
        }
        total += best;
    }
    // A field whose every word was typed counts once more, so "wallpaer" puts the row called
    // "wallpaper" above "Colours from the wallpaper".
    let whole: u32 = lower
        .iter()
        .filter(|(_, text)| {
            let mut ws = split(text).peekable();
            ws.peek().is_some() && ws.all(|w| typed.iter().any(|t| fit(t, w) > 0))
        })
        .map(|(weight, _)| weight)
        .sum();
    Some(total + whole)
}

/// The best `CAP` candidates for the typed words, best first within each group, groups in
/// order. No words find nothing.
pub fn rank<T>(
    typed: &[String],
    candidates: impl IntoIterator<Item = (Group, T)>,
    doc: impl Fn(&T) -> Doc<'_>,
) -> Vec<Found<T>> {
    if typed.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<Found<T>> = candidates
        .into_iter()
        .filter_map(|(group, item)| {
            let score = score(typed, &doc(&item))?;
            Some(Found { group, score, item })
        })
        .collect();
    found.sort_by_key(|f| std::cmp::Reverse(f.score));
    found.truncate(CAP);
    found.sort_by_key(|f| f.group);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn top(query: &str) -> Vec<Found<Static>> {
        rank(&words(query), index(), |s| s.doc())
    }

    fn first_key(query: &str) -> &'static str {
        match top(query).first().map(|f| f.item) {
            Some(Static::Setting(e)) => e.key,
            other => panic!("{query}: first result is {other:?}"),
        }
    }

    fn doc(label: &'static str) -> Doc<'static> {
        Doc {
            label,
            ..Doc::default()
        }
    }

    #[test]
    fn nigt_finds_night_light_warmth() {
        assert_eq!(first_key("nigt"), "NIGHT_LIGHT_TEMP");
    }

    #[test]
    fn wallpaer_finds_the_wallpaper_picture() {
        assert_eq!(first_key("wallpaer"), "WALLPAPER");
    }

    #[test]
    fn dark_mode_finds_dark_or_light() {
        assert_eq!(first_key("dark mode"), "COLOR_SCHEME");
    }

    #[test]
    fn xkb_finds_only_the_xkb_keys() {
        let keys: Vec<&str> = top("XKB")
            .iter()
            .map(|f| match f.item {
                Static::Setting(e) => e.key,
                Static::Page(p) => p.id(),
            })
            .collect();
        assert!(!keys.is_empty());
        assert!(keys.iter().all(|k| k.starts_with("XKB_")), "{keys:?}");
    }

    #[test]
    fn task_manager_finds_processes_and_the_monitor_setting() {
        let found = top("task manager");
        assert!(found
            .iter()
            .any(|f| f.group == Group::Tasks && matches!(f.item, Static::Page(Page::Processes))));
        assert!(found
            .iter()
            .any(|f| matches!(f.item, Static::Setting(e) if e.key == "SYSTEM_MONITOR")));
    }

    #[test]
    fn three_letter_words_get_no_typo_match() {
        assert_eq!(score(&words("cpy"), &doc("cpu")), None);
        assert!(score(&words("ligt"), &doc("light")).is_some());
    }

    #[test]
    fn every_typed_word_must_match() {
        assert_eq!(score(&words("night zebra"), &doc("Night light")), None);
    }

    #[test]
    fn exact_beats_prefix_beats_typo() {
        let exact = score(&words("light"), &doc("light")).unwrap();
        let prefix = score(&words("ligh"), &doc("light")).unwrap();
        let typo = score(&words("lihgt"), &doc("light")).unwrap();
        assert!(exact > prefix && prefix > typo, "{exact} {prefix} {typo}");
    }

    #[test]
    fn label_beats_also_beats_section_beats_key() {
        let w = words("night");
        let label = score(&w, &doc("night")).unwrap();
        let also = score(
            &w,
            &Doc {
                also: &["night"],
                ..doc("x")
            },
        )
        .unwrap();
        let section = score(
            &w,
            &Doc {
                section: ["night", ""],
                ..doc("x")
            },
        )
        .unwrap();
        let key = score(
            &w,
            &Doc {
                key: "NIGHT",
                ..doc("x")
            },
        )
        .unwrap();
        assert!(label > also && also > section && section > key);
    }

    #[test]
    fn results_stop_at_the_cap() {
        let many = (0..CAP + 5).map(|_| (Group::Settings, ()));
        assert_eq!(rank(&words("a"), many, |_| doc("a")).len(), CAP);
    }

    #[test]
    fn groups_come_in_order_settings_tasks_running() {
        let c = [
            (Group::Running, "a"),
            (Group::Tasks, "a"),
            (Group::Settings, "a b"),
        ];
        let groups: Vec<Group> = rank(&words("a"), c, |l| doc(l))
            .iter()
            .map(|f| f.group)
            .collect();
        assert_eq!(groups, [Group::Settings, Group::Tasks, Group::Running]);
    }

    #[test]
    fn an_empty_query_finds_nothing() {
        assert!(top("  ").is_empty());
    }

    #[test]
    fn no_config_key_is_in_two_tables() {
        let mut keys: Vec<&str> = settings().map(|e| e.key).collect();
        keys.sort_unstable();
        let twice: Vec<&&str> = keys
            .windows(2)
            .filter(|w| w[0] == w[1])
            .map(|w| &w[0])
            .collect();
        assert!(twice.is_empty(), "{twice:?}");
    }
}
