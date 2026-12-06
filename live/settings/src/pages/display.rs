use crate::{After, Control, Setting};

/// Global ("All screens") settings shared with `ConfigData` and `config/config`.
// Pick choices are (value, word), as every settings table (settings_rows::Control::Pick):
// the settings search reads them so (docs/archive/AUDIT_CONFIG.md finding 4)
pub const TABLE: &[Setting] = &[
    Setting {
        name: "Variable refresh rate",
        says: "",
        key: "VRR_ENABLED",
        control: Control::Pick(&[("auto", "In fullscreen"), ("on", "On"), ("off", "Off")]),
        after: After::Save,
        more: false,
        needs: &[],
        also: &["freesync", "gsync", "vrr", "adaptive sync"],
    },
    Setting {
        name: "Night light warmth",
        says: "",
        key: "NIGHT_LIGHT_TEMP",
        control: Control::Slide {
            min: 3000.0,
            max: 6500.0,
            step: 100.0,
            unit: " K",
        },
        after: After::Save,
        more: false,
        needs: &[],
        also: &["blue light", "warm"],
    },
    Setting {
        name: "Order, left to right",
        says: "names with commas",
        key: "OUTPUT_ORDER",
        control: Control::Text,
        after: After::Save,
        more: true,
        needs: &[],
        also: &[],
    },
    Setting {
        name: "Zoomed windows",
        says: "",
        key: "SCALING_FILTER",
        control: Control::Pick(&[
            ("sharp", "Sharp"),
            ("smooth", "Smooth"),
            ("fsr", "FSR"),
            ("fsr-sharp", "FSR sharp"),
        ]),
        after: After::Save,
        more: true,
        needs: &[],
        also: &[],
    },
];
