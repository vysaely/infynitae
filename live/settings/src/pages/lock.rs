use crate::{After, Control, Setting};

const ON_OFF: Control = Control::Switch {
    on: "true",
    off: "false",
};

pub const SCREENS_OFF: Setting = Setting {
    key: "SCREENS_OFF_MIN",
    name: "Screens off after",
    says: "",
    control: Control::Pick(&[
        ("5", "5 minutes"),
        ("10", "10 minutes"),
        ("15", "15 minutes"),
        ("30", "30 minutes"),
        ("60", "60 minutes"),
        ("0", "Never"),
    ]),
    after: After::Save,
    more: false,
    needs: &[],
    also: &["screen timeout", "idle", "blank"],
};

pub const LOCK_WHEN_AWAY: Setting = Setting {
    key: "LOCK_WHEN_AWAY",
    name: "Lock when away",
    says: "When the screens go off or before sleep",
    control: ON_OFF,
    after: After::Reload("sleep-lock"),
    more: false,
    needs: &[],
    also: &[],
};

pub const BATTERY_LIMIT: Setting = Setting {
    key: "BATTERY_LIMIT",
    name: "Stop charging at",
    says: "Below full wears the battery more slowly",
    control: Control::Pick(&[("off", "Full"), ("80", "80 %"), ("90", "90 %")]),
    after: After::Reload("battery-limit"),
    more: false,
    needs: &[],
    also: &["charge limit"],
};

pub const START_LOCKED: Setting = Setting {
    key: "START_LOCKED",
    name: "Start at the lock screen",
    says: "",
    control: ON_OFF,
    after: After::Login,
    more: true,
    needs: &[],
    also: &[],
};

pub const SHUTDOWN_SCREEN: Setting = Setting {
    key: "SHUTDOWN_SCREEN",
    name: "Show \"Shutting down\"",
    says: "On reboot or power off",
    control: ON_OFF,
    after: After::Use,
    more: true,
    needs: &[],
    also: &[],
};

pub const TABLE: &[Setting] = &[
    SCREENS_OFF,
    LOCK_WHEN_AWAY,
    BATTERY_LIMIT,
    START_LOCKED,
    SHUTDOWN_SCREEN,
];

// `Setting::needs` checks PATH programs only, so `LockCard` swaps between the full table and this
// slice without `BATTERY_LIMIT` when sysfs has no `BAT*/charge_control_end_threshold`.
pub const TABLE_NO_BATTERY: &[Setting] =
    &[SCREENS_OFF, LOCK_WHEN_AWAY, START_LOCKED, SHUTDOWN_SCREEN];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_limit_triggers_reload() {
        assert_eq!(BATTERY_LIMIT.after, After::Reload("battery-limit"));
    }
}
