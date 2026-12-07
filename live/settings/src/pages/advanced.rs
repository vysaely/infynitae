use crate::{After, Control, Setting};

const ON_OFF: Control = Control::Switch {
    on: "true",
    off: "false",
};

const fn row(
    key: &'static str,
    name: &'static str,
    says: &'static str,
    control: Control,
) -> Setting {
    Setting {
        key,
        name,
        says,
        control,
        after: After::Save,
        more: false,
        needs: &[],
        also: &[],
    }
}

const fn used(key: &'static str, name: &'static str, says: &'static str) -> Setting {
    Setting {
        after: After::Use,
        ..row(key, name, says, Control::Text)
    }
}

pub const TABLE: &[Setting] = &[
    row(
        "CLIP_TO_GEOMETRY",
        "Clip windows to their edges",
        "Off: the margins apps keep for shadows can show as black blocks",
        ON_OFF,
    ),
    row(
        "WINE_TRANSPARENCY",
        "Transparent Wine and X11 windows",
        "No black boxes behind Wine, Proton and X11 layered windows",
        ON_OFF,
    ),
    row(
        "FORCE_TRANSPARENT_APPS",
        "More apps blended that way",
        "App ids or titles, with commas",
        Control::Text,
    ),
    row(
        "DIRECT_SCANOUT",
        "Games straight to the screen",
        "A fullscreen game's frames go to the screen directly",
        ON_OFF,
    ),
    row(
        "FIT_IS_FULLSCREEN",
        "A window filling the screen is fullscreen",
        "Shown directly when possible, and tearing applies",
        ON_OFF,
    ),
    row(
        "FRAME_GUARD",
        "Frame guard",
        "With Latency off: how late in a refresh a frame waits for the next",
        Control::Slide {
            min: 0.0,
            max: 100.0,
            step: 1.0,
            unit: " %",
        },
    ),
    row(
        "HARDWARE_CURSOR",
        "Cursor on the GPU's cursor layer",
        "Off: drawn into each frame",
        ON_OFF,
    ),
    row(
        "OVERLAY_PLANES",
        "Windows on overlay planes",
        "Experimental: on AMD it dropped frames while Electron apps drew",
        ON_OFF,
    ),
    row(
        "MAX_APP_SCALE",
        "Sharper when zoomed in",
        "",
        Control::Pick(&[("1", "Never"), ("2", "2x"), ("3", "3x")]),
    ),
    row(
        "ZOOM_SHARPEN",
        "When apps redraw sharper",
        "",
        Control::Pick(&[("after", "After the zoom stops"), ("live", "While zooming")]),
    ),
    used(
        "SCREENSHOT_CMD",
        "Screenshot command",
        "Super+Shift+S; empty: the built-in one",
    ),
    used(
        "SCREEN_LOCKER",
        "Lock screen command",
        "Super+Shift+L; auto: infynitae-lock",
    ),
    used(
        "UPDATE_SIGNING_KEY",
        "Update signing key",
        "infynitae-update takes only versions signed by it",
    ),
];
