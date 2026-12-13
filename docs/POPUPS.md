# Infynitae pop-ups, notifications, dialogs and context menus

Every surface that shows a message, prompt, choice, menu, tooltip or status overlay to the user
reads the resolved theme in `~/.cache/infynitae/look` (`LOOK_*` tokens written by
`live/settings.sh` from `infynitae-edge-apps --print-theme`). No surface hard-codes colours,
fonts or corner radii outside the allowlisted theme modules (`tools/theme-colours-allow.txt`).

Before and after 1280x800 VM screenshots live in `docs/reviews/2026-12-06-popups/` (`before-<name>.png`
and `after-<name>.png` for all 13 scenarios: `ask`, `desktop-rclick`, `files-menu`, `gtk-dialog`,
`light-gtk`, `notification`, `open-with`, `osd`, `panel`, `polkit`, `portal-picker`, `tasks-rclick`,
`window-menu`).

## Style by kind

All seven kinds share one theme card (`LOOK_CARD` with `LOOK_CARD_AA` opacity, 1 px border of
`LOOK_EDGE` at `LOOK_EDGE_AA`, radius `LOOK_CORNERS`, font `LOOK_FONT`) and one set of interaction
rules.

| Kind | Card, radius, padding | Typography & tokens | Buttons & rows | Keys | Placement |
| --- | --- | --- | --- | --- | --- |
| **Notification** | `340 px` wide, `LOOK_CARD` (`LOOK_CARD_AA`), `1 px` `LOOK_EDGE`, `LOOK_CORNERS`, `16 px` vert / `18 px` horiz pad. | `LOOK_FONT`: app `11 px` `LOOK_MUTED`, title `13 px` bold `LOOK_TEXT`, body `12 px` `LOOK_MUTED`. Critical urgency draws a `3 px` left bar in `LOOK_ALERT` (not `LOOK_ACCENT`). XML markup entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`) and basic tags are decoded to plain text. | Optional action buttons: `28 px` tall, `LOOK_SMALL_RADIUS`, `LOOK_TRACK` fill (`8%` text hover); dismiss on click. | Click card to invoke default action or dismiss. | Top-right stack (`24 px` margin, `10 px` gap), `layer=top`. Transient status toasts set `transient=1` so they do not fill history. |
| **Dialog** (input / password / choice) | `380–460 px` wide, `LOOK_CARD` (`LOOK_CARD_AA`), `1 px` `LOOK_EDGE`, `LOOK_CORNERS`, `18 px` vert / `20 px` horiz pad (or `16 px` / `18 px` in GTK3 polkit). Optional dimmed backdrop in modal windows. | Title `15 px` bold `LOOK_TEXT`; body/detail `12–13 px` `LOOK_MUTED`; error text `12 px` `LOOK_ALERT`; field `LOOK_TRACK` fill with `LOOK_SMALL_RADIUS` and `LOOK_ACCENT` focus border. | Primary action: `LOOK_ACCENT` at `16%` (`22%` hover) with `LOOK_ACCENT_TEXT`, or solid `LOOK_ACCENT` with `LOOK_ON_ACCENT` inside app windows; secondary `Cancel`: `LOOK_TRACK` fill, `LOOK_TEXT`, no heavy outline. Danger action: `LOOK_ALERT` fill with readable contrast text. | `Enter` confirms, `Esc` cancels, `Tab` moves focus. Choice lists also accept `Up`/`Down`, `Home`/`End`, `Space`, and first-letter jump. | Centred on the active output (`layer=overlay` for compositor prompts, centred floating surface for dialogs). |
| **Confirm** (consent / destructive check) | Same card as Dialog (`360–420 px` wide). Safe/deny option comes first in list prompts or Cancel is focused by default on destructive checks. | Title names the action or requesting app plainly; body states what happens; no raw internal IDs when a plain label exists. | Plain 1–2 word labels (`Cancel`, `Allow`, `Deny`, `Delete`, `Format`). Destructive action uses `LOOK_ALERT`. | `Enter` activates focused choice, `Esc` cancels/denies, `Up`/`Down` and first-letter jump in choice lists. | Centred on active output (edge `ask` card) or centred modal over parent window (Files/Tasks). |
| **Error** | Plain `notify-send -a Infynitae` notification for background/launcher/helper failures (`-u critical` for crashes or data risk), or inline `LOOK_ALERT` notice inside an open app window. | Plain text stating **what failed** and **what to do**; never silent and never terminal-only when triggered from a shortcut or GUI. | Same as Notification or Dialog. | Same as Notification or Dialog. | Top-right notification stack, or inline under the failing control inside an open app. |
| **Menu** (context & dropdown) | `180–280 px` wide (fits longest label), `LOOK_CARD` (`LOOK_CARD_AA`), `1 px` `LOOK_EDGE`, `LOOK_CORNERS`, `6 px` inner padding (`live/edge-apps/src/menu.rs`). | `LOOK_FONT` `13 px` `LOOK_TEXT`; disabled items `LOOK_MUTED`; destructive items (`Close`, `Delete`, `Kill`) `LOOK_ALERT`. | `32 px` row height, `LOOK_SMALL_RADIUS`, `8%` text hover / keyboard focus highlight. `9 px` separator rows (`1 px` `LOOK_EDGE` centred vertically). Checkmarks and submenu chevrons align cleanly without shifting text. | `Up`/`Down`, `Home`/`End`, `Tab`, `Right`/`Left` for submenus, first-letter jump, `Enter`/`Space` activate, `Esc` closes. Clicking outside or losing focus dismisses. | Anchored at pointer (or active row for `Menu`/`Shift+F10`), flipped/clamped inside the active output (`4 px` edge margin). |
| **Tooltip** | Compact single-line pill, `LOOK_CARD`, `1 px` `LOOK_EDGE`, `LOOK_SMALL_RADIUS`, `6 px` vert / `10 px` horiz pad. | `LOOK_FONT` `12 px` `LOOK_TEXT`. Short plain label naming the icon control (no decorative symbols). | Non-interactive (pointer passes through). | Appears after brief hover (`~450 ms`), hides on pointer leave, click, or keypress. | Below (or above near bottom edge) the hovered control, clamped to window bounds. |
| **OSD** (volume / brightness / mic) | `240 px` wide (`200–260 px`), `LOOK_CARD` (`LOOK_CARD_AA`), `1 px` `LOOK_EDGE`, `LOOK_CORNERS`, `12 px` vert / `16 px` horiz pad. | Label `13 px` bold `LOOK_TEXT`, value `12 px` `LOOK_MUTED`. `4 px` progress track (`LOOK_TRACK`) with `LOOK_ACCENT` fill (muted state uses `LOOK_MUTED`). | Non-interactive, synchronous replacement via `x-canonical-private-synchronous` (`volume`, `brightness`, `mic`). | Dismisses automatically (`1.2–1.5 s`), never enters Notification History. | Bottom-centre of active output, `48 px` above bottom edge. |

## Inventory

Baseline gaps were measured on `origin/main` (`fedd46e`); the final column shows the verified state
after unification.

### Notifications & OSD

| What | Where in code | Final state (and what changed from baseline) | Unified? |
| --- | --- | --- | --- |
| Built-in notification server & cards | `live/edge-apps/src/notify.rs`, `notify_server.rs` | Theme card top-right; critical bar now uses `LOOK_ALERT` (was `LOOK_ACCENT`); XML entities (`&amp;`, `&lt;`, etc.) and basic tags decode to plain text. | Yes |
| Fallback notification daemon (`mako`) | `live/settings.sh` (section 3b) | `width=340`, `layer=top`, dropped `ignore-timeout=1` so OSD and critical timeouts work, added `[urgency=high]` alert border. | Yes |
| Volume / brightness / mic OSD | `live/edge-apps/src/notify.rs`, `live/launch.sh` | Bottom-centre pill via synchronous hint; `amixer` fallback now emits volume OSD; `sync == "mic"` recognised. | Yes |
| Toggle toasts (night light, DND, idle, privacy, recorder, clipboard) | `live/launch.sh`, `live/record/infynitae-recorder` | All set `-a Infynitae` and `-h int:transient:1` so status toasts do not clutter Notification History; duplicate clipboard toast removed. | Yes |
| Drive automount / format / disk guard / update / config-check notices | `live/infynitae-automount`, `live/infynitae-format-drive`, `live/infynitae-disk-guard`, `live/infynitae-update-check`, `live/config-check` | Plain text with `notify-send -a Infynitae`; decoded cleanly in Edge without raw `&amp;`/`&lt;`. | Yes |

### Dialogs, prompts & script errors

| What | Where in code | Final state (and what changed from baseline) | Unified? |
| --- | --- | --- | --- |
| Edge `ask` (choice, text, secret) | `live/edge-apps/src/ask.rs` | Centred theme card; scrollable up to 64 items (`159` bytes each); `--text`/`--secret` shows Cancel and Confirm buttons; first-letter jump and `Space` confirm; right-click text menu on input field. | Yes |
| Open-with picker | `live/infynitae-open-with` | Uses `infynitae-edge ask` when Edge is running and the list fits `ask` limits (≤64 items, ≤159 bytes, no control chars); falls back to themed `fuzzel`. | Yes |
| Quick control menu (fallback when Edge off) | `live/control-menu` | Uses `infynitae-edge ask` when Edge is running and list fits, else themed `fuzzel`; plain labels without `" · "` meta strings; passes Wi-Fi password via `nmcli` config rather than argv; volume changes send synchronous OSD hint. | Yes |
| Screen share source chooser | `live/screenshare-chooser` | Uses `infynitae-edge ask` when list fits (≤64 items), falls back to themed `fuzzel` for longer lists. | Yes |
| Screen share & remote desktop permission prompts | `live/remote/screenshare-ask`, `live/remote/remote-desktop-ask` | Uses `infynitae-edge ask` with Deny first; fails closed with a plain notice when Edge is absent. | Yes |
| Polkit password prompt | `live/polkit/infynitae-polkit.c` | GTK3 window themed from `~/.cache/infynitae/look` (`LOOK_CARD_AA`, `LOOK_TRACK`, `LOOK_ALERT`); centred on screen; raw `action_id` moved to tooltip; duplicate `"Password:"` removed. | Yes |
| Portal file picker & dropdowns | `live/files/src/{portal/mode.rs,ui.rs,wayland.rs}`, `live/portal/file-chooser.c` | `infynitae-portal` resolves `WAYLAND_DISPLAY` before spawning `infynitae-files`; Filter/Choice dropdowns use `32 px` rows, `6 px` pad, `LOOK_CORNERS`, `SIZE_BODY`, edge clamping, keyboard nav, and focus-loss/scroll dismiss; right-click context menus added for rows, background, and text fields. | Yes |
| Keyring prompts (`gnome-keyring` / `gcr`) | Third-party (`gcr-prompter` GTK3/4) | Draws own GTK window; follows `~/.config/gtk-{3,4}.0/gtk.css` with `DCONF_PROFILE` set before first-login `settings.sh apply`. | Third-party (GTK themed) |
| `fuzzel` picker fallback | `live/settings.sh` (section 3b) | Uses `LOOK_ACCENT_TEXT`, `layer=top`, `horizontal-pad=20`, `vertical-pad=16`, matching `ask` card spacing and colours. | Yes |
| Silent / terminal-only GUI errors | `live/launch.sh`, `live/infynitae-supervise`, `live/record/infynitae-recorder`, `live/windows-run`, `live/xdg-open` | Failures emit plain `notify-send -a Infynitae` messages stating what failed and what to do; `launch.sh reload` follows `reload_settings` exit status; `infynitae-supervise` notifies on crash backoff exit. | Yes |
| Files in-app dialogs (Rename, Properties, Delete confirm, Format) | `live/files/src/manager/ui.rs`, `live/files/src/ui.rs` | Theme modal cards; `ButtonStyle::Danger` picks readable contrast text on `LOOK_ALERT`; Properties draws dimmed backdrop. | Yes |
| Tasks inline dialogs & notices | `live/tasks/src/ui.rs` | Theme cards; failed services use `LOOK_ALERT`; nav and row pills use `LOOK_SMALL_RADIUS`. | Yes |
| Shot-rs toolbar, size badge & hints | `live/shot-rs/src/{look.rs,draw.rs,edit.rs}` | Reads full `LOOK_*` tokens; markup toolbar draws `1 px` `LOOK_EDGE` border and hover fill; active tool uses `LOOK_ACCENT_TEXT`; hints use `LOOK_MUTED`. | Yes |
| Lock screen & greeter messages / OSK | `live/lock/infynitae-lock.c`, `live/greeter/infynitae-login-screen` | Reads full `~/.cache/infynitae/look` (`LOOK_ALERT` on auth failure, `LOOK_ACCENT_TEXT` on Caps Lock); touch OSK keys draw with `small_corners`. | Yes |

### Context menus & tooltips

| What | Where in code | Final state (and what changed from baseline) | Unified? |
| --- | --- | --- | --- |
| Window menu (`Super+M` / client `show_window_menu`) | `live/edge-apps/src/{menu.rs,shell.rs,shell/pointer.rs,shell/drawing.rs,shell/keys.rs,wayland/surfaces.rs}`, `crates/infynitae-core/src/protocol/toplevels.rs` | Full-screen Wayland input region while open (clicks outside dismiss; hover and clicks work); per-output `menu_output` tracking; real `9 px` separator before `LOOK_ALERT` `Close`; `Space`/`Enter` and first-letter activation. | Yes |
| Compositor popup pointer grab cleanup | `crates/infynitae-wayland/src/pointer.rs` | `end_keyboard_grabs_for_focus` clears both keyboard and popup pointer grabs. | Yes |
| Tray menu (`MenuCard`) | `live/edge-apps/src/cards/{tray_menu.rs,apps.rs}` | `ItemIsMenu` left-click and right-click open dbusmenu or fall back to `StatusNotifierItem.ContextMenu`; recursive `AboutToShow` (depth 4) and submenu chevrons/navigation; typing navigates menu instead of hidden search query; disabled checked items keep alignment. | Yes |
| Panel window-list right-click | `live/edge-apps/src/cards/windows.rs`, `live/edge-apps/src/wayland.rs` | Right-clicking a window row opens the unified window menu (`Focus`, `Minimize`, `Maximize`, `Fullscreen`, separator, `Close`) dispatched over `zwlr_foreign_toplevel_handle_v1`. | Yes |
| "Edit panel" menu | Removed in PR #257 (`96ae80c`) | Removed with the old card-grid editor; stale doc comment in `live/edge-apps/src/menu.rs` cleaned up. | Removed |
| Desktop / empty-canvas right-click | `crates/infynitae-core`, `crates/infynitae-ipc/src/server.rs`, `live/edge-apps` | Plain right-click on empty canvas emits `desktop_menu` immediately (bypassing 8 ms refresh batching) and opens the unified desktop menu (`Open terminal`, `Open files`, `Screenshot`, `Control panel`, `Shortcuts`, `Settings`, `Lock screen`). | Yes |
| Files manager context menu | `live/files/src/manager/{ui.rs,state.rs,wayland.rs,dnd.rs}` | `ContextBackdrop` and `ContextMenuBg` block bleed-through on padding and disabled rows; `9 px` group separators; multi-select `Open` opens all selected items; hover+`Enter`/`Space`, `Menu`/`Shift+F10` anchored on active row or focused field, focus-loss/scroll/middle-click dismiss, `Ctrl+V` blocked while open. | Yes |
| Portal file picker context menu | `live/files/src/{portal/mode.rs,ui.rs,wayland.rs}` | Right-click and `Menu`/`Shift+F10` open unified menus on rows (`Open folder`/`Open`, `Copy path`, separator, `New folder`, `Show hidden files`), empty background, and text fields. | Yes |
| Tasks process context menu | `live/tasks/src/{actions.rs,state.rs,ui.rs,window.rs}` | Right-click on app groups, child processes, and Details rows opens unified menu with `9 px` separator and `LOOK_ALERT` `Kill`; disables `End`/`Kill` on protected session and foreign-user groups (`Open folder` disabled on foreign groups). | Yes |
| Text-field context menus (own apps) | `edge-apps` (`apps.rs`, `ask.rs`), `files` (path/search/inline), `tasks` (search/settings) | Unified Cut/Copy/Paste/Select all (or Copy/Paste/Clear in Tasks) context menu on right-click and `Menu`/`Shift+F10`; `apps.rs` no longer clears search on right-click. | Yes |
| Tooltips (own apps & GTK) | `live/files/src/ui.rs`, `live/settings.sh` | `TooltipTimer` (450 ms dwell, zero idle wakeups) and `draw_tooltip` pill wired to icon-only toolbar buttons in Files manager and portal picker; GTK3 `tooltip` uses `LOOK_SMALL_RADIUS` and `6px 10px` padding without deprecated `shade()`. | Yes |

## What was wrong with the Infynitae context menu

Direct inspection in the VM (`origin/main`, `fedd46e`) and source audit found six distinct failures:

1. **Window menu was unclickable on Wayland**: `OutputSurface::input_rects` (`live/edge-apps/src/wayland/surfaces.rs:175-206`) only gave full-screen input to `ask` and `shortcuts`, and only called `open_input_rect` when `shell.open.is_some()`. Because `open_window_menu` closes `shell.open`, the `window_menu` branch was unreachable. In the VM, clicking at `(100, 100)` left `windowmenu` open and passed clicks through to windows behind it, while `KeyboardInteractivity::Exclusive` trapped keyboard input until `Esc`.
2. **Stale hover and hit caches**: `Shell::pointer_motion_on` updated `self.pointer` without updating `self.pointers`, and `Shell::draw_on` updated `self.frame` without updating `self.frames`, so cached per-output state from the previous closed panel shadowed live hover and click targets.
3. **Multi-monitor and lifecycle gaps**: `WindowMenu` had no `OutputId`, `visible_output()` ignored it, `open_window_menu` did not clear `closing`/`shortcuts`/`ask_output`, and focus leave did not dismiss it.
4. **Tray menu broke keyboard input and submenus**: `cards/apps.rs` routed typed keys into the hidden search query while a tray menu was open (breaking first-letter jump, `Space`, and requiring `Esc` twice), ignored `ItemIsMenu` on left-click, never called `AboutToShow(submenu_id)`, and flattened submenus into disabled headers.
5. **Files context menu bled clicks through**: Missing container/backdrop hit rect meant clicking padding or disabled rows (like `Paste`) clicked file rows underneath; multi-select `Open` ignored the rest of the selection; scroll, middle-click and focus loss did not dismiss it; `Menu`/`Shift+F10` opened at fixed `(260, 140)`.
6. **Missing menus**: Right-clicking the empty desktop, panel window rows, Tasks rows, portal file picker rows, and every custom text field in Infynitae's own apps did nothing (and right-clicking Edge's search box silently erased the query). "Edit panel" was intentionally removed with the old card-grid editor in PR #257 (`96ae80c`).

## Out-of-the-box theming and defaults

To avoid manual setup after a fresh install:

- **Dconf profile ordering**: `live/env.sh` creates and exports `DCONF_PROFILE` *before* calling `live/settings.sh apply`, so GTK and `xdg-desktop-portal-gtk` read the settings written on first login.
- **First-login portal display and live look sync**: `infynitae-portal` resolves `WAYLAND_DISPLAY` before spawning `infynitae-files` or `infynitae-shot` (matching `screencast.c` and `remote-desktop.c`), `portal/settings.c` reads `LOOK_ACCENT` and light/dark scheme from `~/.cache/infynitae/look`, and `infynitae-portal.c` watches `~/.cache/infynitae/look` via `GFileMonitor` to emit `SettingChanged`.
- **Light and dark polarity**: `live/settings.sh` computes light-mode `app_canvas`, GTK 3/4, Qt 5/6 (`qt6ct`/`qt5ct`/`kdeglobals`), and terminal 16-colour ANSI palettes (`foot`, `kitty`, `alacritty`) according to surface luminance rather than mixing everything with `#000000` / `#0b0f14`.
- **Browsers, Electron, Steam, legacy X11**: Firefox `user.js` enables XDG desktop portals (`widget.use-xdg-desktop-portal.*`) and syncs newly created profiles even when `config` has not changed; Chromium/Brave/Chrome/Vivaldi/Electron/Code get managed `*-flags.conf` (`--ozone-platform-hint=auto`) when installed or configured; `STEAM_FORCE_DESKTOPUI_SCALING` follows `OUTPUT_SCALE`; `~/.Xresources` sets `Xcursor.*` and `Xft.dpi` for XWayland apps; session environment exports `QT_*`, `GTK_USE_PORTAL`, `GDK_DEBUG`, `MOZ_ENABLE_WAYLAND`, and `ELECTRON_OZONE_PLATFORM_HINT` to D-Bus/systemd.
- **Sound and default apps**: `live/packages.txt` includes `pipewire-alsa`; `install_default_apps` and first-login sync register `infynitae-files.desktop` for `inode/directory`, `xarchiver.desktop` for archives when present, and any installed browser, PDF viewer, image/media viewer, text editor and mail handler via `gio mime` without overwriting existing user choices.

### What cannot be unified or stays a personal choice

- **Third-party in-app dialogs and toolkits** (GTK/libadwaita, Qt, Electron, Firefox, Steam overlay): Infynitae cannot redraw their widgets directly; they are themed via GTK 3/4 CSS, `qt6ct`/`qt5ct`/`kdeglobals`, Firefox `userChrome.css`, portal settings, and Wayland flags. Steam's in-game overlay draws its own fixed-style Vulkan/OpenGL layer that ignores system themes.
- **Personal choices left to the user**: Choosing a specific web browser, mail client, media player or optional icon/Qt theme packages outside the minimal default build (`docs/DEFAULT_BUILD.md`).
