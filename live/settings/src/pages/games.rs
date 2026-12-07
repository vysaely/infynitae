use crate::{After, Control, Setting};

const ON_OFF: Control = Control::Switch {
    on: "true",
    off: "false",
};

pub const TABLE: &[Setting] = &[
    Setting {
        key: "GAME_MODE",
        name: "Game mode",
        says: "Full CPU speed while a game is fullscreen",
        control: ON_OFF,
        after: After::Save,
        more: false,
        needs: &["gamemoded"],
        also: &["gamemode"],
    },
    Setting {
        key: "TEARING",
        name: "Tearing in fullscreen",
        says: "Each frame at once, with a tear line",
        control: Control::Pick(&[
            ("always", "Always"),
            ("true", "When the game asks"),
            ("false", "Never"),
        ]),
        after: After::Save,
        more: false,
        needs: &[],
        also: &["vsync", "screen tearing"],
    },
    Setting {
        key: "BACKGROUND_PRIORITY",
        name: "Lower priority for apps out of sight",
        says: "After 15 s with no window seen",
        control: ON_OFF,
        after: After::Save,
        more: true,
        needs: &[],
        also: &[],
    },
];
