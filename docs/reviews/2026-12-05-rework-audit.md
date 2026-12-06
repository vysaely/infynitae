# Rework audit, 2026-12-05

Step 1 of the rework: find and list. No code, setting or script was changed. The owner picks per
item in the table at the end (section 8). Line numbers are those of commit a64e830.

## 1. In plain words

- Of 144 settings, 137 have code that reads them and no fault found in whether they act at all. 3 are read and change nothing as shipped, 3 repeat
  another setting, and 1 was meant to be dropped and is still there (`SWITCH_LOOK`, which the
  Settings app still lists under "In the file").
- The installed config on this PC was compared by key name only: its 134 keys all exist in
  `config/config`. It sets `SWITCH_LOOK`. It does not set `BORDER_ACTIVE`, `CORNERS`,
  `IDLE_AUTO_LOCK`, `SLEEP_LOCK` or `AUTO_ROTATE_INVERT`/`AUTO_ROTATE_OUTPUT`.
- Several settings work in one place and are ignored in another, because the config is read by many
  separate pieces of code that disagree about it (sections 5 and 6).
- 17 tests that record known bugs were run on purpose and still fail.

## 2. Settings

"Works" means a reader was found and no reason was seen for the value to be ignored. This is from
reading code: the compositor's fields were spot-checked for a use, not every setting was followed to
its effect, and none was tried on a running desktop. A row noting B1 to B9 works only in part. A proof in code quotes is the cited line, cut at 60 characters. The last column is
a test whose source names the setting; it does not show that the test checks the setting's effect.

Short paths: `W` is `crates/infynitae-wayland/src/lib.rs`, `D` is `crates/infynitae-backend-drm/src`,
`B` is `crates/infynitae/src/main.rs`, `E` is `live/edge-apps/src`.

| Status | Count |
|---|---|
| works | 137 |
| read, no effect | 3 |
| duplicates another setting | 3 |
| dropped by a decision, still there | 1 |
| nobody reads it | 0 |

The 144 rows are the 134 active keys of `config/config`, 7 commented-out ones, and
`AUTO_ROTATE_INVERT`, `AUTO_ROTATE_OUTPUT` and `RECORD_NOTIFY`, which appear only in indented comments.
`ALLOW_*` readers are the list in `crates/infynitae-wayland/src/trust.rs`.

34 rows have "none" in the test column.

| Setting | What it claims to do | Read by | Status | Proof or note | A test naming it |
|---|---|---|---|---|---|
| XKB_DEFAULT_LAYOUT | Keyboard layout | W:2270, live/env.sh:101 | works | `let mut layout = std::env::var("XKB_DEFAULT_LAYOUT").unwrap_` | crates/infynitae-backend-headless/tests/t1_live_keymap.rs:52 |
| XKB_DEFAULT_OPTIONS | Keyboard options | W:2270, live/env.sh:113 | works | `let mut options = std::env::var("XKB_DEFAULT_OPTIONS").unwra` | crates/infynitae-backend-headless/tests/t1_live_keymap.rs:52 |
| KEYBOARD_REPEAT_DELAY | Milliseconds before a held key repeats | W:726, W:1649, live/env.sh:130 | works | `let mut repeat_delay = std::env::var("KEYBOARD_REPEAT_DELAY"` | crates/infynitae-backend-headless/tests/t1_keyboard.rs:578 |
| KEYBOARD_REPEAT_RATE | Repeats per second while a key is held | W:726, W:1657, live/env.sh:131 | works | `let mut repeat_rate = std::env::var("KEYBOARD_REPEAT_RATE")` | crates/infynitae-backend-headless/tests/t1_keyboard.rs:574 |
| MOUSE_ACCEL_PROFILE | Mouse acceleration | W:1582, D/input.rs:1013 | works | `"MOUSE_ACCEL_PROFILE" => {` | none |
| MOUSE_ACCEL_SPEED | Pointer speed | W:1585, D/input.rs:1033 | works | `"MOUSE_ACCEL_SPEED" => {` | none |
| TOUCHPAD_TAP | Tap the touchpad to click | W:1590, D/input.rs:1043 | works | `"TOUCHPAD_TAP" => {` | tools/test-config-defaults:68 |
| TOUCHPAD_NATURAL_SCROLL | Content follows the fingers when scrolling | W:1595, D/input.rs:1051 | works | `"TOUCHPAD_NATURAL_SCROLL" => {` | none |
| TOUCHPAD_GESTURES | Three-finger swipe pans the canvas, four-finger pinch zooms, four-finger swipe up opens ... | W:1335, W:1599 | works | `let mut touchpad_gestures = std::env::var("TOUCHPAD_GESTURES` | tools/test-config-defaults:72 |
| TOUCH_EDGE_SWIPE | Swiping in from a screen edge opens the panel on that side | W:1501 | works | `"TOUCH_EDGE_SWIPE" => {` | crates/infynitae-backend-headless/tests/t1_touch.rs:1150 |
| SUPER_FREES_CURSOR | Holding Super frees a cursor a game captured (Dota…) | W:1622 | works | `"SUPER_FREES_CURSOR" => {` | none |
| FOCUS_FOLLOWS_MOUSE | Which window gets the keyboard | W:1449 | works | `"FOCUS_FOLLOWS_MOUSE" => {` | tools/test-config-defaults:34 |
| FOCUS_ON_OPEN | Whether a new window takes the focus | W:1467 | works | `"FOCUS_ON_OPEN" => {` | W:3095 |
| TELEPORT_ON_OPEN | Whether the camera moves to a new window | W:1472 | works | `"TELEPORT_ON_OPEN" => {` | W:3096 |
| FOCUS_ON_ACTIVATE | An app asks to be focused | W:1609 | works | `"FOCUS_ON_ACTIVATE" => {` | none |
| FOCUS_CYCLE_NAVIGATE | Super+Tab also centres the camera on the window (always on a window asking for attention) | W:1463 | works | `"FOCUS_CYCLE_NAVIGATE" => {` | crates/infynitae-core/src/entry/keyboard.rs:565 |
| PLACEMENT_POLICY | Where a new window goes | W:1511 | works | `"PLACEMENT_POLICY" => match val.to_lowercase().as_str() {` | none |
| CLUSTER_SORT | Where a new window of an app opens; nothing moves the windows already open. Windows near ... | W:1504, live/config-check:74 | works | `"CLUSTER_SORT" => {` | tools/test-config-check:80 |
| KEEP_ON_TOP | Windows kept on top of the others from the moment they open, by title or app id, comma ... | W:1507, live/launch.sh:666 | works | `"KEEP_ON_TOP" => {` | crates/infynitae-backend-headless/tests/t1_keep_on_top.rs:149 |
| SUPER_ENTER_ACTION | Super+Enter | W:1477 | works | `"SUPER_ENTER_ACTION" => {` | none |
| FULLSCREEN_PAN | Super+Middle drag and Super+1…9 work out of fullscreen | W:1496 | works | `"FULLSCREEN_PAN" => {` | W:3094 |
| PAN_MODE | Super+Middle drag | W:1399 | works | `"PAN_MODE" => match val.to_lowercase().as_str() {` | tools/test-config-defaults:38 |
| ZOOM_FEEL | How camera zooms move (wheel, fit, overview, window slots, back) | W:1411 | works | `"ZOOM_FEEL" => {` | crates/infynitae-backend-headless/tests/t1_reload_defaults.rs:215 |
| BORDER_WIDTH | Window border in pixels | W:1542 | works | `"BORDER_WIDTH" => {`; B7 | tools/test-settings-export:170 |
| ACCENT | The accent colour: focused border, switches, selection, folders, apps | W:1567, E/config.rs:695, live/lock/infynitae-lock.c:521, live/polkit/infynitae-polkit.c:337, live/portal/settings.c:105 | works | `"ACCENT" => {`; B6 | crates/infynitae-backend-headless/tests/t1_clip_border.rs:331 |
| BORDER_ACTIVE | Override the focused window border when it differs from ACCENT; unset, it follows ACCENT | W:1572, E/config.rs:701, live/lock/infynitae-lock.c:523 | read, no effect | shipped ACCENT="#7aa2f7" always wins (lib.rs:1730); acts only with ACCENT empty | tools/test-config-defaults:80 |
| BORDER_IGNORE_CSD | No border around apps that draw their own (Firefox…) | W:1564 | works | `"BORDER_IGNORE_CSD" => {` | W:3091 |
| WINDOW_CORNERS | The corners of the whole desktop, this many px: windows (a gentle squircle; their border ... | W:1533, E/config.rs:720, live/settings.sh:102 | works | `"WINDOW_CORNERS" => {`; B9 | tools/test-config-defaults:58 |
| CORNERS | Only to give Infynitae's own parts (panels, notifications, menus, dialogs, the lock ... | W:1539, E/config.rs:714, live/settings.sh:102 | duplicate | second corner radius; overrides WINDOW_CORNERS for the UI | tools/test-config-defaults:52 |
| SQUARE_CORNERS | Only to let apps draw their own rounded corners and shadows; unset, apps are told they ... | W:1558 | works | `"SQUARE_CORNERS" => {` | tools/test-config-defaults:52 |
| THEME_SCHEME | Colours of the desktop, panels, widgets, notifications, lock and apps | E/config.rs:725, live/settings.sh:799 | works | `"THEME_SCHEME" => c.scheme = value_text(v).to_ascii_lowercas` | E/main.rs:282 |
| SURFACE_COLOR | Background of panels, menus, notifications, the lock box and managed terminals | E/config.rs:693, live/lock/infynitae-lock.c:520 | works | `"SURFACE_COLOR" => c.surface = parse_hex(v).unwrap_or(c.surf` | tools/test-config-check:36 |
| TEXT_COLOR | Text on panels, menus, notifications and managed apps | E/config.rs:702, live/lock/infynitae-lock.c:526 | works | `"TEXT_COLOR" => c.text = parse_hex(v).unwrap_or(c.text),` | tools/test-qt-theme:41 |
| BORDER_INACTIVE | Border of the windows without the focus | W:1577, E/config.rs:694 | works | `"BORDER_INACTIVE" => {` | tools/test-wallpaper-accents:208 |
| CANVAS_COLOR | Behind the windows where no wallpaper is | W:1528, live/lock/infynitae-lock.c:519 | works | `"CANVAS_COLOR" => {` | tools/test-lock-render:143 |
| CARD_OPACITY | How solid the panels' and widgets' cards are, in % | E/config.rs:728, live/settings.sh:1283 | works | `"CARD_OPACITY" => {` | E/theme.rs:380 |
| SWITCH_LOOK | The quick settings in a panel (the current edge always draws rows) icons and tiles were ... | E/config.rs:733 | dropped, still there | parsed into switch_look, never used; log-archive 153 "(...SWITCH_LOOK...) I decided: drop them" | none |
| LATENCY | When each frame is drawn | W:1547 | works | `"LATENCY" => {` | crates/infynitae-backend-headless/tests/t1_reload_defaults.rs:72 |
| LATENCY_STATS | Input-to-screen times in ~/.local/state/infynitae/session.log every 10 s | W:1555 | works | `"LATENCY_STATS" => {` | none |
| TEARING | A fullscreen game shows each frame at once (lowest latency, a visible tear line) | W:1430 | works | `"TEARING" => {` | crates/infynitae-backend-headless/tests/t1_tearing.rs:192 |
| GAME_MODE | While a game is fullscreen, gamemode runs the CPU at full speed (when installed); ends ... | W:1442 | works | `"GAME_MODE" => {` | tools/test-settings-export:79 |
| GAME_QUIET | While game mode is on, notifications wait (held by the edge, or mako's do-not-disturb) ... | live/launch.sh:136 | works | `if infy_on "${GAME_QUIET:-true}"; then` | tools/test-launch-fast:78 |
| GPU_RELIEF | While a game fills the screen and the desktop starts missing refreshes because the GPU is ... | W:1424 | works | `"GPU_RELIEF" => {` | none |
| BACKGROUND_PRIORITY | An app whose windows have all been out of sight for 15 s runs at a lower CPU priority, ... | W:1427 | works | `"BACKGROUND_PRIORITY" => {` | none |
| CURSOR_THEME | Cursor theme | W:1388, live/env.sh:97 | works | `"CURSOR_THEME" => {`; B7 | crates/infynitae-backend-headless/tests/t1_cursor_theme.rs:101 |
| CURSOR_SIZE | Cursor size | W:1394, live/env.sh:98 | works | `"CURSOR_SIZE" => {` | none |
| FONT_NAME | Apps' interface font (GTK and Qt menus, labels, buttons) | E/config.rs:707, live/settings.sh:51 | works | `"FONT_NAME" => {` | tools/test-qt-theme:72 |
| TERMINAL_FONT | Terminals' font (foot, kitty, alacritty) and apps' fixed-width text | live/files/src/look.rs:225, live/settings.sh:54 | works | `if let Some(rest) = line.strip_prefix("TERMINAL_FONT=") {` | tools/test-qt-theme:73 |
| FONT_SIZE | Font size in points for apps and terminals (for the desktop and panels, scale with ... | live/settings.sh:67 | works | `FONT_SIZE="${FONT_SIZE:-10}"` | tools/test-settings-export:77 |
| ICON_THEME | Icon theme (GTK and Qt apps) | live/settings.sh:71 | works | `case "${ICON_THEME:-auto}" in` | tools/test-config-defaults:121 |
| FOLDER_COLOR | Folders in the file manager: in the theme's colour (ACCENT), following it when it changes ... | live/settings.sh:667 | works | `case "${FOLDER_COLOR:-accent}" in accent) ;; *) echo "$ICON_` | none |
| COLOR_SCHEME | Dark or light look (apps, and built THEME_SCHEME cards and text) | E/config.rs:703, live/portal/settings.c:98 | works | `"COLOR_SCHEME" => {` | tools/test-config-defaults:121 |
| THEME_SYNC | Apply the colours above to Mako, Fuzzel, GTK 3/4, Qt (with qt6ct installed), Foot, Kitty, ... | live/settings.sh:783 | works | `case "${THEME_SYNC:-true}" in` | tools/test-firefox-theme:52 |
| THEME_FROM_WALLPAPER | Take the colours above from the wallpaper whenever it changes: the accent (ACCENT) alone, ... | live/settings.sh:723 | works | `case "${THEME_FROM_WALLPAPER:-accent}" in` | tools/test-theme-from-wallpaper:65 |
| WALLPAPER | Wallpaper image (PNG, JPG, WebP; "~/…" and "$HOME/…" work) | W:1631, live/session.sh:190, live/wallpaper/infynitae-wallpaper.c:747 | works | `"WALLPAPER" => {` | tools/test-reload-match:74 |
| WALLPAPER_MODE | How the wallpaper covers the screen | W:1637, live/wallpaper/infynitae-wallpaper.c:758 | works | `"WALLPAPER_MODE" => {` | tools/test-reload-match:220 |
| WALLPAPER_PARALLAX | Depth: while the view moves the wallpaper shifts a little against it, as far things do, ... | W:1643, live/wallpaper/infynitae-wallpaper.c:760 | works | `"WALLPAPER_PARALLAX" => {`; B5 | crates/infynitae-backend-headless/tests/t1_reload_defaults.rs:152 |
| OUTPUT_SCALE | Interface scale of every screen | B:467, crates/infynitae-wayland/src/display_settings.rs:116 | works | `"OUTPUT_SCALE" => {` | crates/infynitae-backend-headless/tests/t1_live_displays.rs:45 |
| SCALING_FILTER | How windows look when not at 100% zoom | W:1421, B:475 | works | `"SCALING_FILTER" => {` | crates/infynitae-backend-headless/tests/t1_max_app_scale.rs:67 |
| NIGHT_LIGHT_TEMP | Night light's colour in kelvin (the nightlight switch in the control panel, or `infynitae ... | W:1488 | works | `"NIGHT_LIGHT_TEMP" => {` | none |
| VRR_ENABLED | Variable refresh rate (FreeSync) | B:489, crates/infynitae-wayland/src/display_settings.rs:120 | works | `"VRR_ENABLED" \| "VRR" \| "ADAPTIVE_SYNC" if vrr.is_none() =` | crates/infynitae-wayland/src/display_settings.rs:304 |
| VIRTUAL_SCREEN | With no screen connected (monitor off or unplugged), a virtual 1920x1080 one stands in, ... | B:486 | works | `"VIRTUAL_SCREEN" => {` | none |
| OSK | On-screen keyboard (squeekboard): opens when a text field is pressed (in tablet mode only ... | W:1485, live/infynitae-reload:444, live/session.sh:313 | works | `"OSK" => {` | crates/infynitae-backend-headless/tests/t1_input_method.rs:528 |
| BATTERY_LIMIT | The battery stops charging at this % (it wears more slowly). Laptops that support it; ... | live/control-menu:246, live/infynitae-reload:466, live/session.sh:320 | works | `if grep -q '^BATTERY_LIMIT=' "$CONFIG"; then` | tools/test-reload-match:174 |
| AUTO_ROTATE | Turn the laptop's own screen with the device (convertibles; needs iio-sensor-proxy) | live/infynitae-reload:483, live/session.sh:360 | works | `case "${AUTO_ROTATE:-auto}" in` | tools/test-reload-match:187 |
| OUTPUT_ORDER | Screens left to right | D/lib.rs:708, live/config-check:82 | works | `if key == "OUTPUT_ORDER" {` | crates/infynitae-backend-headless/tests/t1_live_displays.rs:219 |
| OUTPUT_LAYOUT | The order screens are placed in when OUTPUT_ORDER is empty | D/lib.rs:710, live/config-check:82 | works | `} else if key == "OUTPUT_LAYOUT" && val.eq_ignore_ascii_case` | crates/infynitae-backend-headless/tests/t1_live_displays.rs:83 |
| TERMINAL | Super+Q, and file managers' "Open Terminal Here" | live/launch.sh:35, live/session.sh:427, live/files/src/manager/launch.rs:152, live/control-menu:14 | works | `if [ -n "$TERMINAL" ] && [ "$TERMINAL" != "auto" ]; then`; B1: control-menu does not receive it | tools/test-launch-actions:90 |
| LAUNCHER | Super+W | live/launch.sh:226, W:2382 | works | `L="${LAUNCHER:-auto}"` | tools/test-launch-actions:100 |
| FILE_MANAGER | Super+E (terminal ones like yazi, lf open in TERMINAL) | live/launch.sh:178 | works | `FM="${FILE_MANAGER:-auto}"` | tools/test-launch-actions:95 |
| FILE_PICKER | Open and Save file dialogs through xdg-desktop-portal | live/env.sh:137 | works | `export FILE_PICKER="${FILE_PICKER:-infynitae}"` | tools/test-config-defaults:139 |
| SYSTEM_MONITOR | Super+Shift+Escape | live/launch.sh:157 | works | `SM="${SYSTEM_MONITOR:-auto}"` | none |
| BROWSER | Programs open links with it | live/config.sh:65, live/launch.sh:419 | works | `case "${BROWSER:-auto}" in` | tools/test-launch-actions:155 |
| POLKIT_AGENT | Password prompts | live/infynitae-reload:243, live/session.sh:173 | works | `case "${POLKIT_AGENT:-auto}" in` | none |
| SCREENSHOT_DIR | Where screenshots are saved (Super+S, Super+Shift+S) | live/launch.sh:285 | works | `SHOT_DIR="${SCREENSHOT_DIR:-$HOME/Pictures/Screenshots}"` | tools/test-launch-actions:312 |
| FREEZE_SCREENSHOT | Super+S (or Super+Shift+R): the screen stays frozen at the key press while you pick the ... | live/launch.sh:358 | works | `if ! infy_on "${FREEZE_SCREENSHOT:-true}"; then` | tools/test-launch-actions:362 |
| XWAYLAND | X11 apps and games (xwayland-satellite, on demand) | B:403, live/env.sh:133 | works | `"XWAYLAND" => {` | tools/test-config-defaults:44 |
| SESSION_RESTORE | Save and reopen the apps that were open, where they were restart: only after the ... | crates/infynitae/src/restore.rs:833, live/infynitae-reload:280, live/session.sh:403 | works | `if k.trim() == "SESSION_RESTORE" {`; B3, B4 | tools/test-session:144 |
| START_TERMINAL | Open a terminal at login when nothing was restored | live/session.sh:422 | works | `if ! infy_on "${START_TERMINAL:-false}"; then` | tools/test-session:52 |
| CLIPBOARD_PERSIST | Keep the clipboard after the app that copied closes: the compositor keeps a copy of its ... | W:1674, live/session.sh:217 | works | `"CLIPBOARD_PERSIST" => {` | crates/infynitae-backend-headless/tests/t1_clipboard.rs:334 |
| CLIPBOARD_HISTORY | Super+V clipboard history, kept by the compositor in memory until you log out: the last ... | W:1677, live/session.sh:223 | works | `"CLIPBOARD_HISTORY" => {` | none |
| MENU_PICKER | The menu for Open with, the screen-sharing and remote desktop questions, and without the ... | crates/infynitae/src/msg.rs:736, live/launch.sh:623, live/control-menu:13 | works | `let picker = std::env::var("MENU_PICKER")`; B1: control-menu does not receive it | tools/test-launch-actions:298 |
| TRAY_CARD | The edge from apps: a right click on a tray app's icon shows, in the panel's place, its ... | E/config.rs:727 | works | `"TRAY_CARD" => c.tray_card = value_text(v).trim().to_ascii_l` | E/shell.rs:1928 |
| NOTIFICATIONS | Who shows notifications: the edge's own pop-ups (top right, in the system's look; held ... | E/config.rs:726, live/infynitae-reload:338, live/session.sh:247 | works | `"NOTIFICATIONS" => c.notifications = value_text(v).trim().to` | tools/test-install-lib:49 |
| AUTOMOUNT | USB drives and SD cards mount when plugged in (udisks2) | live/infynitae-reload:303, live/session.sh:332 | works | `if infy_on "${AUTOMOUNT:-true}"; then` | tools/test-config-defaults:92 |
| DRIVE_NAMES | How drives are named: by Roman numeral, as Windows names them C:, D:, E:. The PC's own ... | live/infynitae-automount:218 | works | `case "${DRIVE_NAMES:-roman}" in` | tools/test-automount:834 |
| UPDATE_CHECK | Check for waiting Arch and Infynitae updates every 6 hours and show them in This PC | live/infynitae-update-check:19 | works | `UPDATE_CHECK=true` | tools/test-update-check:205 |
| WINDOWS_APPS_PREFIX | The one folder (Wine prefix) Windows programs opened from a file manager install and run ... | live/winapp/src/config.rs:66 | works | `prefix: expand(&get("WINDOWS_APPS_PREFIX", DEFAULT_PREFIX), ` | live/winapp/src/config.rs:179 |
| WINDOWS_APPS_PROTON | The Proton those programs run with | live/winapp/src/config.rs:67 | works | `proton: get("WINDOWS_APPS_PROTON", DEFAULT_PROTON),` | live/winapp/src/config.rs:179 |
| ENABLE_EDGE | The edge: panels that open from the screen's edges (below) (ENABLE_ISLAND, its old name, ... | live/infynitae-reload:269, live/launch.sh:63, live/session.sh:198 | works | `if infy_on "${ENABLE_EDGE:-true}" && [ -n "$p" ]; then`; B5 | tools/test-config-renames:19 |
| EDGE_POSITION | The edge the built-in panels open from, unless their PANEL_ line says another | E/config.rs:671 | works | `"EDGE_POSITION" \| "ISLAND_EDGE" => {` | tools/test-config-renames:19 |
| EDGE_CONTROL_SIDE | Which corner the control panel sits in ("left" keeps clear of window close buttons top ... | E/config.rs:678 | works | `"EDGE_CONTROL_SIDE" \| "ISLAND_CONTROL_SIDE" => {` | none |
| FAVORITES | The apps the favorites module shows, in this order: desktop file names or app names | E/config.rs:685 | works | `"FAVORITES" => c.favorites = value_text(v),` | E/config.rs:1064 |
| WIDGETS | The same modules (or cards, app/kind@x,y,WxH) as widgets on the desktop, under the ... | E/config.rs:757, E/main.rs:78 | works | `"WIDGETS" => c.widgets = Panel::widgets(&value_text(v)),` | E/config.rs:845 |
| IDLE_SLEEP_TIMEOUT_MIN | Screens turn off after this many minutes without input; the PC keeps running (it does not ... | D/lib.rs:712, D/lib.rs:1283 | works | `} else if key == "IDLE_SLEEP_TIMEOUT_MIN" {`; blanks screens, never sleeps (config:662-666) | none |
| LOCK_WHEN_AWAY | Lock when the screens go off on idle or before sleep / lid close (Super+Shift+I: stay ... | D/input.rs:984, live/infynitae-reload:312, live/session.sh:338 | works | `"LOCK_WHEN_AWAY" => {`; B2 | crates/infynitae-backend-headless/tests/t1_clip_border.rs:331 |
| IDLE_AUTO_LOCK | Older per-trigger setting for locking when idle screens go off (Super+Shift+I: stay ... | D/input.rs:989 | duplicate | old name of LOCK_WHEN_AWAY, read by the compositor only (B2) | D/input.rs:1111 |
| SLEEP_LOCK | Older per-trigger setting for locking before sleep or lid close; read only when ... | live/infynitae-reload:312, live/session.sh:338 | duplicate | old name of LOCK_WHEN_AWAY, read by the shell only (B2) | tools/test-config-defaults:95 |
| SHUTDOWN_SCREEN | Show the "Rebooting…" / "Shutting down…" screen on reboot or power off | E/cards/session.rs:72, live/install-lib.sh:739 | works | `"[ -f ~/.config/infynitae/config ] && . ~/.config/infynitae/` | none |
| START_LOCKED | Start the session at the lock screen | live/infynitae-session:172, live/session.sh:100 | works | `[ "${INFYNITAE_SIGNED_IN:-}" = "1" ] \|\| case "${START_LOCK` | tools/test-greetd:91 |
| SCREENSHARE_ASK | An app's Share button (the screen-sharing portal) infynitae-portal reads it on each ... | live/remote/screenshare-ask:14, live/screenshare-chooser:24 | works | `case "${SCREENSHARE_ASK:-app}" in` | tools/test-portal-remote-desktop:1264 |
| SCREENCOPY_CURSOR | Draw the cursor into captures | W:1414, crates/infynitae-wayland/src/screencopy.rs:156 | works | `"SCREENCOPY_CURSOR" => {` | none |
| CAPTURE_INDICATOR | How you see that an app captures the screen (sharing, remote desktop, screenshots; the ... | W:1445 | works | `"CAPTURE_INDICATOR" => {` | none |
| PRIVACY_APPS | Hidden from captures, by app. Super+Shift+P on a window adds its app here (and takes it ... | W:1665, E/config.rs:686, live/launch.sh:666 | works | `"PRIVACY_APPS" => {` | crates/infynitae-backend-headless/tests/t1_keep_on_top.rs:210 |
| PRIVACY_TITLES | Hidden from captures, by title (Super+Shift+P toggles a window) | W:1668 | works | `"PRIVACY_TITLES" => {` | none |
| ALLOW_CAPTURE | Capture the screen or a window directly (screenshots, recorders, screen sharing) | crates/infynitae-wayland/src/trust.rs:65 | works | `Capability::Capture => "ALLOW_CAPTURE",` | crates/infynitae-backend-headless/tests/t1_journal.rs:249 |
| ALLOW_CLIPBOARD | Read and set the clipboard at any time, without focus (clipboard managers) | crates/infynitae-wayland/src/trust.rs:65 | works | `Capability::Capture => "ALLOW_CAPTURE",` | crates/infynitae-backend-headless/tests/t1_journal.rs:250 |
| ALLOW_INPUT | Type and move the mouse as if you did (virtual keyboard and pointer) | crates/infynitae-wayland/src/trust.rs:65 | works | `Capability::Capture => "ALLOW_CAPTURE",` | crates/infynitae-backend-headless/tests/t1_journal.rs:252 |
| ALLOW_INPUT_METHOD | Be the input method (it sees every key you type) | crates/infynitae-wayland/src/trust.rs:65 | works | `Capability::Capture => "ALLOW_CAPTURE",` | crates/infynitae-backend-headless/tests/t1_journal.rs:253 |
| ALLOW_WINDOWS | List every window and focus or close any (taskbars, window switchers) | crates/infynitae-wayland/src/trust.rs:65 | works | `Capability::Capture => "ALLOW_CAPTURE",` | crates/infynitae-backend-headless/tests/t1_journal.rs:255 |
| ALLOW_DISPLAY | Change screen colours, modes and power (night light, screen setup) | crates/infynitae-wayland/src/trust.rs:65 | works | `Capability::Capture => "ALLOW_CAPTURE",` | crates/infynitae-backend-headless/tests/t1_journal.rs:251 |
| ALLOW_LAYERS | Draw panels, overlays and notifications above or below every window | crates/infynitae-wayland/src/trust.rs:65 | works | `Capability::Capture => "ALLOW_CAPTURE",` | crates/infynitae-backend-headless/tests/t1_journal.rs:254 |
| ALLOW_LOCK | Lock the session (infynitae-lock and the SCREEN_LOCKER command always may) | crates/infynitae-wayland/src/trust.rs:65 | works | `Capability::Capture => "ALLOW_CAPTURE",` | crates/infynitae-backend-headless/tests/t1_trust.rs:215 |
| REMOTE_DESKTOP | Remote desktop apps (AnyDesk, GNOME's clients) get the screen and, once you allow it, the ... | live/env.sh:164 | works | `case "${REMOTE_DESKTOP:-false}" in` | tools/test-env:149 |
| ENABLE_REPLAY_BUFFER | Keep the last minutes of the screen, so Super+Alt+C can save them as a clip. Off by ... | live/control-menu:222, live/infynitae-reload:204, live/session.sh:206, E/cards/quick.rs:226 | works | `replay_on() { grep -qE '^ENABLE_REPLAY_BUFFER="?([Tt][Rr][Uu`; B8 | none |
| REPLAY_BUFFER_MINUTES | How many minutes the replay buffer keeps (a saved clip is this long at most) | live/record/infynitae-recorder:35 | works | `REPLAY_MINUTES="${REPLAY_BUFFER_MINUTES:-20}"` | none |
| REPLAY_DIR | Where the compositor's capture (REPLAY_BACKEND="infynitae") keeps the buffer's pieces | live/record/infynitae-recorder:36 | works | `if [ -z "$REPLAY_DIR" ] \|\| [ "$REPLAY_DIR" = "auto" ] \|\|` | tools/test-recorder-backend:193 |
| REPLAY_STORAGE | Where gpu-screen-recorder keeps the replay buffer. "ram": in memory: about 0.3 GB for 20 ... | live/record/infynitae-recorder:357 | works | `case "$(echo "${REPLAY_STORAGE:-ram}" \| tr 'A-Z' 'a-z')" in` | tools/test-recorder-backend:69 |
| REPLAY_DISK_DIR | With REPLAY_STORAGE="disk": a folder on another drive for the buffer, for example a hard ... | live/record/infynitae-recorder:360 | works | `if [ -n "${REPLAY_DISK_DIR:-}" ] && [ "$REPLAY_DISK_DIR" != ` | tools/test-recorder-backend:69 |
| CLIPS_DIR | Where saved replay clips go | live/record/infynitae-recorder:33, E/cards/quick.rs:234 | works | `CLIPS_DIR="${CLIPS_DIR:-$HOME/Videos/Clips}"` | tools/test-recorder-backend:102 |
| RECORDINGS_DIR | Where recordings (Super+Alt+P) go | live/record/infynitae-recorder:34 | works | `RECORDINGS_DIR="${RECORDINGS_DIR:-$HOME/Videos/Recordings}"` | E/cards/search.rs:1199 |
| REPLAY_BACKEND | What keeps the replay buffer | live/record/infynitae-recorder:53 | works | `REPLAY_BACKEND="${REPLAY_BACKEND:-auto}"` | tools/test-recorder-backend:108 |
| RECORD_FPS | Frames per second of the replay buffer and recordings | live/record/infynitae-recorder:46 | works | `RECORD_FPS="${RECORD_FPS:-60}"` | none |
| RECORD_CODEC | The video format. A GPU without HEVC encodes H.264 instead (or AV1, when ... | live/record/infynitae-recorder:47 | works | `RECORD_CODEC="${RECORD_CODEC:-hevc}" # hevc, auto, av1, h264` | tools/test-config-defaults:64 |
| RECORD_AUDIO | Which audio tracks are recorded (microphone only when requested) | live/record/infynitae-recorder:48 | works | `RECORD_AUDIO="${RECORD_AUDIO:-desktop}"` | tools/test-recorder-backend:194 |
| GLOBAL_SHORTCUTS | Your keys for apps' global shortcuts (Discord, OBS, browsers: what they register through ... | live/portal/infynitae-portal.c:307 | works | `if (!g_str_has_prefix(p, "GLOBAL_SHORTCUTS=")) continue;` | none |
| XWAYLAND_KEYS | Keys X11 apps hear while another window has focus (push-to-talk in an X11 Discord or ... | W:1602 | works | `"XWAYLAND_KEYS" => x11_keys_mode = x11_keys::Mode::parse(val` | none |
| CLIP_TO_GEOMETRY | Windows are drawn only inside their own edges, not in the margins apps keep for shadows | W:1561 | works | `"CLIP_TO_GEOMETRY" => {` | W:3090 |
| WINE_TRANSPARENCY | No black boxes behind Wine/Proton/X11 layered windows | W:1671 | works | `"WINE_TRANSPARENCY" => {` | crates/infynitae-backend-headless/tests/t1_reload_defaults.rs:126 |
| FORCE_TRANSPARENT_APPS | More apps blended that way (by app id or title, comma separated) | W:1680 | works | `"FORCE_TRANSPARENT_APPS" => {` | none |
| DIRECT_SCANOUT | A fullscreen game's frames go straight to the screen | W:1606, B:480 | works | `"DIRECT_SCANOUT" => {` | crates/infynitae-backend-headless/tests/t1_reload_defaults.rs:86 |
| FIT_IS_FULLSCREEN | A window that exactly fills the screen, with no transparency, is treated as fullscreen ... | W:1434 | works | `"FIT_IS_FULLSCREEN" => {` | crates/infynitae-backend-headless/tests/t1_reload_defaults.rs:59 |
| FRAME_GUARD | LATENCY off: how late in a refresh, in percent, a frame waits for the next refresh ... | W:1437 | works | `"FRAME_GUARD" => {` | crates/infynitae-backend-headless/tests/t1_reload_defaults.rs:139 |
| HARDWARE_CURSOR | The cursor on the GPU's own cursor layer: it moves without a redraw, and a fullscreen ... | W:1625 | works | `"HARDWARE_CURSOR" => {` | crates/infynitae-backend-headless/tests/t1_reload_defaults.rs:100 |
| OVERLAY_PLANES | Also put windows' buffers on overlay planes | W:1628 | works | `"OVERLAY_PLANES" => {` | crates/infynitae-backend-headless/tests/t1_reload_defaults.rs:113 |
| MAX_APP_SCALE | Apps redraw sharper as you zoom in, up to this scale | W:1418 | works | `"MAX_APP_SCALE" => {` | crates/infynitae-backend-headless/tests/t1_max_app_scale.rs:25 |
| ZOOM_SHARPEN | When apps redraw sharper as you zoom | W:1603 | works | `"ZOOM_SHARPEN" => {` | none |
| SCREENSHOT_CMD | Super+Shift+S or Print: the whole screen | live/launch.sh:289 | works | `if [ -n "$SCREENSHOT_CMD" ]; then` | tools/test-launch-actions:110 |
| MONITOR_LOG_DIR | Folder of lab*.log files shown by the System monitor GPU card; empty reads none. Its ... | E/config.rs:734, E/cards/monitor.rs:1190 | works | `"MONITOR_LOG_DIR" => {` | E/cards/monitor.rs:2771 |
| SCREEN_LOCKER | Super+Shift+L | W:2247, live/launch.sh:589, live/infynitae-sleep-lock:30 | works | `.find(\|(k, _)\| k == "SCREEN_LOCKER")`; B1: sleep-lock does not receive it | crates/infynitae-backend-headless/tests/t1_trust.rs:277 |
| UPDATE_SIGNING_KEY | infynitae-update takes a new version only when its commit is signed by this key | update.sh:162 | works | `SIGNER=$( . "$HOME/.config/infynitae/config" 2>/dev/null; pr` | none |
| AUTO_ROTATE_INVERT | Swap 90 and 270 for a sensor mounted the other way round | live/autorotate:34 | read, no effect | autorotate never loads the config; the value is not exported to it (B1) | none |
| AUTO_ROTATE_OUTPUT | The screen to turn (default: the built-in one) | live/autorotate:70 | read, no effect | as AUTO_ROTATE_INVERT (B1) | tools/test-log-caps:191 |
| RECORD_NOTIFY | "false": no notification when recording starts, stops or a clip is saved | live/record/infynitae-recorder:82 | works | `if [ "$RECORD_NOTIFY" != "true" ] && [ "$RECORD_NOTIFY" != "`; B5 | none |

### 2.1 Keys outside the table

| Key or family | Read by | Status |
|---|---|---|
| `CONTROL_MODULES` | `live/edge-apps/src/config.rs:739` | dropped, still there: `live/config-renames:7` retires it (`PANEL_CONTROL` since 2026-11-07) and notes the edge still reads it |
| `BIND_<ACTION>` | `W:1358`, `E/config.rs:761` | works |
| `EXEC_<NAME>` | `W:1362`, `E/config.rs:761` | works |
| `PANEL_<NAME>` | `W:1368`, `E/config.rs:758` | works |
| `PLACE_<NAME>` | `W:1381` | works |
| `OUTPUT_<screen>_TRANSFORM` and other per-screen keys | `D/lib.rs:731` for the transform | works; the other per-screen keys were not listed one by one |
| `VRR`, `ADAPTIVE_SYNC` | `crates/infynitae-wayland/src/display_settings.rs:120`, `B:489` | duplicate spellings of `VRR_ENABLED`, not in `config/config` |

### 2.2 The Settings app

No setting name was found in the Settings cards that `config/config` lacks (search of upper-case
string literals in `live/edge-apps/src/cards/settings*.rs`; the others are key, action and environment
names). 40 settings have no control and are listed for editing "In the file" (`FILE_ONLY`,
`cards/settings_rows.rs:176`), `SWITCH_LOOK` among them. `CORNERS`, `SQUARE_CORNERS`, `WIDGETS` and
`REPLAY_DISK_DIR` are commented out in `config/config` and have no literal in the cards.

### 2.3 Decisions about dropping

- `docs/DECISIONS.md`, `docs/ROADMAP.md` and `docs/archive` were searched for each name within 90
  characters of "drop", "remove", "delete", "retire", "no longer" or "gone". One line matched:
  `docs/DECISIONS.md:257`, the `CLUSTER_SORT` value "tidy" was removed. The setting itself stays.
- `SWITCH_LOOK`: the session log (line 153, quoted below) lists it among features to drop. The line
  says "I decided", written by an agent; no owner decision on it was found. `config/config:248-251`
  already says it has no effect.
- `IDLE_SLEEP_TIMEOUT_MIN` counts as working, but its name promises sleep and it only turns the
  screens off, which its own comment says (`config/config:662-666`).
- `BORDER_ACTIVE`: `config/config:183-186` calls it an override; `W:1730` takes `ACCENT` first and
  the shipped `ACCENT` is set (`config/config:178`). Test
  `reload_config_prefers_accent_over_border_active_and_falls_back` (`W:3013`) expects this, so the
  code is deliberate: `BORDER_ACTIVE` is a fallback for configs written before `ACCENT` existed
  (`live/portal/settings.c:103`), which the setting's comment does not say. The lock, the password
  prompt, the edge and `settings.sh:80` also take `ACCENT` first.

### 2.4 Session log lines

Whole-word, case-insensitive search of the session log (`log-archive.md`) for each name. 30 of 145
names (the 144 rows and `CONTROL_MODULES`) match. One match is quoted per name, preferring the
upper-case spelling. "Upper-case lines" of 0 means every match is the ordinary word.

| Name | Lines | Upper-case lines | Line | Excerpt |
|---|---|---|---|---|
| AUTOMOUNT | 5 | 0 | 156 | "; portals 4 procs 95 MB (wlr 43 MB passes all screenshare); automount+sleep-lock 11 procs 51 MB; clipboard watchers 3 procs 9 MB;" |
| BORDER_IGNORE_CSD | 1 | 1 | 473 | "SION_RESTORE=false, START_TERMINAL=false, CLUSTER_SORT=app, BORDER_IGNORE_CSD=true, FRAME_GUARD=33, kept all 24 personal settings). Resum" |
| BROWSER | 3 | 0 | 462 | "ti-aliased glyph test). Wave 3 running on worker1..3 (alyae-browser-ui, r52-entity-address, inf-portal-phase1) + short local RX" |
| CLUSTER_SORT | 3 | 3 | 177 | "leaves a cluster; sorting only by hand (Super+Shift+G). Set CLUSTER_SORT='app' (was 'tidy app') in owner's config. Do not re-enable" |
| FILE_MANAGER | 3 | 3 | 473 | "nitae-files Stage 2 manager sharing Stage 1 picker core per FILE_MANAGER.md), worker3 (inf-defaults-and-multitrack-audio: shipped de" |
| FILE_PICKER | 4 | 4 | 333 | "er, own window per mock-up, live theme, gtk fallback switch FILE_PICKER)." |
| FOCUS_FOLLOWS_MOUSE | 1 | 1 | 91 | "- Settings clean-up (FOCUS_FOLLOWS_MOUSE default stays strict, owner's choice): owner approved ALL (" |
| FOCUS_ON_OPEN | 1 | 1 | 204 | "1-25 owner: terminal opened without focus. Owner config had FOCUS_ON_OPEN='0' (never); set to 'user' (windows the owner opens get foc" |
| FRAME_GUARD | 1 | 1 | 473 | "T_TERMINAL=false, CLUSTER_SORT=app, BORDER_IGNORE_CSD=true, FRAME_GUARD=33, kept all 24 personal settings). Resumed mind-factbank-v" |
| IDLE_AUTO_LOCK | 1 | 1 | 267 | "ng, 0 left -> READY (watcher). #190 #191 MERGED. VM config: IDLE_AUTO_LOCK + LOCK_WHEN_AWAY off (idle lock voided two runs). Next agy" |
| LATENCY | 4 | 0 | 77 | "06 input latency, 07 capture off thread, 08 edge idle memory, 09 lean sweep" |
| LAUNCHER | 8 | 0 | 51 | "- MERGED: 142-149 all in (tray, launcher recent, placement, keyboard close, flaky tests, panel keybo" |
| LOCK_WHEN_AWAY | 1 | 1 | 267 | "DY (watcher). #190 #191 MERGED. VM config: IDLE_AUTO_LOCK + LOCK_WHEN_AWAY off (idle lock voided two runs). Next agy task + #188 VM ch" |
| NOTIFICATIONS | 6 | 0 | 153 | "inning, SWITCH_LOOK, VPN rows, tray menu for trayless apps, notifications card with mako, widgets editor). I decided: drop them (alre" |
| PRIVACY_APPS | 1 | 1 | 473 | "tired keys + stale PANEL_CONTROL/PANEL_SETTINGS + duplicate PRIVACY_APPS, set SESSION_RESTORE=false, START_TERMINAL=false, CLUSTER_S" |
| RECORD_AUDIO | 3 | 3 | 473 | "MINAL=false / pcmanfm-qt in FILE_MANAGER=auto + multi-track RECORD_AUDIO desktop/mic/per-app separate soundtracks)." |
| REMOTE_DESKTOP | 1 | 1 | 464 | "ase 1 fixes + 43/43 test-portal-remote-desktop in safe-run, REMOTE_DESKTOP="false" kept default). Reran pre-existing flaky CI jobs on" |
| REPLAY_DISK_DIR | 2 | 2 | 174 | "- 11-24 ~16:45: did 00ja myself -> PR (REPLAY_DISK_DIR, config only)." |
| REPLAY_STORAGE | 1 | 1 | 156 | "owner asked to optimise services. Measured: replay in RAM (REPLAY_STORAGE="ram", up to ~1.5 GB for 20 min; owner choice, applies at n" |
| SESSION_RESTORE | 3 | 3 | 473 | "PANEL_CONTROL/PANEL_SETTINGS + duplicate PRIVACY_APPS, set SESSION_RESTORE=false, START_TERMINAL=false, CLUSTER_SORT=app, BORDER_IGNOR" |
| START_LOCKED | 2 | 2 | 251 | "'s PC only on their go with a one-line undo. Owner's config START_LOCKED=false today (boot login method unknown: tty1 drop-in unread" |
| START_TERMINAL | 3 | 3 | 473 | "TTINGS + duplicate PRIVACY_APPS, set SESSION_RESTORE=false, START_TERMINAL=false, CLUSTER_SORT=app, BORDER_IGNORE_CSD=true, FRAME_GUAR" |
| SWITCH_LOOK | 1 | 1 | 153 | ", swaync DND fallback, battery by clock, favourite pinning, SWITCH_LOOK, VPN rows, tray menu for trayless apps, notifications card" |
| TEARING | 2 | 1 | 71 | "t sync only real-hardware tested by use). Open from worker: TEARING=always overrides a game's FIFO request (owner's call). 2026" |
| TERMINAL | 1 | 0 | 204 | "- 2026-11-25 owner: terminal opened without focus. Owner config had FOCUS_ON_OPEN='0' (n" |
| WALLPAPER | 3 | 0 | 242 | "update --rollback, snap-pac opt-in, NO_NEW_PRIVS on portal/wallpaper/record-stream/satellite, clipboard UTF-8 panic fix, fuzz CI" |
| WIDGETS | 2 | 0 | 49 | "- Merged 2026-11-22: 137 widgets, 138 fewer restarts, 139 panel scroll, 141 new defaults. Ch" |
| WINDOWS_APPS_PREFIX | 1 | 1 | 414 | "not pushed): infynitae-winapp run/sync/watch (live/winapp), WINDOWS_APPS_PREFIX/PROTON, installer default for .exe/.msi, session watcher, C" |
| XWAYLAND | 2 | 0 | 88 | "purpose: gpu-screen-recorder, xwayland-satellite, gtk file dialog (maybe later), small CLIs. Owner" |
| ZOOM_FEEL | 3 | 3 | 473 | "-multitrack-audio: shipped defaults SESSION_RESTORE=false / ZOOM_FEEL=instant / START_TERMINAL=false / pcmanfm-qt in FILE_MANAGER" |

## 3. Method limits

- Readers were found by name search; the cited lines were checked to contain the name. A reader that builds a key name from parts would
  be missed.
- Only unit tests of `infynitae-core`, `infynitae-wayland`, `infynitae-backend-drm`, `infynitae` and
  the edge, plus shell tests, were run. Tests that start the headless compositor were not.

## 4. Bloat

Sizes are `du -sb` bytes unless marked.

| Id | Item | Size | What uses it |
|---|---|---|---|
| L1 | `experiments/` (b1-numeric, b2-space, b8-harness, c1-authority-spike, cp3a-scale-model, e1r-smithay-p1, phase-d) | 491345 | Nothing builds or runs it. Mentions are comments and history notes (`probe_renderer.rs:2`, `pointer_input.rs:1035`, `tools/verify-architecture:4` "Ported from", `.ignore`, `.gitattributes`, `CLAUDE.md`, `docs/DEVELOPMENT.md:21`). Last commit 2026-10-25 |
| L2 | `docs/archive/` | 3736263 | History, hidden from search by `.ignore` |
| L3 | `docs/research/AUDIT_CONFIG.md` (earlier settings audit, 2026-11-15) | 76705 | Named by 10 files, among them `#[ignore]` messages. Partly out of date: it cites the deleted `edge.c`, finding 4 is fixed, and its claim that `WIDGETS` is unused is now wrong (`E/main.rs:78`, `E/panel.rs:302`) |
| L4 | `docs/POLISH_PLAN.md` | about 104K on disk | Referenced by `DECISIONS`, `FOUNDATION_BLOCKERS`, `AUDIT_CONFIG` |
| L5 | `docs/REVIEW-2026-11-11-window-states.md` | about 20K | Referenced by `AUDIT_LAYERS`, `PERFORMANCE-LINUX` |
| L6 | `live/infynitae.desktop` | 155 | Nothing reads it; `live/install-lib.sh:663-672` writes its own copy from a here-document |
| L7 | `tools/wakeups` | 11715 | Only `docs/POLISH_PLAN.md` refers to it; not in CI |
| L8 | `tools/frame-probe` | 77622 | Only `docs/POLISH_PLAN.md` and its own files; not in CI |
| L9 | `tools/vm-matrix` | 27054 | Has a README; only `tools/test-vm-matrix` refers to it |
| L10 | `SWITCH_LOOK` parse (`E/config.rs:585,644,733`), `CONTROL_MODULES` read (`E/config.rs:739`) | a few lines | Value never used (`SWITCH_LOOK`); key retired (`CONTROL_MODULES`) |
| L11 | `live/edge-pick` reads `EDGE_IMPL` | a few lines | Used only in a log message; the second edge it chose was deleted 2026-11-24 |
| L12 | `#[allow(dead_code)]` at `crates/infynitae-core/src/probes.rs:5`, `shell_tests.rs:63`, `stage.rs:15`, `live/health/src/history.rs:130` | not measured | Not checked whether each is still needed |
| L13 | Startup config parsing in `B` about lines 320-540 | about 220 lines | Reads keys that `reload_config` reads again at start (see U1) |
| L14 | Git branches: 228 remote (178 merged into main), 126 local | refs | Merged ones carry nothing main lacks |

Checked and in use, so not bloat: `live/run.sh` (developer tool, `docs/DEVELOPMENT.md`), `dev.sh`,
`build-satellite.sh`, `sandbox-socket`, `xres`, `android-run`, `windows-run`, `file-manager`,
`infynitae-session-shim`, `ntsync.conf`, `setup-drivers.sh`, `docs/design` (referenced by the edge
documents and card comments), `docs/mockups`, `docs/knowledge` (`tools/verify-knowledge`, in CI),
`vendor`. `live/control-menu` is the menu used with the edge off; session log line 153 and
`docs/POLISH_PLAN.md:494` say to keep it.

## 5. Not unified

| Id | Job | Ways found | Which to keep |
|---|---|---|---|
| U1 | Reading the config in Rust | `config_line` (`W:2283`); startup loop in `B`; `display_settings.rs:116-126`; `D/lib.rs`, `D/input.rs`; `restore.rs:833`; `screencopy.rs:156`; edge `config.rs:523` and `cards/settings_rows.rs:90`; Files `manager/launch.rs:145` and `look.rs:225`; `live/winapp` `config.rs:66` | One shared parser with `config_line`'s rules, last line wins |
| U2 | Reading it in shell | `live/config.sh`; own `grep`/`sed` in `control-menu` and `edge-pick:10`; `infynitae-update-check:13-20` sources the file itself and skips renames; `setup-autologin.sh:127-137`; `awk` in `launch.sh`; `install-lib.sh` | `config.sh` everywhere |
| U3 | Reading it in C | `live/lock/infynitae-lock.c` about 520; `live/polkit/infynitae-polkit.c` `read_cfg_val` (:235); `portal/settings.c:61`; `infynitae-portal.c:307`; `wallpaper.c` about 736; `theme-colors.h` | One shared header |
| U4 | Writing it | `settings.sh set` writes single quotes; `control-menu` rewrites with `sed`/`echo` assuming double quotes | `settings.sh set` |
| U5 | Yes/no values | `infy_on` (`config.sh:95`, copied at `session.sh:71`); `parse_bool` (`W:2324`); edge `cards/quick.rs:81`; literal comparisons in recorder, `infynitae-reload`, `control-menu`, `wallpaper.c` | `infy_on` in shell, one function in Rust, one in C, same word list |
| U6 | Notifications | Three `notify()` copies (`infynitae-automount:61`, `infynitae-disk-guard:17`, `infynitae-format-drive:34`) plus direct `notify-send` in `control-menu`, `open-with`, `infynitae-update-check`, `launch.sh`, recorder, `session.sh`, `settings.sh`, and Rust callers | One shell function in a sourced file |
| U7 | Logging in shell | Own `log()` in `infynitae-automount:48`, `infynitae-format-drive:23`, `infynitae-sleep-lock:25`, `autorotate:18`; `log-rotate.sh` already shared | One `log()` beside `log-rotate.sh` |
| U8 | Default colours | Accent literal in `infynitae-lock.c:498`, `infynitae-polkit.c:312`, `portal/settings.c:93`, `settings.sh:80-81`, `files/src/look.rs:66-68`, edge `cards/settings_look.rs:1781`; inactive border `infynitae-lock.c:499`, `infynitae-polkit.c:317`; the edge's default differs (B6) | One generated source, or a test that compares them with `config/config` |
| U9 | Corner radius | `WINDOW_CORNERS`, `CORNERS`, and `LOOK_CORNERS` in the cached look file (`infynitae-lock.c:484`, `infynitae-polkit.c:367`) | `WINDOW_CORNERS` |
| U10 | Lock when away | `LOCK_WHEN_AWAY`, `IDLE_AUTO_LOCK`, `SLEEP_LOCK` | `LOCK_WHEN_AWAY` |
| U11 | Old edge name | Runtime file `infynitae-edge-rs.features` (`launch.sh:335`, `infynitae-automount:371`, `infynitae-format-drive:54`); `infynitae-reload:341` and `session.sh:245` accept both edge names | New name, with the fallback `CLAUDE.md` requires for binaries not yet updated |
| U12 | The built-in shortcuts | The compositor's `crates/infynitae-core/src/input/keys.rs` (`ACTION_NAMES`, `SHORTCUTS` entry at :410) and a hand-written copy with default chords in the edge, `cards/settings_keys.rs:76` onward; `config/config` lists the action names a third time in a comment. The edge test `defaults_come_from_keys_rs_and_titles_contain_no_key_names` (:1382) compares the copy with literals, and no test reading `keys.rs` was found. Whether the lists differ today was not compared | `keys.rs`, with a test that fails when the edge copy differs |
| U13 | Default corner radius | 8 written in `W:951`, `W:1345`, `E/config.rs:638`, `live/files/src/look.rs:71`, `infynitae-lock.c:502`, `infynitae-polkit.c:322` (all agree) | With U8 |

Context menus were unified in #240. Fonts, spacing and per-widget radii in drawing code were not
audited.

## 6. Broken

`ignored test` means a test already in the repo, marked `#[ignore]` as a known bug, run today with
`--ignored` and failing.

| Id | What fails | Evidence |
|---|---|---|
| B1 | `live/autorotate` (`AUTO_ROTATE_INVERT` :34, `AUTO_ROTATE_OUTPUT` :70), `live/infynitae-sleep-lock:30` (`SCREEN_LOCKER`) and `live/control-menu:13-14` (`MENU_PICKER`, `TERMINAL`) read environment variables and never load the config. `config.sh` does not export | Ran a parent shell that sources `config.sh` with a temporary config, then a child: parent saw the values, child saw empty ones. `SCREEN_LOCKER`, `MENU_PICKER` and `TERMINAL` still work in their other readers; a variable already exported by the session would reach the scripts. The installed config sets `SCREEN_LOCKER`, `MENU_PICKER` and `TERMINAL` (values not read) |
| B2 | With only an old lock key set, the two halves disagree: the compositor reads `IDLE_AUTO_LOCK` (`D/input.rs:984-989`), the shell reads `SLEEP_LOCK` (`infynitae-reload:312`, `session.sh:338`) | ignored test `input::tests::audit_config_lock_when_away_honors_sleep_lock_fallback` |
| B3 | `SESSION_RESTORE` left out means "restart" in `infynitae-reload:280` and off in `session.sh:403` and `restore.rs:838`; `config/config` ships "false" | reading the three lines |
| B4 | With a key written twice, some readers take the first line and the rest the last: `restore.rs:833`; `B:468-520` (`OUTPUT_SCALE`, `SCALING_FILTER`, `DIRECT_SCANOUT`, VRR); `wallpaper.c:747-759`; `settings.sh:1367` | ignored test `audit_config_session_restore_last_line_wins`; the other three by reading |
| B5 | Yes/no words accepted differ: recorder `:82` (`RECORD_NOTIFY`: only "true" or "1" keep notifications), `infynitae-reload:339` (`ENABLE_EDGE`), `wallpaper.c` about 760 (`WALLPAPER_PARALLAX` "1"/"yes" give off), edge Settings | ignored test `cards::settings_all` `audit_config_lock_when_away_on_accepts_shell_bool_tokens`; the shell and C cases by reading. `audit_config_lock_card_accepts_shell_bool_tokens` now passes but is still ignored |
| B6 | With `ACCENT` unset the edge uses `#333b54` instead of `#7aa2f7` | ignored test `audit_config_edge_default_accent_is_7aa2f7` |
| B7 | A `[save]` key removed from the file keeps its old value; a new compositor state has the wrong border width | ignored tests `audit_config_reload_resets_removed_save_keys_to_defaults`, `audit_config_wayland_state_new_border_width_is_one` |
| B8 | With the edge off, `control-menu` shows the replay buffer as off after Settings turns it on: `settings.sh set` writes `'true'`, `replay_on` (`:222`) matches only bare or double-quoted. Lines 225-228 and 246-250 rewrite assuming double quotes (read, not run) | Ran `settings.sh set ENABLE_REPLAY_BUFFER true` on a copy of the config, then line 222: printed off |
| B9 | The edge clamps window corners at 28, the compositor at 24 | ignored test `audit_config_edge_window_corners_clamp_matches_compositor_24` |
| B10 | The edge does not read `export KEY=` lines or escaped quotes | ignored tests `audit_config_parse_config_handles_escaped_single_quote_and_export`, `audit_config_edge_parse_hex_and_export` |
| B11 | Spaces inside quotes are lost by the compositor's line parser | ignored test `audit_config_line_preserves_quoted_whitespace` |
| B12 | Not settings: layer surfaces (`audit_layers_unmap_before_first_buffer_never_gets_remap_configure`, `audit_layers_initial_configure_omits_preferred_scale`, `audit_layers_output_scale_change_skips_unmapped_layer`), presentation (`audit_presentation_premap_fullscreen_steals_output_and_clears_suppression`, `audit_presentation_remap_raises_unfocused_window_over_focused_window`), X11 keys (`note_x11_client_clears_pressed_keys_on_satellite_replacement`, `lock_swallows_release_of_x11_forwarded_key`) | ignored tests |
| B13 | If the config file is missing at start, its first appearance is noted and not loaded (`D/lib.rs:1262-1299`) | reading only |
| B14 | `docs/FILE_PICKER.md:586` says CI runs `tools/test-portal-file-chooser`; `ci.yml` here does not (`claude/inf-file-picker` adds it) | reading |
| B15 | Open items of `docs/reviews/2026-12-05-flaws.md`: an edge test reads the live clipboard history (`search.rs:1180`), drive-name rules, a polkit comment, the flaky `inc3_f09` | taken from that review, not rechecked |

Test runs on a64e830:

- Unit tests with `--ignored`: 12 run in the four compositor crates, 12 failed. Edge,
  `--ignored audit`: 6 run, 5 failed, 1 passed. Together 17 failures.
- Ignored tests that need the headless compositor or outside programs were not run.
- Five shell tests that CI does not run all passed: `test-journal` (1 ok),
  `test-premote-desktop` (passed), `test-settings-export` (78 ok), `test-vm-matrix` (33 ok),
  `test-portal-file-chooser` (10 ok). That is item C1 below.

## 7. Open work that touches the same files

Read from git and GitHub on 2026-12-05; nothing was merged.

| Branch or PR | Overlap |
|---|---|
| `claude/infynitae-clean` (8 commits ahead, 15 files) | `config/config`, `ci.yml`, `CLAUDE.md`, `install.sh`, edge cards `files.rs`, `monitor.rs`, `settings_about.rs`, the flaws review |
| `claude/inf-file-picker` (5 ahead, 9 files, partial) | `config/config`, `ci.yml`, `live/env.sh` (U2), `live/settings.sh` (U4, U8), `docs/FILE_PICKER.md` |
| `claude/inf-task-manager` (9 ahead, 32 files, partial) | `config/config`, `ci.yml`, `CLAUDE.md`, `session.sh`, `launch.sh`, `install-lib.sh`, edge cards |
| `claude/inf-super-tab` (6 ahead, 15 files) and PR #215 `claude/super-tab` | `config/config`, core input, `lib.rs`, `presentation.rs` (B12) |
| PR #184 `claude/priority-follows-you` (draft) | `config/config`, DRM and winit backends |
| PR #209 `agy/file-picker-design` (draft) | `docs/FILE_PICKER.md` (B14) |
| PRs #243, #242, #241, #219 (dependency updates) | not examined |

Nearly all of them edit `config/config`. Decide each branch (merge or close) before the settings
changes, or each will need a manual rebase.

## 8. Choose per item

| Item | Choice | Recommendation | Done (2026-12-06) |
|---|---|---|---|
| 137 working settings (section 2) | keep | Keep. Add a test for any of the 34 without one when it is next changed | Kept; no test added (none of the 34 changed here) |
| `SWITCH_LOOK` | drop | Remove key, parse, comment and `FILE_ONLY` entry; retire in `live/config-renames` | Done `c38973e`; retired in `config-renames` |
| `CONTROL_MODULES` | drop | Remove the edge's read; check no installed config still relies on it | Done `457aa5f`; whether an installed config relies on it was not checked (no access to installed configs) |
| `BORDER_ACTIVE` | drop | `ACCENT` does the job; convert it to `ACCENT` at update where `ACCENT` is missing. Alternative: let it win when set, and change the tests | Done `f530811` `93960cb` `bf72d96` `ac66598` `ed22843`: converted to `ACCENT` at update where `ACCENT` is missing or empty |
| `CORNERS` | drop | One radius, `WINDOW_CORNERS`. Keep if panels should differ from windows | Done `f565ba3` (with U9) |
| `IDLE_AUTO_LOCK`, `SLEEP_LOCK` | merge | Into `LOCK_WHEN_AWAY`, converted once at update so nobody loses their lock. Whether `config-renames` can merge two keys was not checked | Done `2dc1252` `9d122f2`: `config-renames` merges switches (`or`); tested |
| `VRR`, `ADAPTIVE_SYNC` | merge | Rename to `VRR_ENABLED` through `config-renames` | Done `4f6928c`: the line the compositor used (the last of the three) gives `VRR_ENABLED` (`last` in `config-renames`) |
| `IDLE_SLEEP_TIMEOUT_MIN` | fix | Rename to say screens off | Done `c9a308e`: `SCREENS_OFF_MIN`, renamed at update |
| `AUTO_ROTATE_INVERT`, `AUTO_ROTATE_OUTPUT` | fix | `autorotate` loads the config (B1). Drop both if no device needs them | Kept (owner); B1 fixed |
| 40 file-only settings | keep | Owner marks any to drop; add controls only for ones the owner changes | Kept; nothing marked |
| B1 | fix | Source `config.sh` in the three scripts | Done `eda08b4` |
| B2 | fix | Goes away with the lock merge | Done `9d122f2` |
| B3 | fix | Default off in `infynitae-reload` | Done `b3eeb57` |
| B4 | fix | Last line wins everywhere (U1, U3) | Done `e568e50` `ccdbe7b` `81e6978` `5dcb647` for the readers named in B4; U1, U3 not done |
| B5 | fix | One word list (U5); un-ignore the passing test | Done `6ea10bd` |
| B6 | fix | Use the shipped accent (U8) | Done `1583962` |
| B7 | fix | Reload starts from defaults; border width 1 | Done `268543c` |
| B8 | fix | Read and write through `config.sh` and `settings.sh` | Done `0fa590e` |
| B9 | fix | Clamp at 24 | Done `cf0faca` |
| B10, B11 | fix | Part of U1 | Done `8c457ce` `18b8a2c`, as fixes in place; U1 not done |
| B12 | fix | Separate task: windows and X11, not settings | Not here (owner): follow-up below |
| B13 | fix | Load on first sighting; write the failing test first | Done `b85b296` |
| B14 | fix | Add the test to CI | Done `0b34ac0` |
| B15 | fix | The clipboard test first | Done `8a8d8ac` `20a2cfb` |
| C1: five shell tests outside CI | fix | Add them to `ci.yml` | Done `0b34ac0` |
| U1, U3 | merge | One reader per language | Not done: one reader per language is a rework of every config reader, a task of its own |
| U2 | merge | `config.sh` everywhere | Partly: `remember-window` in `launch.sh` (`1f1fd87`) and `setup-autologin.sh` (`49661e4`) read and write through `settings.sh`. Left: `infynitae-update-check:12-22` and the shutdown guard's `ExecStop` (`install-lib.sh:739`) source the file themselves; neither key has a rename, and the guard's word list lacks `OFF`, `No` |
| U4 | merge | `settings.sh set` | Done `0fa590e` (`control-menu`), `1f1fd87` (`remember-window`), `49661e4` (`setup-autologin.sh`, new test `tools/test-setup-autologin`) |
| U5 | merge | One word list | Done `6ea10bd` |
| U6, U7 | merge | One shell file for notify and log | U7 done `c1b009c`: `log()` is in `log-rotate.sh`. U6 not done: the three `notify()` copies differ (`infynitae-disk-guard` takes an urgency, `infynitae-format-drive` also logs what it said), and `infynitae-disk-guard` runs from a systemd timer without reading the checkout, so a shared file would make its warnings depend on finding the checkout |
| U8 | merge | One source or a comparing test | Done `9e82853`: a comparing test (`tools/test-config-defaults`, 18 checks) |
| U9 | merge | With the `CORNERS` choice | Done `f565ba3` |
| U10 | merge | With the lock merge | Done `9d122f2` |
| U11 | merge | New name with fallback for one release | Done `bfa2eea`: the edge writes `infynitae-edge.features`; the scripts read both names until an edge from before 2026-12-06 is gone |
| U12 | merge | `keys.rs` as the source, with the comparing test | Done `fc5cdbd`: a core test reads the edge's list; it found `CLUSTER_LAYOUT`, `CLUSTER_BY_APP` missing and Super+M not shown for `WINDOW_MENU`, now added |
| U13 | merge | With U8 | Done `9e82853` (with U8) |
| L1 `experiments/` | drop | History stays in git; fix the comments that point there | Done `1c690a4` |
| L2 `docs/archive/` | keep | Already hidden; drop only if checkout size matters | Kept |
| L3 `AUDIT_CONFIG.md` | merge | Move what is still open into this table's follow-up, then archive and update the ignore messages | Done `11775d6`; open findings below |
| L4, L5 | merge | Move to `docs/archive` after their open items are carried over | Not done: their open items were not sorted out item by item, and moving them unsorted would lose them |
| L6 `live/infynitae.desktop` | drop | The installer writes its own | Done `c4fc5aa` |
| L7, L8 | drop | Unless the owner still measures with them | Done `8ed9ca0` (owner: drop) |
| L9 `tools/vm-matrix` | keep | Used by hand, and its test passes | Kept |
| L10 | drop | With the two settings | Done `c38973e` `457aa5f` |
| L11 `EDGE_IMPL` | drop | The edge it selected is gone | Done `9820d8d` |
| L12 | fix | Remove each allowance and see what the compiler reports | Done `cdfade1`: two removed; the two that `tools/verify-architecture` needs stay |
| L13 | merge | Part of U1 | Not done (part of U1) |
| L14 branches | drop | Delete merged remote branches after the owner agrees | Not done: deleting a remote branch is a push. List below |
| Gates | | | `7a051d5` clears four clippy errors that `ccdbe7b`, `b85b296`, `9d122f2` and `c9a308e` added; `8c9f511` makes `tools/test-launch-actions` record the checkout, which `6ea10bd` made `launch.sh` need |

### Follow-up

- B12 (owner: not in this rework): the seven ignored tests named in B12, about layer surfaces,
  presentation and X11 keys, need a task of their own.
- L3: findings of `docs/archive/AUDIT_CONFIG.md` this rework did not settle (not rechecked in code
  since that audit): 1 for the C helpers (escaped single quotes and `export` lines, with U3);
  12 (the `[save]`, `[reload]`, `[restart]` tags in `config/config` against what reloads); 13
  (`CONFIG_FILE` honoured by a few readers only); 14 (`#RRGGBBAA` in the C helpers); 16 (keys
  that are commented out in `config/config`). Settled here: 2 (B7, B13), 5 (B5), 6 (B6),
  7 (U10), 8 (B4), 9 (B9), 10 (B1), 11 (L10), 15 (B11); 3 and 4 before it.
- L14: the 177 remote branches merged into `main` as of the last fetch (2026-12-06), from
  `git branch -r --merged origin/main`. Deleting them is `git push origin --delete <name>`, which
  waits for the owner:

```
child-no-cover ci/freeze-old-edges ci/minimal claude/colour-check claude/drive-numerals
claude/foreign-apps claude/super-shift-g-magnet control-modules design-pass docs/agent-map
docs/lab-pause docs/no-emoji docs/no-slop docs/no-slop-2026-11-19 docs/performance
docs/review-2026-11-10 docs/roadmap-empty edge-control-look edge-faster-slide edge-no-slop
edge-panels edge-steady-height edge/finish evening-batch feat/dynamic-island feat/edge-apps
feat/edge-apps-refresh feat/edge-columns feat/edge-drives feat/edge-fetch feat/edge-fills-view
feat/edge-fluid feat/edge-hover feat/edge-input feat/edge-mockup-polish feat/edge-network-sound
feat/edge-notify feat/edge-polish feat/edge-polish-2 feat/edge-polish2 feat/edge-rework
feat/edge-rs feat/edge-scan-replay feat/edge-tests feat/edge-wifi-mic feat/edit-mode-v2
feat/focus-priority feat/format-drive feat/handheld-panel-orientation feat/install-speed
feat/lighter-helpers feat/low-latency-defaults feat/net-icon feat/one-corner feat/remember-window
feat/replay-auto feat/share-picker feat/shot feat/super-space-focus feat/super-tab-mru
feat/super-w-launcher feat/tablet-pen feat/touchscreen-tablet-mode feat/true-fullscreen
feat/unified-harmony feat/window-controls feat/window-corners feat/window-menu fix/batch-2026-11-15
fix/config-audit-small fix/edge-controls fix/edge-over-filled-window fix/edge-test-no-real-commands
fix/everyday-use-round1 fix/focus-audit-rest fix/format-no-password
fix/fullscreen-comes-back-on-top fix/fullscreen-first-map fix/game-input-fullscreen
fix/glide-at-refresh fix/glide-first-step fix/hover-after-camera-move fix/hover-focus-held-button
fix/layers-after-fullscreen fix/lock-dumpable fix/lock-hardening fix/lock-seeds
fix/maximize-free-space fix/modifiers-cleared-on-leave fix/mosquitos fix/no-emoji fix/open-in-view
fix/panels-over-fullscreen fix/popup-grab-before-lock-focus fix/presentation-audit-rest
fix/presentation-audit-small fix/release-on-device-removal fix/replay-fallback fix/scripts-audit
fix/security-review fix/shot-clipboard-nonblocking fix/shutdown-test-race
fix/strict-successor-keeps-panel fix/super-in-fullscreen fix/tearing-off-and-cursor
fix/theme-sync-stamp fix/toplevel-outputs fix/window-followups fix/window-states
fix/wlr-portal-after-restart fix/x11-close-and-zoom fix/x11-minimize-focus frames fullscreen-stays
keep-on-top lean/edge-profile lean/log-caps lean/recorder-pipe lean/restore-writes
lean/session-tidy lean/theme-sync lock-test-wait maximize-moves-only-itself minimize
night/config-defaults night/docs-status night/edge-ask-orphan night/edge-ask-title-stdin
night/edge-r11 night/edge-telemetry2 night/efficacy-fast night/gaming-tearing night/keyring-session
night/latency-direct night/lock-fixes night/newcomer night/perf-gamemode-idle night/perf-logger
night/perf-logger2 night/perf-toplevels night/reload-defaults night/replay-gsr night/restore-zoom
night/scripts-drives night/scripts-session night/scripts-settings night/tests-sealed
no-cover-anywhere open-maximized open-maximized-free osk overhaul/2-edge-look
overhaul/2b-edge-default-top overhaul/2c-notify-look overhaul/merge-4a overhaul/merge-4cd
overhaul/phase1-lock panel-edit panel-feel panel-grid panel-modules panel-pixels panel-smooth
perf/latency-margin perf/stalls-and-games portal-settings qt-follows-theme resize-moves-only-itself
shell-batch slow-turns successor-free-space super-space-fills-screen test/everyday-use theme-lean
wip/latency-schedule wip/touch-canvas wip/touch-three-finger
```

## 9. Not DE

Things in the checkout that belong to another of the owner's projects or to the owner's own
machine rather than to the desktop (owner 2026-12-06: "keep everything DE to DE and other stuff
to its own stuff"). Found by searching for the lab, Melodyae, agy, the owner's drives and paths.

| Item | Where | What it is | Done or proposed |
|---|---|---|---|
| Lab integration | `MONITOR_LOG_DIR` setting, the GPU card's Training line and its Pause button (it created a `GAME_PAUSE` file), `parse_lab_log` in the edge | Showed and paused the owner's AI training from the panels | Removed `2121e0c`; `MONITOR_LOG_DIR` retired in `live/config-renames`, tested in `tools/test-config-renames` |
| Lab mentions in comments | Monitor card comments | Named the lab row removed above | Removed `f4d3066` |
| Lab mentions in docs | `docs/EDGE_DESIGN.md:62`, `docs/PERFORMANCE-LINUX.md` row 4 | The memory card design and the gaming advice named the lab | Removed `bb90d51` |
| Melodyae extras | `live/edge-apps/src/cards/music.rs:632-639,793`; `docs/EDGE_APPS.md:515,665-667`; `docs/EDGE_DESIGN.md:86,90` | The music card reads lyrics and the queue from Melodyae's own D-Bus interface `app.melodyae.Extras`, falling back to the standard MPRIS track list | Proposed, unsure: it costs nothing when Melodyae is absent, but names another project in the DE. Keep, or drop and read only standard MPRIS |
| `INFYNITAE_NO_FOCUS=1` | `crates/infynitae-wayland/src/launch.rs:197-199` | A program started with this variable never takes the focus; made for agy-task's watch window and undocumented | Proposed, unsure: the rule is generic, only the comment names agy-task. Document it as a DE feature, or drop it |
| Roman drive names by default | `DRIVE_NAMES="roman"` in `config/config:551`, `live/infynitae-drive-name`, `docs/DRIVES.md` | Names new drives I, II, III as on the owner's desktop | Proposed, unsure: the owner's naming as everyone's default. Keep, or make plain labels the default |
| Owner's drive in an example | `config/config:787` `#REPLAY_DISK_DIR="/mnt/III/replay"` | An example path from the owner's machine | Proposed: a path without the owner's drive name |

Kept as they are: the lab pause rule in `CLAUDE.md` (it is for agents building on the owner's
machine, nothing ships it), the projects named in `docs/NO_SLOP.md`, owner paths inside test
fixtures, the mockups, the Steam, Proton, gamemode and Discord mentions (apps people run on a
desktop), and the protected process list in the monitor card.
