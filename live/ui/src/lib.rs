//! Shared UI foundation for Infynitae's native Wayland apps (`edge-apps`, `files`, `tasks`,
//! `shot-rs`): one theme/look loader, one Cairo/Pango drawing layer, shared controls, and
//! keyboard-layout-aware search.

pub mod clipboard;
pub mod controls;
pub mod draw;
pub mod icons;
pub mod look;
pub mod search;
pub mod surface;
