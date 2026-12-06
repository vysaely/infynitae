//! The cards, one file per provider (docs/EDGE_APPS.md section 2). A new provider adds its file here
//! and one line to `provider::providers()`.

pub mod apps;
pub mod calendar;
#[cfg(feature = "chat")]
pub mod chat;
pub mod clipboard;
pub mod files;
pub mod health;
pub mod monitor;
#[cfg(feature = "music")]
pub mod music;
pub mod notifications;
pub mod quick;
pub mod search;
pub mod session;
pub mod settings;
pub mod settings_about;
pub mod settings_advanced;
pub mod settings_all;
pub mod settings_apps;
pub mod settings_display;
pub mod settings_games;
pub mod settings_input;
pub mod settings_keys;
pub mod settings_lock;
pub mod settings_look;
pub mod settings_privacy;
pub mod settings_recording;
pub mod settings_rows;
pub mod settings_windows;
pub mod simple;
pub mod sound;
#[cfg(feature = "games")]
pub mod steam;
pub mod tray_menu;
pub mod windows;
