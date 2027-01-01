# Decisions

Key architectural and UX decisions that govern Infynitae.

## Core principles

- **Pure state machine:** `crates/infynitae-core` has no Wayland, no I/O, and `#![forbid(unsafe_code)]`. Events go in, `Effect`s come out, and `crates/infynitae-wayland` applies them.
- **Zero wasted resources:** Nothing runs in the background unless needed; idle compositor CPU stays near 0%.
- **Modular:** Every desktop piece (edge, lock, wallpaper, portal, keyring, XWayland) can be disabled or swapped in `config/config`.
- **Updates never overwrite user settings:** `infynitae-update` updates binaries and scripts without touching `~/.config/infynitae/config`.
- **No slop ([NO_SLOP.md](NO_SLOP.md)):** All UI colours come from the system theme; no decorative filler or invented data.
- **No Python at runtime:** Runtime session helpers are Rust, C, or POSIX shell (Python is used only in build/CI/VM test tools).

## Windows, focus, and input

- **Strict hover focus by default (`FOCUS_FOLLOWS_MOUSE="strict"`):** Focus follows the pointer; empty canvas clears focus. A window chosen by keyboard keeps focus until the pointer moves.
- **Layer keyboard priority:** Active interactive layers (such as the Edge launcher) keep keyboard focus while hovering over windows or empty desktop, and release/close when clicking outside or pressing Escape.
- **User-initiated focus & teleport (`FOCUS_ON_OPEN="user"`, `TELEPORT_ON_OPEN="user"`):** Only windows opened by the user (or fullscreen games) steal focus and move the camera. Dialogs open over their parent.
- **No window pushes another:** Cluster placement puts new windows in the next free spot beside existing ones; an app's next window reuses the spot of one that just closed.
- **App-initiated move/resize/maximize/minimize:** Allowed only when backed by an active client-owned pointer press (move/resize) or for the focused window (maximize/minimize).
- **Direct scanout & low latency:** Clients receive DRM scanout format feedback, frames apply once GPU fences signal, and holding `Super` frees a game-captured pointer.
- **Shortcuts:** Left-hand defaults (`Super+Tab`, `Q`, `W`, `E`, `A`, `S`, `C`), `Super+F` maximizes, `Super+Shift+F` native fullscreen (with `FULLSCREEN_PAN`), `Super+Shift+Tab` overview, `Super+left/right` drag move/resize, `Super+Shift+C` close, `Super+Shift+Delete` force-close.

## Session, security, and IPC

- **Session owns its children:** Everything started by the session exits cleanly with it; apps must survive GPU OOM without killing the compositor.
- **Fail-closed lock screen:** With `START_LOCKED`, a broken lock screen ends the session; a dead lock client during a locked session is restarted while keeping the screen locked; input methods receive nothing while locked.
- **Privileged protocols ([SECURITY.md](SECURITY.md)):** Sandboxed apps (Flatpak via `security-context-v1`) are denied capture, clipboard control, virtual input, window lists, display control, layer-shell, and lock unless allowed in `ALLOW_*`.
- **Visible capture:** Screen sharing prompts once per app (`SCREENSHARE_ASK="app"`) and always shows an indicator (`CAPTURE_INDICATOR="edge"` or `"dot"`).
- **Shell IPC:** JSON lines over `$XDG_RUNTIME_DIR/infynitae/shell.sock`.
- **Vendored Smithay:** `vendor/smithay-0.7.0` carries eight documented patches (`patches/README.md`).
