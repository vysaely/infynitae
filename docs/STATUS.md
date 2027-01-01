# Status

Infynitae is a daily-driver Wayland compositor and desktop for Arch Linux.

## What works

- **Spatial canvas (`crates/infynitae-core`):** Endless canvas, per-screen camera (pan, zoom, fit, overview), clusters, window slots (`Super+1..9` with drag-to-reorder), fullscreen you can pan out of, and `Super+Tab` window cycling. Core is a pure state machine (`#![forbid(unsafe_code)]`, no Wayland, no I/O).
- **Desktop & native apps (`live/`):**
  - Edge (`live/edge-apps`): launcher, window switcher, control menu, notifications, clock, clipboard, media, and desktop widgets.
  - Native Rust apps: `infynitae-files` (file manager + FileChooser portal), `infynitae-tasks` (task manager, also hosts the Settings GUI via `--settings`), `infynitae-shot` (screenshots), `infynitae-calc` (calculator), `infynitae-health` (system health & event log), `infynitae-keyring` (Secret Service keyring), `infynitae-ctl` (IPC CLI).
  - Shell & C helpers: `infynitae-settings` (`live/settings.sh`), lock screen & greeter (`infynitae-lock`), wallpaper, portal (`infynitae-portal`), polkit agent, screen recorder / replay buffer, bus watcher, X11 tray bridge (`infynitae-xembed-tray`), and Xresources helper.
- **Display & gaming:** DRM/KMS, VRR, tearing (`TEARING="true"`), direct scanout, XWayland via `xwayland-satellite` (`XWAYLAND=false` to disable), idle screen-off and auto-lock, idle-inhibit (Wayland + D-Bus).
- **Screen sharing & privacy:** Per-app portal prompt (`SCREENSHARE_ASK="app"`), private windows (`PRIVACY_APPS`, `PRIVACY_TITLES`, `Super+Shift+P`), lock-screen redaction, and `CAPTURE_INDICATOR="edge"` (or `"dot"`).
- **App permissions ([SECURITY.md](SECURITY.md)):** Sandboxed apps (Flatpak via `security-context-v1`) are denied privileged protocols unless listed in `ALLOW_*`.
- **Login screen:** Optional `greetd` greeter mode (`sudo infynitae-login-screen on`), unlocking the keyring with the login password.
- **Drives & recovery:** USB automount (`infynitae-automount`, [DRIVES.md](DRIVES.md)), btrfs disk guard (`infynitae-disk-guard`), and rollback ([RECOVERY.md](RECOVERY.md)).
- **Protocols:** `wlr-output-management`, `wlr-gamma-control`, `wlr-output-power-management`, `ext-idle-notify`, `wlr-foreign-toplevel-management`, `wlr-layer-shell`, `ext-session-lock`, `keyboard-shortcuts-inhibit`, `cursor-shape`, `input-method`, and `text-input`.
- **Tests & CI:** Headless Wayland integration suite (`crates/infynitae-backend-headless`), mutation-based test efficacy (`tools/verify-test-efficacy`), architecture & theme-colour checks, and C helper tests.

## Shipped defaults (`config/config`)

- `FOCUS_FOLLOWS_MOUSE="strict"`, `FOCUS_ON_OPEN="user"`, `PAN_MODE="free"`
- `TEARING="true"`, `THEME_FROM_WALLPAPER="accent"`, `CARD_OPACITY="100"`
- `SESSION_RESTORE="false"`, `EDGE_POSITION="bottom"`, `ICON_THEME="auto"`
- `TOUCHPAD_TAP="true"`, `TOUCHPAD_GESTURES="true"`, `SQUARE_CORNERS` unset (defaults to `true`)

## Missing / Known limits

- HDR, accessibility / screen readers, multi-GPU, and packaging outside Arch Linux.
- Output management tools cannot disable an output directly (use `wlopm`).
- `ext-session-lock-v1` allows another lock client to take over if the active lock client dies; the session stays locked until unlocked.
- With tty1 autologin and `START_LOCKED`, a broken lock screen ends the session (fail-closed).
