//! The System window's pages, one table module per Settings page, and their rows as one list.

use crate::{After, Control, FoundSetting, HideRule, LookControl};

pub mod about;
pub mod advanced;
pub mod apps;
pub mod display;
pub mod games;
pub mod input;
pub mod keys;
pub mod lock;
pub mod look;
pub mod privacy;
pub mod recording;
pub mod windows;

/// A page of the System window, in sidebar order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Processes,
    Performance,
    Startup,
    Services,
    History,
    Display,
    Appearance,
    Windows,
    Input,
    Shortcuts,
    Apps,
    Games,
    Recording,
    Lock,
    Privacy,
    Advanced,
    About,
}

impl Page {
    pub const ALL: [Page; 17] = [
        Page::Processes,
        Page::Performance,
        Page::Startup,
        Page::Services,
        Page::History,
        Page::Display,
        Page::Appearance,
        Page::Windows,
        Page::Input,
        Page::Shortcuts,
        Page::Apps,
        Page::Games,
        Page::Recording,
        Page::Lock,
        Page::Privacy,
        Page::Advanced,
        Page::About,
    ];

    /// The name `--page` takes; Settings pages keep their edge card's id where there was one.
    pub fn id(self) -> &'static str {
        match self {
            Page::Processes => "processes",
            Page::Performance => "performance",
            Page::Startup => "startup",
            Page::Services => "services",
            Page::History => "history",
            Page::Display => "display",
            Page::Appearance => "appearance",
            Page::Windows => "windows",
            Page::Input => "input",
            Page::Shortcuts => "keys",
            Page::Apps => "defaults",
            Page::Games => "games",
            Page::Recording => "recording",
            Page::Lock => "lock",
            Page::Privacy => "privacy",
            Page::Advanced => "advanced",
            Page::About => "about",
        }
    }

    pub fn from_id(id: &str) -> Option<Page> {
        Page::ALL.into_iter().find(|p| p.id() == id)
    }

    pub fn title(self) -> &'static str {
        match self {
            Page::Processes => "Processes",
            Page::Performance => "Performance",
            Page::Startup => "Startup",
            Page::Services => "Services",
            Page::History => "History",
            Page::Display => "Display",
            Page::Appearance => "Appearance",
            Page::Windows => "Windows",
            Page::Input => "Keyboard and mouse",
            Page::Shortcuts => "Shortcuts",
            Page::Apps => "Default apps",
            Page::Games => "Games",
            Page::Recording => "Recording",
            Page::Lock => "Lock and sleep",
            Page::Privacy => "Privacy",
            Page::Advanced => "Advanced",
            Page::About => "About and updates",
        }
    }

    /// A Tasks page (the task manager's tabs), not a Settings page.
    pub fn is_task(self) -> bool {
        matches!(
            self,
            Page::Processes | Page::Performance | Page::Startup | Page::Services | Page::History
        )
    }

    /// Other words people use for a Tasks page or About; the other pages' rows carry their own.
    pub fn also(self) -> &'static [&'static str] {
        match self {
            Page::Processes => &["task manager", "apps", "end task", "kill", "programs"],
            Page::Performance => &["cpu", "memory", "ram", "gpu", "disk", "network", "usage"],
            Page::Startup => &["autostart", "login items"],
            Page::Services => &["systemd", "units", "daemons"],
            Page::History => &["app usage", "cpu time", "gpu time"],
            Page::About => &[
                "this pc",
                "version",
                "kernel",
                "system information",
                "export settings",
                "import settings",
                "backup",
            ],
            _ => &[],
        }
    }
}

/// How a row is changed: its table's own kind of control.
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Set(Control),
    Look(LookControl),
    /// an installed app with the setting's desktop categories
    App(&'static FoundSetting),
}

/// One setting row of a Settings page, whichever table it comes from.
#[derive(Clone, Copy, Debug)]
pub struct Row {
    pub page: Page,
    /// the heading the row sits under on its page; "" for none
    pub heading: &'static str,
    pub key: &'static str,
    pub name: &'static str,
    pub says: &'static str,
    pub kind: Kind,
    pub after: After,
    pub more: bool,
    pub needs: &'static [&'static str],
    pub hide: HideRule,
    pub also: &'static [&'static str],
}

impl Row {
    /// (value, word) of a pick; none for other controls.
    pub fn choices(&self) -> &'static [(&'static str, &'static str)] {
        match self.kind {
            Kind::Set(Control::Pick(c)) | Kind::Look(LookControl::Pick(c)) => c,
            _ => &[],
        }
    }
}

fn set(page: Page, s: &crate::Setting) -> Row {
    Row {
        page,
        heading: "",
        key: s.key,
        name: s.name,
        says: s.says,
        kind: Kind::Set(s.control),
        after: s.after,
        more: s.more,
        needs: s.needs,
        hide: HideRule::None,
        also: s.also,
    }
}

fn look(heading: &'static str, r: &crate::LookRow) -> Row {
    Row {
        page: Page::Appearance,
        heading,
        key: r.key,
        name: r.name,
        says: r.says,
        kind: Kind::Look(r.control),
        after: r.after,
        more: r.more,
        needs: &[],
        hide: r.hide,
        also: r.also,
    }
}

fn app(f: &'static FoundSetting) -> Row {
    Row {
        page: Page::Apps,
        heading: "",
        key: f.key,
        name: f.name,
        says: f.says,
        kind: Kind::App(f),
        after: f.after,
        more: false,
        needs: &[],
        hide: HideRule::None,
        also: f.also,
    }
}

/// Every setting row of every table, in page order.
pub fn rows() -> impl Iterator<Item = Row> {
    let tables: [(Page, &'static [crate::Setting]); 10] = [
        (Page::Display, display::TABLE),
        (Page::Windows, windows::TABLE),
        (Page::Input, input::TABLE),
        (Page::Apps, apps::TABLE),
        (Page::Games, games::TABLE),
        (Page::Recording, recording::TABLE),
        (Page::Lock, lock::TABLE),
        (Page::Privacy, privacy::TABLE),
        (Page::Advanced, advanced::TABLE),
        (Page::About, about::TABLE),
    ];
    let looks: [(&'static str, &'static [crate::LookRow]); 3] = [
        ("", look::TABLE_APPEARANCE),
        ("Wallpaper", look::TABLE_WALLPAPER),
        ("Fonts, icons, cursor", look::TABLE_FONTS),
    ];
    let sets = tables
        .into_iter()
        .flat_map(|(page, t)| t.iter().map(move |s| set(page, s)));
    let looks = looks
        .into_iter()
        .flat_map(|(h, t)| t.iter().map(move |r| look(h, r)));
    let apps = apps::FOUND.iter().map(app);
    let shortcuts = keys::TABLES.into_iter().flat_map(|(h, t)| {
        t.iter().map(move |s| Row {
            heading: h,
            ..set(Page::Shortcuts, s)
        })
    });
    let mut all: Vec<Row> = sets.chain(looks).chain(apps).chain(shortcuts).collect();
    all.sort_by_key(|r| Page::ALL.iter().position(|p| *p == r.page));
    all.into_iter()
}

/// The rows of one page.
pub fn rows_of(page: Page) -> impl Iterator<Item = Row> {
    rows().filter(move |r| r.page == page)
}
