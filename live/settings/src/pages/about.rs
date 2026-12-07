use crate::{After, Control, Setting};

pub const TABLE: &[Setting] = &[Setting {
    key: "UPDATE_CHECK",
    name: "Check for updates automatically",
    says: "Every 6 hours",
    control: Control::Switch {
        on: "true",
        off: "false",
    },
    after: After::Use,
    more: false,
    needs: &[],
    also: &["upgrade", "pacman", "version"],
}];
