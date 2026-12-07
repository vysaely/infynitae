use crate::{After, Control, Setting};

const ON_OFF: Control = Control::Switch {
    on: "true",
    off: "false",
};

pub const TABLE: &[Setting] = &[
    Setting {
        key: "SCREENSHARE_ASK",
        name: "When an app shares the screen",
        says: "",
        control: Control::Pick(&[
            ("app", "Ask once per app"),
            ("true", "Always pick what to share"),
            ("false", "Never ask"),
        ]),
        after: After::Reload("screenshare"),
        more: false,
        needs: &[],
        also: &[],
    },
    Setting {
        key: "CAPTURE_INDICATOR",
        name: "Show that the screen is captured",
        says: "",
        control: Control::Pick(&[("edge", "In the edge"), ("dot", "A dot"), ("false", "No")]),
        after: After::Save,
        more: false,
        needs: &[],
        also: &[],
    },
    Setting {
        key: "CLIPBOARD_HISTORY",
        name: "Clipboard history",
        says: "Kept in memory until you log out",
        control: ON_OFF,
        after: After::Reload("clipboard"),
        more: false,
        needs: &[],
        also: &[],
    },
    Setting {
        key: "CLIPBOARD_PERSIST",
        name: "Keep the clipboard after an app closes",
        says: "",
        control: ON_OFF,
        after: After::Reload("clipboard"),
        more: true,
        needs: &[],
        also: &[],
    },
    Setting {
        key: "SCREENCOPY_CURSOR",
        name: "Cursor in captures",
        says: "",
        control: ON_OFF,
        after: After::Save,
        more: true,
        needs: &[],
        also: &[],
    },
    Setting {
        key: "REMOTE_DESKTOP",
        name: "Remote desktop",
        says: "",
        control: ON_OFF,
        after: After::Reload("portal"),
        more: true,
        needs: &[],
        also: &[],
    },
];
