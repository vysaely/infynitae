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
pub mod simple;
pub mod sound;
#[cfg(feature = "games")]
pub mod steam;
pub mod tray_menu;
pub mod windows;
