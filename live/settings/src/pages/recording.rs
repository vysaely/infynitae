use crate::{After, Control, Setting};

const ON_OFF: Control = Control::Switch {
    on: "true",
    off: "false",
};

/// Config-backed settings for `settings/recording`.
/// The three folder-open buttons (`SCREENSHOT_DIR`, `CLIPS_DIR`, `RECORDINGS_DIR`) sit between
/// `FREEZE_SCREENSHOT` and the `More` rows (`RECORD_CODEC`, `REPLAY_BACKEND`).
pub const TABLE: &[Setting] = &[
    Setting {
        key: "REPLAY_BUFFER_MINUTES",
        name: "Replay keeps the last",
        says: "",
        control: Control::Pick(&[
            ("2", "2 minutes"),
            ("5", "5 minutes"),
            ("10", "10 minutes"),
            ("20", "20 minutes"),
            ("30", "30 minutes"),
        ]),
        after: After::Reload("recorder"),
        more: false,
        needs: &[],
        also: &[],
    },
    Setting {
        key: "RECORD_AUDIO",
        name: "Sound recorded",
        says: "",
        control: Control::Pick(&[
            ("desktop", "The PC"),
            ("mic", "The microphone"),
            ("both", "Both (mixed)"),
            ("separate", "PC and mic (separate tracks)"),
            ("tracks", "PC, mic and each app (separate tracks)"),
            ("none", "None"),
        ]),
        after: After::Reload("recorder"),
        more: false,
        needs: &[],
        also: &[],
    },
    Setting {
        key: "RECORD_FPS",
        name: "Frames per second",
        says: "",
        control: Control::Pick(&[("30", "30"), ("60", "60"), ("120", "120")]),
        after: After::Reload("recorder"),
        more: false,
        needs: &[],
        also: &["fps", "framerate"],
    },
    Setting {
        key: "FREEZE_SCREENSHOT",
        name: "Freeze the screen while picking a region",
        says: "",
        control: ON_OFF,
        after: After::Use,
        more: false,
        needs: &[],
        also: &[],
    },
    Setting {
        key: "RECORD_CODEC",
        name: "Format",
        says: "",
        control: Control::Pick(&[
            ("hevc", "HEVC"),
            ("av1", "AV1"),
            ("h264", "H.264"),
            ("auto", "Automatic"),
        ]),
        after: After::Reload("recorder"),
        more: true,
        needs: &[],
        also: &[],
    },
    Setting {
        key: "REPLAY_BACKEND",
        name: "Recorder",
        says: "",
        control: Control::Pick(&[
            ("auto", "Automatic"),
            ("gpu-screen-recorder", "gpu-screen-recorder"),
            ("infynitae", "Infynitae"),
        ]),
        after: After::Reload("recorder"),
        more: true,
        needs: &[],
        also: &[],
    },
    Setting {
        key: "REPLAY_STORAGE",
        name: "Replay kept in",
        says: "On disk: almost no memory, written to the clips folder's drive all the time",
        control: Control::Pick(&[("ram", "Memory"), ("disk", "The clips folder")]),
        after: After::Reload("recorder"),
        more: true,
        needs: &["gpu-screen-recorder"],
        also: &[],
    },
];

/// Buttons that open each output folder rather than editing a key in-card.
pub const FOLDERS: &[(&str, &str)] = &[
    ("Screenshots", "SCREENSHOT_DIR"),
    ("Clips", "CLIPS_DIR"),
    ("Recordings", "RECORDINGS_DIR"),
];
