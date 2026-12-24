//! The settings' rows as tables, shared by the edge's Settings cards (live/edge-apps) and the
//! System window (live/tasks): what each config key is called, how it is changed and what a change
//! needs after it, and the command that changes it (`config`). Drawing stays with each program.

pub mod config;
pub mod pages;
pub mod search;

/// How a setting is changed.
#[derive(Clone, Copy, Debug)]
pub enum Control {
    /// a switch: the values written when on and off
    Switch { on: &'static str, off: &'static str },
    /// (value, word): the word at the row's right, the list opening in place
    Pick(&'static [(&'static str, &'static str)]),
    /// a number on a slider, written when let go
    Slide {
        min: f64,
        max: f64,
        step: f64,
        unit: &'static str,
    },
    /// a line of text, asked with the edge's own question
    Text,
    /// a keyboard shortcut, taken from the next keys pressed: the chords bound when it is unset
    Chord(&'static [&'static str]),
}

/// What a change needs after `settings.sh set` (the key's tag in config/config).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    /// [save]: the compositor reads the file by itself
    Save,
    /// [use]: read where it is used
    Use,
    /// [restart]: at the compositor's next start
    Restart,
    /// [at login]: when the session starts (it does nothing while one runs)
    Login,
    /// [reload] of a helper: `infynitae-reload PART`
    Reload(&'static str),
}

#[derive(Clone, Copy, Debug)]
pub struct Setting {
    pub key: &'static str,
    pub name: &'static str,
    /// one plain line under the name (what it does); "" for none
    pub says: &'static str,
    pub control: Control,
    pub after: After,
    /// shown only under More (or at size M)
    pub more: bool,
    /// programs that must be on PATH for the row to show ("gamemoded")
    pub needs: &'static [&'static str],
    /// other words people use for it, found by the search ("dark mode" for "Dark or light")
    pub also: &'static [&'static str],
}

/// One "Automatic or an installed app with these desktop categories" setting.
#[derive(Clone, Copy, Debug)]
pub struct FoundSetting {
    pub key: &'static str,
    pub name: &'static str,
    pub says: &'static str,
    /// Desktop categories an app must all carry to appear in this row's list.
    pub categories: &'static [&'static str],
    /// Fallbacks checked in order on `PATH` to label `"Automatic (<cmd>)"`.
    pub auto_order: &'static [&'static str],
    pub after: After,
    /// other words people use for it, found by the search ("dark mode" for "Dark or light")
    pub also: &'static [&'static str],
}

#[derive(Clone, Copy, Debug)]
pub enum LookControl {
    Switch {
        on: &'static str,
        off: &'static str,
    },
    Pick(&'static [(&'static str, &'static str)]),
    Slide {
        min: f64,
        max: f64,
        step: f64,
        unit: &'static str,
    },
    Step {
        min: i64,
        max: i64,
    },
    Accent,
    Color,
    Found {
        source: &'static str,
        first: Option<(&'static str, &'static str)>,
        other_file: bool,
        file_name: bool,
    },
    Wallpapers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HideRule {
    None,
    WallpaperBin,
    PapirusIcons,
    FcList,
}

#[derive(Clone, Copy, Debug)]
pub struct LookRow {
    pub key: &'static str,
    pub name: &'static str,
    pub says: &'static str,
    pub control: LookControl,
    pub after: After,
    pub more: bool,
    pub hide: HideRule,
    /// other words people use for it, found by the search ("dark mode" for "Dark or light")
    pub also: &'static [&'static str],
}
