//! The System window's pages, and one table module per Settings page.

pub mod advanced;
pub mod apps;
pub mod display;
pub mod games;
pub mod input;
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

    /// Other words people use for a Tasks page; the Settings pages' rows carry their own.
    pub fn also(self) -> &'static [&'static str] {
        match self {
            Page::Processes => &["task manager", "apps", "end task", "kill", "programs"],
            Page::Performance => &["cpu", "memory", "ram", "gpu", "disk", "network", "usage"],
            Page::Startup => &["autostart", "login items"],
            Page::Services => &["systemd", "units", "daemons"],
            Page::History => &["app usage", "cpu time", "gpu time"],
            _ => &[],
        }
    }
}
