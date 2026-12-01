# Infynitae RemoteDesktop portal (engineering spec)

Infynitae ships a C portal backend (`live/portal/infynitae-portal.c`, bus name `org.freedesktop.impl.portal.desktop.infynitae`, object path `/org/freedesktop/portal/desktop`) and Wayland virtual input protocols in the compositor workspace (`crates/infynitae-wayland`, `crates/infynitae-backend-*`; there is no `compositor/` directory). `REMOTE_DESKTOP` defaults to `"false"` (`config/config:764`), keeping `org.freedesktop.impl.portal.RemoteDesktop=wlr` in `live/env.sh:160,231`. Because `xdg-desktop-portal-wlr` (`/usr/share/xdg-desktop-portal/portals/wlr.portal`, version `0.8.4-1`) advertises only `ScreenCast` and `Screenshot`, `org.freedesktop.portal.RemoteDesktop` stays unserved by default and RustDesk uses `ScreenCast` for video plus its own `/dev/uinput` IPC service for input (`docs/STATUS.md:33-35`).

This document specifies the `org.freedesktop.impl.portal.RemoteDesktop` contract RustDesk requires, inventories what `live/portal/` and the compositor crates already implement against what is missing or broken, and defines the phased plan, VM checks, and rollback rules required before turning `REMOTE_DESKTOP` on by default.

## 1. Required D-Bus interface (`org.freedesktop.impl.portal.RemoteDesktop`)

Signatures below come from `/usr/share/dbus-1/interfaces/org.freedesktop.impl.portal.RemoteDesktop.xml`, `org.freedesktop.impl.portal.ScreenCast.xml`, `org.freedesktop.impl.portal.Session.xml`, and `org.freedesktop.impl.portal.Request.xml` (`xdg-desktop-portal 1.22.1-2`). Client requirements come from inspecting the installed RustDesk `1.5.0-1` library (`/usr/share/rustdesk/lib/librustdesk.so`).

### Properties

| Interface | Property | Type | Value / meaning |
| :--- | :--- | :--- | :--- |
| `org.freedesktop.impl.portal.RemoteDesktop` | `AvailableDeviceTypes` | `u` | Bitmask: `1` KEYBOARD, `2` POINTER, `4` TOUCHSCREEN. Infynitae needs `3` (keyboard + pointer). |
| `org.freedesktop.impl.portal.RemoteDesktop` | `version` | `u` | `1` for basic input; `2` adds `persist_mode`, `restore_data`, `clipboard_enabled`, and `ConnectToEIS`. |
| `org.freedesktop.impl.portal.ScreenCast` | `AvailableSourceTypes` | `u` | Bitmask: `1` MONITOR, `2` WINDOW, `4` VIRTUAL. |
| `org.freedesktop.impl.portal.ScreenCast` | `AvailableCursorModes` | `u` | Bitmask: `1` Hidden, `2` Embedded, `4` Metadata. |
| `org.freedesktop.impl.portal.ScreenCast` | `version` | `u` | `3` (current) lacks restore tokens; `4` adds `persist_mode`/`restore_data`; `5` adds `mapping_id`. |
| `org.freedesktop.impl.portal.Session` | `version` | `u` | `1`. Exported on each `session_handle` path with method `Close()` and signal `Closed()`. |

### Methods

All session lifecycle methods return `(response: u, results: a{sv})` where `response` is `0` (success), `1` (user cancelled), or `2` (other failure). `Notify*` methods return empty replies. Only `org.freedesktop.portal.Desktop` (checked via `org.freedesktop.DBus.GetNameOwner`) may invoke backend methods; any other caller receives `org.freedesktop.DBus.Error.AccessDenied`.

| Method | In signature | Out signature | Role in RustDesk |
| :--- | :--- | :--- | :--- |
| `RemoteDesktop.CreateSession` | `(o handle, o session_handle, s app_id, a{sv} options)` | `(u response, a{sv} results)` | Creates the session object and exports `org.freedesktop.impl.portal.Session` at `session_handle`. |
| `RemoteDesktop.SelectDevices` | `(o handle, o session_handle, s app_id, a{sv} options)` | `(u response, a{sv} results)` | Requests device bitmask via `options["types"]` (`u`, default all). In v2, also carries `persist_mode` (`u`: `0` none, `1` app lifetime, `2` until revoked) and `restore_data` (`(suv)`). |
| `ScreenCast.SelectSources` | `(o handle, o session_handle, s app_id, a{sv} options)` | `(u response, a{sv} results)` | Attaches screen capture to the same `session_handle`. Reads `types` (`u`), `multiple` (`b`), `cursor_mode` (`u`). Per `org.freedesktop.portal.ScreenCast.xml:124-140`, `persist_mode` and `restore_token` on combined sessions live on `RemoteDesktop.SelectDevices`, never `ScreenCast.SelectSources`. |
| `RemoteDesktop.Start` | `(o handle, o session_handle, s app_id, s parent_window, a{sv} options)` | `(u response, a{sv} results)` | Runs user consent and source selection, creates virtual devices and PipeWire streams, and returns `results["devices"]` (`u`) plus `results["streams"]` (`a(ua{sv})`, each `(node_id, {position: (ii), size: (ii), source_type: u})`). In v2, also returns `restore_data` (`(suv)`) when persisted. |
| `NotifyPointerMotion` | `(o session_handle, a{sv} options, d dx, d dy)` | `()` | Relative pointer delta in logical stream coordinates. Called by `librustdesk.so`. |
| `NotifyPointerMotionAbsolute` | `(o session_handle, a{sv} options, u stream, d x, d y)` | `()` | Absolute pointer coordinate `(x, y)` inside the logical space of PipeWire node `stream`. Called by `librustdesk.so`. |
| `NotifyPointerButton` | `(o session_handle, a{sv} options, i button, u state)` | `()` | Linux evdev button code (`BTN_LEFT = 0x110`, etc.); `state` `0` released, `1` pressed. Called by `librustdesk.so`. |
| `NotifyPointerAxis` | `(o session_handle, a{sv} options, d dx, d dy)` | `()` | Continuous scroll delta; optional `options["finish"]` (`b`). Called by `librustdesk.so`. |
| `NotifyPointerAxisDiscrete` | `(o session_handle, a{sv} options, u axis, i steps)` | `()` | Discrete wheel steps (`axis`: `0` vertical, `1` horizontal). Not present in `librustdesk.so` `1.5.0-1`; used by other portal clients. |
| `NotifyKeyboardKeycode` | `(o session_handle, a{sv} options, i keycode, u state)` | `()` | Linux evdev keycode (`state`: `0` released, `1` pressed). Called by `librustdesk.so`. |
| `NotifyKeyboardKeysym` | `(o session_handle, a{sv} options, i keysym, u state)` | `()` | XKB keysym (`state`: `0` released, `1` pressed). Called by `librustdesk.so` (`send_keysym` / `input_text_wayland`). |
| `Request.Close` | `()` on `handle` | `()` | Aborts an in-flight `Start` dialog when `xdg-desktop-portal` cancels the request. |

`librustdesk.so` `1.5.0-1` does not reference `ConnectToEIS` or `NotifyTouch*`; it uses D-Bus `NotifyPointer*` and `NotifyKeyboard*` for input when a RemoteDesktop session is active, and falls back to `/dev/uinput` otherwise.

### Combined ScreenCast + RemoteDesktop session flow

RustDesk executes five ordered stages (`wl-stage:` in `librustdesk.so`):

1. `create-session`: client calls `org.freedesktop.portal.RemoteDesktop.CreateSession` -> frontend forwards `RemoteDesktop.CreateSession` to backend -> backend registers `org.freedesktop.impl.portal.Session` on `session_handle`.
2. `select-devices`: client calls `org.freedesktop.portal.RemoteDesktop.SelectDevices` (`types = 3`, optionally `persist_mode` + `restore_token` on v2) -> frontend forwards `RemoteDesktop.SelectDevices` to backend.
3. `select-sources`: client calls `org.freedesktop.portal.ScreenCast.SelectSources` using the same `session_handle` (`types = 1`, `multiple`, `cursor_mode`) -> frontend forwards `ScreenCast.SelectSources` to the same backend.
4. `Start`: client calls `org.freedesktop.portal.RemoteDesktop.Start` (never `ScreenCast.Start`, which must reject remote-desktop sessions) -> backend obtains consent, selects output(s), starts `ext-image-copy-capture` + PipeWire streams, creates virtual pointer(s) and keyboard, and returns `devices` and `streams` (plus `restore_data` in v2).
5. `open-pipewire-remote`: client calls `org.freedesktop.portal.ScreenCast.OpenPipeWireRemote` on `session_handle` -> handled directly by `xdg-desktop-portal` to pass a PipeWire fd; client links to each stream node ID in `streams` and sends `Notify*` calls on `RemoteDesktop` until `Session.Close` or `Session::Closed`.

## 2. Current state vs gaps

### Already implemented

**Portal backend (`live/portal/`):**

- `live/portal/infynitae-portal.c:736` initializes `remote_desktop_init(connection, OBJECT_PATH)` alongside `GlobalShortcuts`, `Screenshot` (`line 737`), `FileChooser` (`line 738`), and `Settings` (`line 740`). `live/build-helpers.sh:55-61` compiles `remote-desktop.c`, `screencast.c`, `wlr-virtual-pointer-protocol.c`, `virtual-keyboard-protocol.c`, and `xdg-output-protocol.c` into `infynitae-portal`.
- `live/portal/remote-desktop.c:42-151,764-891` registers `org.freedesktop.impl.portal.RemoteDesktop` (v1, `AvailableDeviceTypes = 3`), `org.freedesktop.impl.portal.ScreenCast` (v3, `AvailableSourceTypes = 3`, `AvailableCursorModes = 3`), and per-session `org.freedesktop.impl.portal.Session`.
- `live/portal/remote-desktop.c:749-771` enforces caller check via `from_portal()`.
- Combined session routing is wired: `RemoteDesktop.CreateSession` sets `s->remote = TRUE` (`lines 799-802`), `ScreenCast.SelectSources` attaches `s->cast` (`lines 832-838`), `ScreenCast.Start` rejects `s->remote` (`line 840`), and `RemoteDesktop.Start` runs consent (`live/remote/remote-desktop-ask`, `lines 615-635`), starts `s->cast` (`lines 568-579`), stores stream geometry (`keep_streams`, `lines 454-467`), creates virtual devices (`devices_create`, `lines 421-451`), and replies with `devices` and `streams` (`lines 469-490`).
- `live/portal/remote-desktop.c:662-734` implements `NotifyPointerMotion`, `NotifyPointerMotionAbsolute`, `NotifyPointerButton`, `NotifyPointerAxis` (including `finish`), `NotifyPointerAxisDiscrete`, `NotifyKeyboardKeycode`, and `NotifyKeyboardKeysym` over `zwlr_virtual_pointer_v1` (v2) and `zwp_virtual_keyboard_v1` (v1).
- `live/portal/screencast.c:1-834` implements native PipeWire streaming (`infynitae-screencast`, `BGRx`, linear `dmabuf` via GBM or `memfd` shm) from `ext_image_copy_capture_manager_v1`, with `learn_wayland_display()` (`lines 213-237`). `xdg-desktop-portal-wlr` is no longer called by `infynitae-portal` (removed in commit `e9d35b9`).

**Compositor (`crates/`):**

- `zwlr_virtual_pointer_manager_v1` (v2) is implemented in `crates/infynitae-wayland/src/virtual_input.rs:60-84,327-503`: relative motion, output-bound and bounding-box absolute motion (`absolute_delta`, `lines 286-312`), buttons with held-button release on destroy (`lines 435-440,489-502`), axis and discrete `v120` scroll gathered until `frame` (`lines 441-483`), and journal entries (`lines 362-367`).
- `zwp_virtual_keyboard_manager_v1` (v1) is implemented in `crates/infynitae-wayland/src/input_method.rs:55-74,169-204,285-352` and `crates/infynitae-wayland/src/virtual_input.rs:88-138,221-244`: virtual keyboards that upload the seat's XKB keymap (`is_seat_keymap`, `lines 230-244`) route evdev keys into Core (`VirtualInput::Key`, `sync_seat_key` adds XKB `+8` at `crates/infynitae-wayland/src/lib.rs:2119`), so compositor shortcuts work and held keys release on disconnect (`lines 130-137`).
- Lock-screen isolation: while `state.is_locked()`, virtual pointer events return `None` (`virtual_input.rs:255-257`) and virtual keyboard presses are dropped while allowing already-held keys to release (`virtual_input.rs:115-120`, `input_method.rs:329-331`).
- Capability gate: both globals require `Capability::Input` (`ALLOW_INPUT`, `crates/infynitae-wayland/src/trust.rs:37,67,87`). `infynitae-portal` is an always-allowed built-in helper for `Capture`, `Input`, and `Windows` (`trust.rs:115,117,119`).
- All three backends drain `take_virtual_input()`: DRM (`crates/infynitae-backend-drm/src/input.rs:8-31,455-474`, wakes DPMS and skips VT switching), Winit (`crates/infynitae-backend-winit/src/lib.rs:151-185`), and Headless (`crates/infynitae-backend-headless/src/lib.rs:507-530`, covered by 8 tests in `crates/infynitae-backend-headless/tests/t1_virtual_input.rs`).
- Shell IPC (`crates/infynitae-ipc/src/protocol.rs`) has no input-injection commands and needs none; Wayland virtual input protocols already cover the boundary.

**Routing and session scripts:**

- `live/env.sh:160-172,221-237` writes `~/.local/share/xdg-desktop-portal/portals/infynitae.portal` and `~/.config/xdg-desktop-portal/infynitae-portals.conf` only on content change. With `REMOTE_DESKTOP=false`, `infynitae-portals.conf` keeps `org.freedesktop.impl.portal.RemoteDesktop=wlr`; with `REMOTE_DESKTOP=true`, it sets `org.freedesktop.impl.portal.RemoteDesktop=infynitae` and adds `org.freedesktop.impl.portal.RemoteDesktop;` to `infynitae.portal`. Since PR #171 (`e9d35b9`), an installed `infynitae-portal` containing `infynitae-screencast` already routes `ScreenCast` and `Screenshot` to `infynitae` and sets `default=gtk` (older binaries retain `default=gtk;wlr` and `Screenshot=wlr`).
- `live/infynitae-reload:215-238` restarts `xdg-desktop-portal.service` when either routing file is newer than `ActiveEnterTimestamp`, then restarts `infynitae-portal`.
- `live/session.sh:159-164` restarts a failed `xdg-desktop-portal-wlr.service` only while `DEFAULT_BACKEND` contains `wlr`; `live/session.sh:378-382` restarts `rustdesk.service` once Wayland is active using `live/remote/50-infynitae-rustdesk.rules` (installed by `live/install-lib.sh:717-719`).

### Missing or defective

1. **Wayland display discovery and reconnect (`live/portal/remote-desktop.c:266-292`, `live/portal/screencast.c:166-172`):** `remote-desktop.c:wl_ready()` calls `wl_display_connect(NULL)` without `learn_wayland_display()`. If `infynitae-portal` starts before the compositor (the normal session order, noted in `screencast.c:210-212`) and an input-only or early RemoteDesktop session connects before `screencast.c:ready()`, `wl_ready()` fails with `no Wayland display`. On compositor disconnect, both `wl_readable()` handlers remove the FD source without resetting `wl = NULL` or clearing globals, leaving stale handles.
2. **Chooser checkout path (`live/portal/screencast.c:805`, `live/screenshare-chooser:17`):** `cast_start()` hardcodes `$HOME/infynitae/live/screenshare-chooser` instead of reading `~/.config/infynitae/checkout` (as `remote-desktop.c:603-613` does), and `screenshare-chooser` hardcodes `$HOME/infynitae/live/config.sh`. Installs from another checkout path fail at source selection.
3. **Consent prompt dependency (`live/remote/remote-desktop-ask:11`, `live/remote/screenshare-ask:16`):** Both scripts default `PICKER` to `fuzzel --dmenu` and do not check `infynitae-edge ask` (unlike `live/screenshare-chooser:41-67`). On a session without `fuzzel` and with `MENU_PICKER` unset, every request is denied silently.
4. **No `Request.Close` cancellation and duplicate-`Start` race (`live/portal/remote-desktop.c:42-151,568-635,809-821`):** Unlike `live/portal/file-chooser.c:63-100`, `remote-desktop.c` does not export `org.freedesktop.impl.portal.Request` on `handle`. If RustDesk times out or closes while `remote-desktop-ask` is waiting, the prompt stays open. Because `s->starting` is set only inside `start_after_consent()` (`line 571`), a second `Start` arriving while `remote-desktop-ask` is open passes `!s->starting` (`line 810`) and spawns a concurrent prompt.
5. **Unattended reconnect / restore tokens (`live/portal/remote-desktop.c:503-521,803-808,860,868`):** `RemoteDesktop.version` is `1` and `ScreenCast.version` is `3`, so `persist_mode` and `restore_data` (`(suv)`) are unsupported. Native RustDesk runs unsandboxed (`app_id == ""`), so `rememberable()` (`line 503`) returns `FALSE` and `remote-desktop-allowed` never applies. Every reconnect therefore prompts interactively, blocking unattended RustDesk sessions.
6. **Multi-monitor selection and stream-to-output matching (`live/portal/screencast.c:663-669,756-782`, `live/portal/remote-desktop.c:428-436,670-680`):**
   - `cast_select()` ignores `options["multiple"]`, and `chosen()` parses only one `Monitor:` or `Window:` line. Multi-monitor RustDesk hosts cannot stream all outputs at once.
   - `devices_create()` matches streams to `wl_output` solely by `o->x == st->x && o->y == st->y` (`line 430`). A window stream (`x = 0, y = 0`) collides with the monitor at `(0, 0)`, and live output layout/scale reloads desynchronize cached `Output` coordinates if `xdg_output` updates are not re-matched.
   - `NotifyPointerMotionAbsolute` (`lines 676-677`) truncates `double x, y` to `uint32_t` before calling `zwlr_virtual_pointer_v1_motion_absolute`, losing subpixel precision. Also `cast_report()` (`screencast.c:707-708`) sends `size` (logical px) without `logical_size`; `librustdesk.so` logs `"missing logical_size; falling back to physical size"` and tries `xrandr`/`kscreen-doctor`/Mutter workarounds when `logical_size` is absent on scaled displays.
7. **Live keymap reload desync (`crates/infynitae-wayland/src/lib.rs:1811-1829`, `live/portal/remote-desktop.c:198-215,438-448`):** When `XKB_DEFAULT_LAYOUT` changes live, `WaylandState::set_keymap_names()` updates `virtual_input.seat_keymap` and sends a new `wl_keyboard.keymap`. `remote-desktop.c:kb_keymap()` refreshes `keymap_text` and `xkb_keymap`, but does not re-send `zwp_virtual_keyboard_v1_keymap()` to open `rd_sessions`. Active sessions then use the new `xkb_keymap` in `keysym_to_key()` while the compositor still holds the old virtual keyboard keymap.
8. **`NotifyKeyboardKeysym` and `NotifyKeyboardKeycode` edge cases (`live/portal/remote-desktop.c:640-660,714-731`):**
   - `keysym_to_key()` searches only layout group `0` and levels `0..1`. Non-US secondary layouts (e.g. `XKB_DEFAULT_LAYOUT="us,ru"`), AltGr levels (`2..3`), and Unicode keysyms (`0x01000000 | cp`) fail to type.
   - On level-1 keysyms (`lines 725-729`), releasing a keysym unconditionally releases `KEY_LEFTSHIFT` (`42`), dropping Shift if the remote user is physically holding Shift.
   - `NotifyKeyboardKeycode` (`line 718`) casts signed `gint32 key` to `uint32_t` without rejecting negative values.
9. **Automated portal and VM tests (`tools/test-portal-screencast`, `tools/vm-edge/pscreencast.py`):** No `tools/test-*` script exercises `org.freedesktop.impl.portal.RemoteDesktop` (properties, `AccessDenied`, `CreateSession`/`SelectDevices`/`Start`, combined session, or `Notify*`). No `tools/vm-edge/` script verifies `REMOTE_DESKTOP=true` or RustDesk in the VM.

## 3. Phased implementation plan

`REMOTE_DESKTOP` remains `"false"` (`config/config:764`) and `org.freedesktop.impl.portal.RemoteDesktop=wlr` remains the default fallback in `live/env.sh:160,231` through Phases 1-4. Users who do not opt in keep the current ScreenCast + RustDesk `/dev/uinput` behavior (and older portal binaries keep `default=gtk;wlr`). Flipping the default happens only in Phase 5 after every VM check passes.

### Phase 1: Correctness and lifecycle fixes in `live/portal/`

- Share `learn_wayland_display()` (or a single Wayland helper) between `screencast.c` and `remote-desktop.c`, and reset Wayland globals and `wl = NULL` on `wl_display_dispatch() < 0` so a compositor restart recovers on the next session.
- Replace hardcoded `~/infynitae` in `live/portal/screencast.c:805` and `live/screenshare-chooser:17` with `checkout_dir()` / `~/.config/infynitae/checkout`.
- Register `org.freedesktop.impl.portal.Request` (`Close`) on `handle` in `remote-desktop.c` (following `live/portal/file-chooser.c:63-100`), mark the session as starting before `ask()` so duplicate `Start` calls return `2`, and kill pending `ask`/`chooser` subprocesses on `Request.Close` or `Session.Close`.
- Update `live/remote/remote-desktop-ask` (and `screenshare-ask`) to prefer `infynitae-edge ask` when `MENU_PICKER` is unset and fall back to `fuzzel --dmenu`.
- Reject negative `keycode` in `NotifyKeyboardKeycode`, bind `st->pointer` by `wl_output` identity (connector name or `wl_output*` passed from `screencast.c`) instead of `(x, y)` comparison, and scale `NotifyPointerMotionAbsolute` with a fixed denominator (e.g., `65535`) to preserve fractional precision.

### Phase 2: Keyboard fidelity and live reload sync

- When `kb_keymap()` receives a new seat keymap in `live/portal/remote-desktop.c:198-215`, re-upload `zwp_virtual_keyboard_v1_keymap()` on every active `rd_sessions` keyboard so live layout changes stay in sync with `WaylandState::set_keymap_names()`.
- Extend `keysym_to_key()` to track the seat's active layout group (from `wl_keyboard.modifiers`) and check levels `0..3` (synthesizing Level3/AltGr when needed), track whether `KEY_LEFTSHIFT` was pressed by the portal vs the remote client before releasing it, and handle keysyms outside the keymap (via a temporary XKB map or a documented fallback).
- Add a compositor unit/headless test in `crates/infynitae-backend-headless/tests/t1_virtual_input.rs` verifying that re-uploading the updated seat keymap after `set_keymap_names()` keeps seat-keyboard routing active.

### Phase 3: Multi-monitor streams and RemoteDesktop v2 restore tokens

- Honor `multiple: true` in `live/portal/screencast.c:cast_select()` and allow `screenshare-chooser` / `cast_start()` to return all selected monitors when requested by a RemoteDesktop session.
- Decide with the owner whether unattended native RustDesk should use portal v2 `persist_mode=2` / `restore_data` (`(suv)` stored by `xdg-desktop-portal` permission store, with vendor `"INFYNITAE"` and version `1`) or remain prompt-per-connection for unsandboxed apps (`docs/SECURITY.md:69-73`). If approved:
  - Bump `RemoteDesktop.version` to `2`, accept `persist_mode` and `restore_data` in `SelectDevices`, validate restored outputs/devices on `Start`, and return `restore_data` in `Start` results.
  - Keep revocation explicit: deleting `~/.local/state/infynitae/remote-desktop-allowed` or turning `REMOTE_DESKTOP="false"` + `infynitae-reload portal` immediately invalidates portal access.
- Verify whether RustDesk needs `logical_size` alongside `size` on HiDPI (`OUTPUT_SCALE != 1.0`) streams in the VM and add it only if `librustdesk` mis-scales pointer coordinates without it.

### Phase 4: Automated host-isolated tests and VM verification suite

- Add `tools/test-portal-remote-desktop` (run inside `safe-run` on a private `dbus-run-session`):
  - Verifies `AvailableDeviceTypes == 3`, `version`, `AccessDenied` for non-portal senders, `CreateSession` -> `SelectDevices` -> `Start` (deny returns `1`, cancel via `Request.Close` terminates `remote-desktop-ask`), duplicate `Start` rejection, and `ScreenCast.Start` rejection on a RemoteDesktop session.
- Add `tools/vm-edge/premote-desktop.py` (modeled on `tools/vm-edge/pscreencast.py`):
  - Runs in the test VM with `REMOTE_DESKTOP="true"` and `infynitae-reload portal`, exercising combined `RemoteDesktop` + `ScreenCast` through the real `xdg-desktop-portal`, PipeWire video reception, `NotifyPointerMotion`, `NotifyPointerMotionAbsolute`, `NotifyPointerButton`, `NotifyPointerAxis`, `NotifyKeyboardKeycode`, `NotifyKeyboardKeysym`, compositor shortcut (`Super` + drag), and lock-screen input blocking.

### Phase 5: Default switch gate

- Only after Phases 1-4 and the RustDesk VM checks below pass on a clean VM snapshot, consider switching `REMOTE_DESKTOP` default or exposing a guided opt-in in Settings -> Privacy (`live/edge-apps/src/cards/settings_privacy.rs:83`).

## 4. VM verification checks (with RustDesk)

Run inside the test VM (`~/.cache/infynitae-vm/run/`) with `infynitae-portal` built from the branch, `REMOTE_DESKTOP="true"`, `infynitae-reload portal`, and RustDesk (`rustdesk.service` active and restarted by `live/session.sh:378-382`):

1. **Portal routing check:** `~/.config/xdg-desktop-portal/infynitae-portals.conf` contains `org.freedesktop.impl.portal.RemoteDesktop=infynitae`, `~/.local/share/xdg-desktop-portal/portals/infynitae.portal` lists `org.freedesktop.impl.portal.RemoteDesktop;`, and `xdg-desktop-portal.service` was restarted after the file mtime. `pgrep -fa xdg-desktop-portal-wlr` returns nothing.
2. **RustDesk handshake check:** Connect a RustDesk client to the VM host. Confirm the consent prompt opens (no silent deny), approving starts one PipeWire stream, video frames render without `BGRx` size mismatch errors, and `infynitae msg journal` records `virtual-pointer`, `virtual-keyboard`, and `capture-start` for `infynitae-portal`.
3. **Pointer accuracy (1x and scaled output):** Move cursor via relative and absolute motion across all four corners and click inside a terminal window at `OUTPUT_SCALE="1.0"` and `OUTPUT_SCALE="1.5"`; verify hit coordinates match within 2 logical px and scroll (`NotifyPointerAxis`) moves in the expected direction.
4. **Keyboard and shortcut check:** Type lowercase, uppercase (`Shift`), symbols, and non-ASCII text (both `NotifyKeyboardKeycode` and `NotifyKeyboardKeysym`), switch layout live (`XKB_DEFAULT_LAYOUT="us,de"`) mid-session and keep typing, and verify `Super` + drag pans/moves a window.
5. **Multi-monitor check (if Phase 3 enabled):** Configure two outputs in the VM, connect RustDesk, and verify cursor clicks land on the targeted output with no `(0, 0)` collision.
6. **Lock-screen and privacy check:** Lock the session (`infynitae msg lock`) while RustDesk is connected; verify remote pointer movement and keystrokes do not reach the lock screen (`crates/infynitae-wayland/src/virtual_input.rs:115-120,255-257`) and private windows (`PRIVACY_APPS`) stay omitted from the stream.
7. **Disconnect and cancel cleanup:** Cancel a connection while the consent dialog is open (verify dialog exits and no orphan process remains). Disconnect an active RustDesk session while holding a mouse button and modifier key (verify both release with no stuck buttons or keys, and `Session.Close` frees PipeWire streams and virtual devices).
8. **Fallback parity check:** Set `REMOTE_DESKTOP="false"`, run `infynitae-reload portal`, reconnect RustDesk, and confirm the default fallback (`RemoteDesktop=wlr`, RustDesk `/dev/uinput` + `ScreenCast=infynitae`) still works.

## 5. Rollback criteria

Keep `REMOTE_DESKTOP="false"` as default (or immediately revert it to `"false"` and run `infynitae-reload portal`) if any of the following occur:

- Any check in Section 4 fails on the VM or on real hardware (missing consent dialog, video handshake failure, pointer offset > 2 logical px on scaled or multi-monitor outputs, dropped/stuck keys or buttons, or broken typing after live layout change).
- Any input from a remote session reaches the lock screen while locked, or a `PRIVACY_APPS` window appears in a RemoteDesktop stream.
- `infynitae-portal` crashes, leaks PipeWire streams/virtual devices after `Session.Close`, or fails to recover after a compositor restart.
- `xdg-desktop-portal` restart during `infynitae-reload portal` breaks active `ScreenCast`, `Screenshot`, `GlobalShortcuts`, `Settings`, or `FileChooser` portals.

Rollback procedure for any machine:

1. Set `REMOTE_DESKTOP="false"` in `~/.config/infynitae/config`.
2. Run `infynitae-reload portal` (rewrites `infynitae-portals.conf` with `org.freedesktop.impl.portal.RemoteDesktop=wlr`, removes `RemoteDesktop` from `infynitae.portal`, restarts `xdg-desktop-portal.service` and `infynitae-portal`).
3. If the portal binary itself regressed, run `infynitae-update --rollback` (`docs/RECOVERY.md`) to restore `~/.local/bin/infynitae-portal.previous`.
