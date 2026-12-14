# Verification of the 2026-12-09 optimizations (#273, #274, #275)

Audit of the seven performance and memory changes merged on 2026-12-09 against `HEAD` at `af795f0`:

- `#273` (`044137d`, parent `d497f2a`): `live/env.sh` and `live/session.sh`
- `#274` (`3f1cb29`, parent `044137d`): `live/portal/remote-desktop.c` and `live/wallpaper/infynitae-wallpaper.c`
- `#275` (`8c385ce`, parent `6c35c01`): `live/edge-apps/src/icons.rs`

Every measurement ran with `nice -n 19`, `env -u WAYLAND_DISPLAY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS`, a throwaway `HOME` and `XDG_RUNTIME_DIR`, and no access to the host desktop or session bus. Spread is reported as interquartile range (IQR) and min-max across at least 30 runs.

## Summary

| Change | Old number | New number (at `af795f0` / after fix) | Verdict | Evidence |
|---|---|---|---|---|
| `#273` `live/env.sh`: `localectl status` captured once | 9.014 ms median (IQR 0.123 ms, n=100, cold `env.sh`) | 9.228 ms median (IQR 0.129 ms) at `af795f0` (+0.215 ms); 9.223 ms vs 9.420 ms after revert (n=50) | **reverted** | Old ran `localectl` and `awk` in parallel across 3 pipelines; `#273` serialized `localectl` ahead of 3 `printf \| awk` subshells. Restored old code (`fc0c8fd`). |
| `#273` `live/env.sh`: `INFYNITAE_PORTAL_HAS_SCREENCAST` cached in env | 4.482 ms median (IQR 0.305 ms, n=50, 207 KB ELF) | 3.545 ms (IQR 0.152 ms) at `af795f0` (-0.936 ms, hit only); 3.601 ms hit / 3.572 ms neg-hit after fix (n=50) | **fixed** | Env-var cache went stale on rollback, binary removal, and `HOME` switch because the compositor kept `=1`. Replaced with mtime-matched runtime stamp (`c9556f3`); test in `tools/test-env`. |
| `#273` `live/env.sh`: skip `~/.Xauthority` `ln -sf` when `-ef` | 4.134 ms median (IQR 0.228 ms, n=50, warm `env.sh`) | 3.587 ms median (IQR 0.144 ms, n=50, -0.547 ms) | **keep** | Saves 0.55 ms per `Super+key` and removes a non-atomic `unlink`+`symlink` window. Broken links are repaired; real files stay untouched. |
| `#273` `live/session.sh`: `rustdesk.service` restart in background | 222.351 ms median (IQR 2.810 ms, n=30, 200 ms stub restart); 18.125 ms inactive (n=50) | 19.207 ms stdout=`/dev/null` (IQR 1.824 ms); 219.862 ms stdout piped at `af795f0`; 20.570 ms stdout piped after fix (n=30) | **fixed** (plus VM check) | Background subshell kept stdin/stdout open, blocking piped callers for the full restart. Added `</dev/null >/dev/null` (`0d6a0ff`); test in `tools/test-session`. Real `rustdesk.service` + autostart ordering needs VM. |
| `#274` `live/portal/remote-desktop.c`: cached `org.freedesktop.portal.Desktop` owner | 57.802 ms / 1000 direct calls (IQR 1.952 ms, n=50); 19.545 ms / 200 D-Bus motion events (IQR 0.303 ms, n=35) | 0.005 ms direct / 9.481 ms E2E at `af795f0`; 0.003 ms direct (n=50) / 7.705 ms E2E (n=35) after fix | **fixed** (plus VM check) | Cuts `from_portal` from 57.8 us to 0.003 us and halves E2E motion latency. Re-init left stale `portal_owner` and leaked the prior watch; fixed (`abba2fc`) with `unit_portal_owner` test. |
| `#274` `live/wallpaper/infynitae-wallpaper.c`: `munmap` SHM buffer after draw | 1080p: client VmRSS 23018 KB, VmPTE 152 KB, combined dPss 10934.5 KB; 4K: VmRSS 47322 KB, VmPTE 202 KB, combined dPss 35240.0 KB (n=30) | 1080p: client VmRSS 14888 KB (-8130 KB), VmPTE 140 KB (-12 KB), combined dPss 10934.5 KB (0 KB); 4K: VmRSS 14936 KB (-32386 KB), VmPTE 140 KB (-62 KB), combined dPss 35235.0 KB (-5 KB) (n=30) | **keep** (plus VM check) | Safe under ASan across render, resize, scale, parallax, and hotplug. Frees client RSS accounting and 12-62 KB of page tables; combined physical SHM RAM is unchanged while `wl_buffer` stays alive in Smithay. |
| `#275` `live/edge-apps/src/icons.rs`: `Weak<DecodedImage>` in `DECODED_SURFACES` | 10 decodes, 1000/1000 hits; 200 evicted 256x256: dVmRSS 104826 KB (IQR 120 KB), 200/200 alive; 300 cycled peak dVmRSS 134014 KB; 0/200 live survive 256 cap (n=30) | 10 decodes, 1000/1000 hits; 200 evicted 256x256: dVmRSS 52538 KB (IQR 124 KB, -49.9%), 0/200 alive; 300 cycled peak dVmRSS 66982 KB (-50.0%); 200/200 live survive 256 cap (n=30) | **keep** | Zero extra decodes or copies; hit latency 13.4 ns -> 14.5 ns (+1.1 ns). Halves resident memory on evicted bitmaps and stops wiping live surfaces at 256 entries. |

Combined full `live/env.sh` effect (`d497f2a` vs branch `HEAD` after `fc0c8fd` and `c9556f3`, n=50 alternating):

- Cold login (`XKB_DEFAULT_LAYOUT` unset): 10.407 ms (IQR 0.165 ms, 10.207-10.701 ms) -> 9.172 ms (IQR 0.158 ms, 8.943-9.496 ms), delta -1.235 ms (-11.9%).
- Warm `Super+key` (`XKB_DEFAULT_LAYOUT=us`, stamp files primed): 4.773 ms (IQR 0.111 ms, 4.667-5.095 ms) -> 3.497 ms (IQR 0.048 ms, 3.442-3.702 ms), delta -1.276 ms (-26.7%).

---

## 1. `#273` `live/env.sh`: `localectl status` parsed once

### Behaviour comparison

- **Old (`d497f2a`)**: When `XKB_DEFAULT_LAYOUT` is unset and `localectl` is on `PATH`, runs three separate pipelines: `localectl status 2>/dev/null | awk '/X11 Layout:/ {print $3}'`, then the same for `X11 Variant:` and `X11 Options:`.
- **New (`044137d` / `af795f0`)**: Captures `_SYS_LCTL=$(localectl status 2>/dev/null || true)`, then pipes `printf '%s\n' "$_SYS_LCTL"` into three `awk` calls (each ending with `; exit`), then runs `unset _SYS_LCTL`.
- **Inputs where they differ**:
  1. Synthetic output containing multiple `X11 Layout:`/`Variant:`/`Options:` lines: old printed all matches; new stops after the first (`exit`). Real `localectl status` emits at most one of each.
  2. If the system locale changes between the first and third `localectl` calls during login: old could mix fields; new reads one snapshot.
  3. When `XKB_DEFAULT_LAYOUT` is already set (every `Super+key` press after login, because `env.sh:126` exports it): neither runs `localectl`.

### Measurement

Isolated inside identical `live/env.sh` (`af795f0` with only the `localectl` block swapped), throwaway `HOME`/`XDG_RUNTIME_DIR`, real `localectl`, stubbed `systemctl`/`dbus-update-activation-environment`/`pgrep`/`gsettings`, `XKB_DEFAULT_LAYOUT` unset, alternating runs:

```sh
nice -n 19 env -u WAYLAND_DISPLAY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS \
  env -i HOME="$SB/home" PATH="$SB/stub:/usr/bin:/bin" XDG_RUNTIME_DIR="$SB/run" \
  INFYNITAE_ENV_TMP="$SB/tmp" WAYLAND_DISPLAY=wayland-9 DISPLAY=:9 \
  XAUTHORITY="$SB/run/infynitae-xauth" LIBSEAT_BACKEND=logind \
  INFYNITAE_SETTINGS_APPLIED=1 INFYNITAE_PORTAL_HAS_SCREENCAST=1 \
  INFYNITAE_PORTAL_HAS_SETTINGS=1 INFYNITAE_PORTAL_HAS_FILECHOOSER=1 \
  sh -c '. "<script>"'
```

- 100 alternating runs of `env.sh` (isolated block):
  - Old (`3 × localectl | awk`): median **9.014 ms**, IQR 0.123 ms, range 8.849-9.433 ms
  - New (`1 × localectl` + `3 × printf | awk`): median **9.228 ms**, IQR 0.129 ms, range 9.040-9.716 ms
  - Delta: **+0.215 ms** (new is slower by 1.7× IQR)
- Standalone block (50 runs each):
  - Single `localectl status`: median 2.256 ms (IQR 0.250 ms)
  - Old block: median 6.391 ms (IQR 0.328 ms, range 6.146-7.545 ms)
  - New block: median 6.344 ms (IQR 0.088 ms, range 6.207-6.615 ms)

Why: in the old code each pipeline overlapped `localectl` (~2.25 ms) and `awk` (~1.35 ms) in parallel. In the new code `localectl` finished serially before three `printf | awk` subshell pipelines ran one after another.

### Action taken

**Reverted** in commit `fc0c8fd`. Post-revert check against `af795f0` (50 alternating runs): 9.420 ms (IQR 0.359 ms) -> 9.223 ms (IQR 0.256 ms), delta -0.197 ms; `XKB_DEFAULT_LAYOUT=us`, `XKB_DEFAULT_OPTIONS=terminate:ctrl_alt_bksp` unchanged.

---

## 2. `#273` `live/env.sh`: `INFYNITAE_PORTAL_HAS_SCREENCAST` cached in the environment

### Behaviour comparison

- **Old (`d497f2a`)**: Runs `grep -qF infynitae-screencast "$HOME/.local/bin/infynitae-portal" 2>/dev/null` on every `env.sh` source (including every `Super+key` via `live/launch.sh`).
- **New (`044137d` / `af795f0`)**: Skips `grep` when `${INFYNITAE_PORTAL_HAS_SCREENCAST:-}` equals `"1"`; otherwise runs `grep` and exports `INFYNITAE_PORTAL_HAS_SCREENCAST="1"` if found.
- **Inputs where they differ**:
  1. **Portal rolled back during a session** (`infynitae-update --rollback` to a pre-screencast binary): `live/infynitae-session` sourced `env.sh` at login, so the compositor, every terminal, `launch.sh`, and `infynitae-reload` all inherit `INFYNITAE_PORTAL_HAS_SCREENCAST=1`. Even when `infynitae-reload portal` sources `env.sh`, the env var stays `"1"` and `env.sh` keeps writing `default=gtk` and `org.freedesktop.impl.portal.Screenshot=infynitae` to `infynitae-portals.conf` instead of `default=gtk;wlr` and `Screenshot=wlr`.
  2. **Portal binary removed during a session** (`rm ~/.local/bin/infynitae-portal`): same stale `"1"` routing to a missing binary.
  3. **`HOME` changed in a child shell or test** (such as `tools/test-env` section 5 run inside a live Infynitae session): inherited `INFYNITAE_PORTAL_HAS_SCREENCAST=1` overrides the new `$HOME/.local/bin/infynitae-portal`.
  4. **Portal upgraded during a session** (old binary without `infynitae-screencast` replaced by a new one): because `"0"` was not cached, `infynitae-reload portal` re-greps and updates the portal config, while the compositor's own environment keeps `INFYNITAE_PORTAL_HAS_SCREENCAST` unset so every `Super+key` keeps running `grep` until logout.
  5. **Older or missing portal**: because `"0"` is not cached, `#273` still runs `grep` every time with no speedup.

### Measurement

Compiled the real `infynitae-portal` binary (207 KB, `chmod 644` so `env.sh` cannot execute it) into the throwaway `$HOME/.local/bin/infynitae-portal`. Isolated inside identical `live/env.sh`, warm `Super+key` environment, 50 alternating runs:

- Cache HIT (portal has `infynitae-screencast`, `INFYNITAE_PORTAL_HAS_SCREENCAST=1`):
  - Old (`grep` every call): median **4.482 ms**, IQR 0.305 ms, range 4.276-5.201 ms
  - New (`af795f0` env var): median **3.545 ms**, IQR 0.152 ms, range 3.415-4.054 ms
  - Delta: **-0.936 ms (-20.9%)**
- Cache MISS (207 KB binary with `infynitae-screencast` scrubbed):
  - Old: median **4.376 ms**, IQR 0.196 ms, range 4.227-4.845 ms
  - New (`af795f0`): median **4.482 ms**, IQR 0.282 ms, range 4.285-5.052 ms (+0.106 ms, no speedup)

### Action taken

**Fixed** in commit `c9556f3`. `live/env.sh` then cached `1|<path>` or `0|<path>` in `$XDG_RUNTIME_DIR/infynitae-portal-screencast` with its mtime matched to `$HOME/.local/bin/infynitae-portal` via `touch -r` (written atomically via temp file + `mv -f` on miss only). Warm calls check `[ -f ]`, `! [ -nt ]`, `! [ -ot ]`, and `read` (all shell builtins, zero forks; `/bin/sh` compares nanosecond timestamps, verified 20/20 on rapid overwrites). Any rollback (older mtime), upgrade (newer mtime), removal (`[ -f ]` false), or `HOME` change (path mismatch) re-probes immediately even when the compositor still exports `INFYNITAE_PORTAL_HAS_SCREENCAST=1`.

Regression test added as section 11 in `tools/test-env`:
- Before fix: `FAIL rollback: stale INFYNITAE_PORTAL_HAS_SCREENCAST=1 kept org.freedesktop.impl.portal.Screenshot=infynitae`
- After fix: `PASS fix2 regression test`
- Post-fix benchmark (50 alternating runs):
  - Positive hit vs old: 4.444 ms (IQR 0.313 ms) -> **3.601 ms** (IQR 0.241 ms), delta **-0.843 ms (-19.0%)** (within 0.029 ms of `#273`'s stale env check)
  - Negative hit (older portal) vs old: 4.408 ms (IQR 0.215 ms) -> **3.572 ms** (IQR 0.147 ms), delta **-0.836 ms (-19.0%)**

### Follow-up in review: Settings and FileChooser had the same fault

Their answers were exported too, and "no" was kept as well: installing a portal or Files that
brings them changed nothing until logout. One stamp, `$XDG_RUNTIME_DIR/infynitae-portal-has`
(`<names> |<path>`), now holds all three answers; nothing is exported. The test covers the three
interfaces across first start, rollback, upgrade and removal, and fails on `af795f0`.

Warm `Super+key`, 60 alternating runs, separate `HOME` and runtime dir per version (bubblewrap):

| `live/env.sh` | median | IQR |
|---|---|---|
| `d497f2a` (before #273) | 5.117 ms | 0.117 ms |
| `af795f0` (stale answers) | 4.300 ms | 0.073 ms |
| one stamp | 4.359 ms | 0.088 ms |

---

## 3. `#273` `live/env.sh`: skip `~/.Xauthority` symlink step when already pointing to `$XAUTHORITY`

### Behaviour comparison

- **Old (`d497f2a`)**: Runs `ln -sf "$XAUTHORITY" "$HOME/.Xauthority"` on every `env.sh` source whenever `$XAUTHORITY != $HOME/.Xauthority` and `$HOME/.Xauthority` is a symlink or does not exist.
- **New (`044137d` / `af795f0`)**: Adds `! [ "$HOME/.Xauthority" -ef "$XAUTHORITY" ]`, skipping `ln -sf` when both paths resolve to the same `(st_dev, st_ino)`.
- **Inputs where they differ**:
  1. `$HOME/.Xauthority` is a symlink directly to `infynitae-xauth-<pid>-<n>` (what `crates/infynitae-wayland/src/xwayland.rs:351` creates) while `$XAUTHORITY` is `$XDG_RUNTIME_DIR/infynitae-xauth` pointing to that same file: old rewrote `$HOME/.Xauthority` to point to `$XDG_RUNTIME_DIR/infynitae-xauth`; new leaves it pointing directly to `infynitae-xauth-<pid>-<n>` (verified via `readlink`). This is safe: `xwayland.rs:339-353` updates both symlinks together on every new authority file, and if `env.sh:377` updates `infynitae-xauth` to a new file, the inode differs so `-ef` is false and line 382 updates `$HOME/.Xauthority`.
  2. Broken symlink at `$HOME/.Xauthority`: `stat` fails, so `-ef` is false and `ln -sf` repairs it (same as old).
  3. Regular file at `$HOME/.Xauthority` (another desktop's): `{ [ -L ] || [ ! -e ]; }` is false, so it is untouched (same as old).
  4. Steady state: new avoids spawning `ln` and avoids GNU `ln -sf`'s brief non-atomic `unlink`+`symlink` gap where concurrent X11 clients could hit `ENOENT`.

### Measurement

Isolated inside identical `live/env.sh`, warm `Super+key` environment with `~/.Xauthority -> $XDG_RUNTIME_DIR/infynitae-xauth -> infynitae-xauth-1234-9`, 50 alternating runs:

- Old (`ln -sf` every call): median **4.134 ms**, IQR 0.228 ms, range 3.924-4.730 ms
- New (`! [ -ef ]` skip): median **3.587 ms**, IQR 0.144 ms, range 3.397-4.223 ms
- Delta: **-0.547 ms (-13.2%)**

### Action taken

**Keep** (unchanged).

---

## 4. `#273` `live/session.sh`: `rustdesk.service` restart in background

### Behaviour comparison

- **Old (`d497f2a`)**: If `systemctl is-active --quiet rustdesk.service` succeeds, runs `systemctl restart --no-ask-password rustdesk.service` synchronously and appends a timestamp line to `$XDG_STATE_HOME/infynitae/rustdesk.log` before proceeding to `autostart.sh`, `xdg-autostart`, `infynitae-restore`, and `START_TERMINAL`.
- **New (`044137d` / `af795f0`)**: Runs the `systemctl restart` and log write inside `( ... ) &`.
- **Inputs where they differ**:
  1. **`rustdesk.service` inactive**: `systemctl is-active` still runs synchronously in both; no behaviour or speed difference.
  2. **`rustdesk.service` active and caller pipes `session.sh` stdout**: `( ... ) &` did not close stdout or stdin (unlike every other background job in `session.sh`). Any caller capturing `session.sh` stdout blocked until `systemctl restart` exited.
  3. **Downstream ordering**: `autostart.sh`, `xdg-autostart`, `infynitae-restore`, and `START_TERMINAL` now start before `systemctl restart rustdesk.service` completes (verified via marker file: old saw `AFTER`, new saw `BEFORE`). If a user autostart entry or restored session launches a RustDesk GUI/tray client, it can race with the daemon restart. Standard RustDesk installs spawn the tray from `rustdesk.service` itself, so backgrounding prevents multi-second login stalls when the service is active.

### Measurement

Isolated sandbox (`HOME`, `XDG_RUNTIME_DIR`, stubbed `env.sh`, `config.sh`, `xdg-autostart`, `systemctl`, and helper binaries; `START_TERMINAL=false`):

```sh
nice -n 19 env -u WAYLAND_DISPLAY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS \
  env -i HOME="$SB/home" PATH="$SB/stub:/usr/bin:/bin" XDG_RUNTIME_DIR="$SB/run" \
  WAYLAND_DISPLAY=wayland-test START_TERMINAL=false START_LOCKED=0 \
  ENABLE_EDGE=false POLKIT_AGENT=none AUTOMOUNT=false LOCK_WHEN_AWAY=false \
  AUTO_ROTATE=false NOTIFICATIONS=none CLIPBOARD_PERSIST=false \
  CLIPBOARD_HISTORY=false SESSION_RESTORE=false sh "<session.sh>"
```

- `rustdesk.service` inactive (50 alternating runs):
  - Old (`d497f2a`): median **18.125 ms**, IQR 1.263 ms, range 16.719-21.228 ms
  - New (`af795f0`): median **17.634 ms**, IQR 0.765 ms, range 16.535-21.107 ms (-0.491 ms)
- `rustdesk.service` active (stub `systemctl restart` sleeps 200 ms), stdout `/dev/null` (30 alternating runs):
  - Old (`d497f2a`): median **222.351 ms**, IQR 2.810 ms, range 219.244-224.622 ms
  - New (`af795f0`): median **19.207 ms**, IQR 1.824 ms, range 16.882-22.282 ms
  - Delta: **-203.145 ms (-91.4%)**
- `rustdesk.service` active (200 ms stub restart), stdout **piped** (`subprocess.PIPE`, 30 runs):
  - New at `af795f0`: median **219.862 ms**, IQR 2.376 ms (still blocked!)
  - After fix (`0d6a0ff`): median **20.570 ms**, IQR 2.744 ms (**-199.292 ms / -90.6%**)

### Action taken

**Fixed** in commit `0d6a0ff` by adding `</dev/null >/dev/null` to the background subshell while keeping stderr and timestamp logging in `rustdesk.log`. Regression test added as section 12 in `tools/test-session`:
- Before fix (400 ms stub restart): `FAIL rustdesk background: capturing session.sh stdout blocked for 427ms (expected <250ms)`
- After fix: `PASS fix4 regression test (elapsed=27ms)`

Live `rustdesk.service` + polkit rule + autostart/restore behaviour is listed under VM checks below.

---

## 5. `#274` `live/portal/remote-desktop.c`: cache `org.freedesktop.portal.Desktop` owner

### Behaviour comparison

- **Old (`044137d`)**: Every call to `from_portal(c, sender)` (invoked on every `RemoteDesktop`, `ScreenCast`, `Screenshot`, and `FileChooser` D-Bus method call, including high-rate `NotifyPointerMotion` input events) makes a synchronous `GetNameOwner("org.freedesktop.portal.Desktop")` call with a 2000 ms timeout.
- **New (`3f1cb29` / `af795f0`)**: `remote_desktop_init` calls `g_bus_watch_name_on_connection(conn, "org.freedesktop.portal.Desktop", ...)` to maintain `portal_owner` and `portal_owner_known`. `from_portal` returns `portal_owner != NULL && g_strcmp0(portal_owner, sender) == 0` when `c == conn && portal_owner_known`, otherwise falls back to synchronous `GetNameOwner` and caches the returned owner when `c == conn`.
- **Inputs where they differ**:
  1. **Name not owned yet at the first event**: before the watch answers, `portal_owner_known` is `FALSE`, so `from_portal` calls `GetNameOwner`, receives `NULL` (`NameHasNoOwner`), and returns `FALSE` without locking in a stale value. Once the watch answers (`on_portal_vanished`), `portal_owner = NULL` and `portal_owner_known = TRUE`, so unauthorized callers are rejected with zero D-Bus traffic. Verified on `dbus-run-session`: 0 failures.
  2. **Events arriving before the watch answers (portal already owns the name)**: `from_portal` falls back to synchronous `GetNameOwner`, accepts the real portal and rejects others. Because `on_bus_acquired` runs `remote_desktop_init` before `g_bus_own_name` requests `org.freedesktop.impl.portal.desktop.infynitae`, the watch's `AddMatch` is processed by `dbus-daemon` before clients can address the well-known name. Verified over 50 zero-delay cold backend starts (`posix_spawn` + immediate `CreateSession` on bus appearance): 50/50 passed.
  3. **Portal restarted (release/disconnect + new owner, or `REPLACE_EXISTING` handover)**: `dbus-daemon` delivers `NameOwnerChanged` ahead of method calls sent by the new owner after `RequestName`, and GDBus dispatches both signals and method calls in FIFO order on the default `GMainContext`. Verified on `dbus-run-session`: 100 release/reacquire cycles, 100 single-process `REPLACE_EXISTING` cycles, 300 two-process `REPLACE_EXISTING` handovers, and 100 two-process disconnect/reconnect cycles all passed with 0 failures.
  4. **Direct `from_portal()` call without pumping `GMainContext` after ownership changes**: old queried the bus immediately and saw the new owner; new reads the cached value until the main loop dispatches `NameOwnerChanged`. In `infynitae-portal`, `from_portal` is only called inside GDBus `method_call` handlers dispatched by that same `GMainContext`.
  5. **`remote_desktop_init()` called a second time on a new `GDBusConnection`** (bug found): `af795f0` did not save or unwatch the previous `g_bus_watch_name_on_connection` handle and did not clear `portal_owner` or `portal_owner_known`. Calling `from_portal(new_conn, old_owner)` immediately accepted the previous owner even when `org.freedesktop.portal.Desktop` had no owner, and closing the old connection could still trigger its leaked watch callback to mutate `portal_owner`.

### Measurement

Compiled a C harness linking `044137d:live/portal/remote-desktop.c` (old), `af795f0` (new), and `abba2fc` (fixed) with `-O2 -Wall`, run under `nice -n 19 env -u WAYLAND_DISPLAY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS dbus-run-session -- <harness> bench`:

- 1000 direct `from_portal()` calls per run (n=50):
  - Old (`044137d`): median **57.802 ms** (57.802 us/call), IQR 1.952 ms, range 53.189-60.809 ms
  - New (`af795f0`): median **0.005 ms** (0.005 us/call), IQR 0.001 ms, range 0.004-0.007 ms
  - Fixed (`abba2fc`): median **0.003 ms** (0.003 us/call), IQR 0.000 ms, range 0.003-0.004 ms
- 200 end-to-end D-Bus `NotifyPointerMotion` method calls per run (n=35):
  - Old (`044137d`): median **19.545 ms** (97.726 us/event), IQR 0.303 ms, range 16.980-20.381 ms
  - New (`af795f0`): median **9.481 ms** (47.405 us/event), IQR 0.942 ms, range 7.279-11.047 ms (-51.5%)
  - Fixed (`abba2fc`): median **7.705 ms** (38.526 us/event), IQR 0.309 ms, range 7.240-8.677 ms (-60.6%)

### Action taken

**Fixed** in commit `abba2fc`: stored `portal_watch_id`, unwatched the prior watch and reset `portal_owner` / `portal_owner_known` at the start of `remote_desktop_init`, and guarded `on_portal_appeared`/`on_portal_vanished` with `if (c != conn) return;`. Added `unit_portal_owner` (section 2c) in `tools/test-portal-remote-desktop`:
- Before fix: `FAIL portal_owner: re-init kept stale portal_owner from previous connection`
- After fix: `ok   from_portal: unowned, acquire, replace, and re-init reset cached owner`
- Full `infynitae-portal` compiled with zero warnings under `-O2 -Wall -Werror` (`remote-desktop.c` under `-Wextra -Wno-unused-parameter -Werror`).

---

## 6. `#274` `live/wallpaper/infynitae-wallpaper.c`: `munmap` of SHM buffer after drawing

### Behaviour comparison

- **Old (`044137d`)**: Keeps `out->shm_data` mapped (`MAP_SHARED`) after `cairo_surface_destroy` until the next `render_output`, `registry_global_remove`, or exit.
- **New (`3f1cb29` / `af795f0`)**: Calls `munmap(out->shm_data, out->shm_size); out->shm_data = NULL; out->shm_size = 0;` right after `cairo_surface_destroy` and before `wl_surface_attach`.
- **Inputs and lifecycle events checked for use-after-munmap**:
  - **Initial render**: `wl_shm_create_pool` already passed the fd to the compositor (Smithay's `Pool::new` in `vendor/smithay-0.7.0/src/wayland/shm/pool.rs` owns its own `OwnedFd` and `MemMap` inside `ShmBufferUserData` for the lifetime of `wl_buffer`). Client `munmap` removes only the client's virtual mapping; compositor pixels remain intact.
  - **Resize** (`layer_surface_configure` -> `render_output`): destroys old `out->buffer`, allocates a fresh SHM fd and `mmap`, never touches old `shm_data`.
  - **Output change** (hotplug add/remove): add allocates a new `wallpaper_output`; `registry_global_remove` checks `if (to_free->shm_data)` before `munmap` (no double-munmap).
  - **Scale change** (`output_scale`): updates `out->scale` without touching `shm_data`; any subsequent configure re-renders into a new SHM buffer.
  - **Redraw / parallax** (`parallax_step` -> `parallax_place`): only calls `wp_viewport_set_source` + `wl_surface_commit` on the already-attached `wl_buffer`; never touches `shm_data`.
  - **Wallpaper change**: a new process kills the old one via `SIGTERM`.
  - **Cairo creation failure paths** (`render_output:384-393`): return before line 455 with `out->shm_data` non-NULL, which is unmapped on the next `render_output`, output removal, or exit.
  - **ASan + UBSan check**: compiled `#include "infynitae-wallpaper.c"` with `-fsanitize=address,undefined` and a mock Wayland wire layer covering all 5 modes (`fill`, `fit`, `stretch`, `center`, `tile`), initial 1920x1080 render + compositor pixel readback after client `munmap`, 5 parallax animation frames, scale 1 -> 2, resize 2560x1440 -> 1280x720, and `registry_global_remove`: zero ASan errors (`ASAN_LIFECYCLE_OK attaches=15 commits=27 vp_src=10`). (UBSan flagged an unrelated pre-existing signed shift at `infynitae-wallpaper.c:164`: `0xFF << 24`; not modified.)

### Measurement

Two-process C harness (`wall_old` from `044137d`, `wall_new` from `af795f0`) running real `render_output` in the client process and transferring the SHM fd over `SCM_RIGHTS` to a mock-compositor process that `mmap`s and faults all pages (matching Smithay's `Pool::new` + texture upload) while `out->buffer` stays alive. Measured `/proc/<pid>/status` and `/proc/<pid>/smaps_rollup` across 30 runs each:

**1920×1080 (8,100 KB SHM buffer, n=30 each):**

| Metric (KB) | Old median (IQR, min-max) | New median (IQR, min-max) | Delta |
|---|---|---|---|
| Client `VmRSS` | 23018.0 (88.0, 22828-23124) | 14888.0 (104.0, 14640-15016) | -8130.0 |
| Client `RssShmem` | 8156.0 (0.0, 8156-8156) | 56.0 (0.0, 56-56) | -8100.0 |
| Client `Pss` | 7624.0 (20.0, 7584-7654) | 3574.0 (16.0, 3539-3610) | -4050.0 |
| Client `VmPTE` | 152.0 (4.0, 148-160) | 140.0 (4.0, 132-148) | -12.0 |
| Mock compositor `Pss` | 4605.0 (2.0, 4603-4609) | 8655.0 (3.0, 8650-8659) | +4050.0 |
| Combined `Pss` delta | 10934.5 (17.0, 10903-10972) | 10934.5 (23.0, 10908-10964) | 0.0 |

**3840×2160 (32,400 KB SHM buffer, n=30 each):**

| Metric (KB) | Old median (IQR, min-max) | New median (IQR, min-max) | Delta |
|---|---|---|---|
| Client `VmRSS` | 47322.0 (116.0, 47064-47452) | 14936.0 (132.0, 14652-15012) | -32386.0 |
| Client `RssShmem` | 32456.0 (0.0, 32456-32456) | 56.0 (0.0, 52-56) | -32400.0 |
| Client `Pss` | 19774.0 (29.0, 19740-19813) | 3575.5 (17.0, 3531-3605) | -16198.5 |
| Client `VmPTE` | 202.0 (4.0, 196-208) | 140.0 (8.0, 136-148) | -62.0 |
| Mock compositor `Pss` | 16755.5 (4.0, 16753-16759) | 32955.0 (4.0, 32953-32959) | +16199.5 |
| Combined `Pss` delta | 35240.0 (31.0, 35208-35276) | 35235.0 (16.0, 35199-35273) | -5.0 |

1080p `render_output` latency (n=35): old 16.865 ms (IQR 0.583 ms, 16.360-18.693 ms) vs new 16.370 ms (IQR 0.376 ms, 16.111-17.800 ms).

Important caveat: contrary to `#274`'s commit summary ("free wallpaper SHM RAM") and source comment ("so full-screen SHM pages are not pinned"), **combined physical SHM RAM is unchanged** while `out->buffer` remains alive, because Smithay's `ShmBufferUserData` holds `Arc<Pool>` (both `OwnedFd` and `MemMap`) until `wl_buffer_destroy` is called, and `infynitae-wallpaper` never destroys `out->buffer` on `wl_buffer.release`. The `munmap` genuinely frees `infynitae-wallpaper`'s VMA, 12-62 KB of client page tables (`VmPTE`), and stops RSS monitors from double-counting 8-32 MB under `infynitae-wallpaper`, at zero risk and zero latency penalty.

### Action taken

**Keep** (unchanged). Live rendering, resize, parallax, and output hotplug are listed under VM checks below.

---

## 7. `#275` `live/edge-apps/src/icons.rs`: `Weak<DecodedImage>` in `DECODED_SURFACES`

### Behaviour comparison

- **Old (`6c35c01`)**: Thread-local `DECODED_SURFACES` stored `(Arc<DecodedImage>, cairo::ImageSurface)` keyed by `Arc::as_ptr(img) as usize`. When `map.len() >= 256`, `map.clear()` wiped every entry (both evicted and live).
- **New (`8c385ce` / `af795f0`)**: Stores `(std::sync::Weak<DecodedImage>, cairo::ImageSurface)`. Lookup uses `held.upgrade().is_some_and(|strong| Arc::ptr_eq(&strong, img))`. At `map.len() >= 256`, `map.retain(|_, (w, _)| w.strong_count() > 0)` removes dead entries first and falls back to `map.clear()` only if 256 live entries remain.
- **Inputs where they differ**:
  1. **Does `Weak` cause images to be decoded again and again?** No. Every production caller holds a strong `Arc<DecodedImage>` in either `IconCache` (`live/edge-apps/src/icons.rs:769`, `draw_app_icon_with:1017`) or `ThumbCache` + `MusicData` (`live/edge-apps/src/cards/music.rs:80,95,447,1906`). While that strong `Arc` exists, `held.upgrade()` succeeds and returns the cached `cairo::ImageSurface`. If a caller drops a temporary `Arc` immediately, even the old code missed on the next fresh `Arc::new(...)` allocation.
  2. **ABA pointer-reuse safety**: while a dead `Weak<DecodedImage>` stays in `DECODED_SURFACES`, Rust's `Arc` keeps the `ArcInner` control block allocated at that address (dropping only `DecodedImage` and its `Vec<u8>` buffer), so no new `Arc<DecodedImage>` can reuse the key address until `retain` removes the dead `Weak`.
  3. **Memory after eviction below 256 entries**: when `IconCache::clear()` or `ThumbCache` drops evicted images, `DecodedImage.data` is freed immediately instead of staying pinned until 256 entries accumulate. Note that the paired `cairo::ImageSurface` in each dead map entry still stays allocated until `map.len() >= 256` triggers `retain` (matching the old 256-entry threshold).
  4. **Crossing 256 entries with a mix of live and dead entries**: old wiped all live `cairo::ImageSurface`s, forcing every visible icon/cover to be re-copied on the next frame; new drops only dead entries and keeps all live surfaces warm.

### Measurement

Built two `--release` test binaries from `6c35c01:live/edge-apps/src/icons.rs` (old) and `af795f0:live/edge-apps/src/icons.rs` (new) with `cargo test --release --no-run --manifest-path live/edge-apps/Cargo.toml --features music`, executed with `nice -n 19 env -u WAYLAND_DISPLAY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS` and throwaway `HOME`/`XDG_RUNTIME_DIR`:

- **Decode count and surface reuse** (10 PNG files × 100 draws through `ThumbCache::get_or_decode` + `surface_for_decoded`):
  - Old: `decodes=10`, `surface_hits=1000/1000`
  - New: `decodes=10`, `surface_hits=1000/1000`
- **256-entry threshold survival** (200 live images + 56 dropped ephemeral images + 1 new trigger):
  - Old: `dead_pinned_before=56/56`, `live_survived=0/200`
  - New: `dead_pinned_before=0/56`, `live_survived=200/200`
- **Cache hit latency** (50 runs × 32,000 hits over 32 live 48×48 icons):
  - Old: median **0.429 ms** (13.4 ns/hit), IQR 0.075 ms, range 0.413-0.751 ms
  - New: median **0.465 ms** (14.5 ns/hit), IQR 0.012 ms, range 0.457-0.556 ms (+1.1 ns/hit)
- **Resident memory — 200 evicted 256×256 images** (50 MiB `DecodedImage` + 50 MiB `cairo::ImageSurface`, n=30 fresh processes each):
  - Old: `alive_decoded=200/200`, `map_len=200`, `dVmRSS` median **104826.0 KB** (IQR 120.0 KB, 104716-104980 KB), `dRssAnon` median **103912.0 KB** (IQR 0.0 KB)
  - New: `alive_decoded=0/200`, `map_len=200`, `dVmRSS` median **52538.0 KB** (IQR 124.0 KB, 52368-52676 KB), `dRssAnon` median **51628.0 KB** (IQR 0.0 KB)
  - Delta: **-52288.0 KB (-49.9%)**
- **Resident memory — 300 cycled 256×256 images** (1 live at a time, crossing 256, n=30 fresh processes each):
  - Old: `alive_decoded=44/300`, `peak_dVmRSS` median **134014.0 KB** (IQR 116.0 KB, 133820-134104 KB), `end_dVmRSS` median 23506.0 KB
  - New: `alive_decoded=0/300`, `peak_dVmRSS` median **66982.0 KB** (IQR 88.0 KB, 66884-67156 KB), `end_dVmRSS` median 66982.0 KB (glibc kept the freed arena after `retain` instead of trimming to OS; peak RSS dropped **-67032.0 KB / -50.0%**)

### Action taken

**Keep** (unchanged).

---

## Checks that need a running session (VM checklist)

These could not be verified without a live compositor, Wayland display, real `xdg-desktop-portal`, or `rustdesk.service`.

1. **Wallpaper `munmap` under live compositor events (`live/wallpaper/infynitae-wallpaper.c`)**
   - *Steps*: Start a VM session with `WALLPAPER_PARALLAX="strong"` and a 1920×1080 wallpaper. (a) Confirm the wallpaper renders on screen. (b) Pan the canvas so parallax shifts and eases back. (c) Change the virtual output resolution (e.g. 1920×1080 -> 1280×720 -> 1920×1080) and output scale (`OUTPUT_SCALE=1.5`, reload). (d) Hot-add and remove a second virtual output if supported, and swap wallpapers via `infynitae-reload wallpaper`. (e) Inspect `grep -E 'VmRSS|RssShmem|Pss' /proc/$(pidof infynitae-wallpaper)/status /proc/$(pidof infynitae-wallpaper)/smaps_rollup` and the compositor's `smaps_rollup`.
   - *Expected*: Wallpaper stays intact with no black frames, corruption, or crashes across parallax, resize, scale change, hotplug, and reload; `infynitae-wallpaper` `RssShmem` stays near 0 KB (~56 KB), while the compositor retains the buffer's `Pss_Shmem`.

2. **Portal owner cache across live `xdg-desktop-portal` restart (`live/portal/remote-desktop.c`)**
   - *Steps*: Inside the VM session with `REMOTE_DESKTOP="true"`, run a screenshot via the Screenshot portal (`gdbus call` to `org.freedesktop.portal.Desktop`) and a remote-desktop or screencast session. Then run `systemctl --user restart xdg-desktop-portal.service` and immediately invoke Screenshot and RemoteDesktop again (and also call `org.freedesktop.impl.portal.desktop.infynitae` directly from a regular client).
   - *Expected*: Portal calls succeed before and immediately after `xdg-desktop-portal` restarts (no `AccessDenied` on the first call after restart); direct calls from non-portal clients still return `org.freedesktop.DBus.Error.AccessDenied`.

3. **Portal screencast stamp cache across live rollback and reload (`live/env.sh`)**
   - *Steps*: In the VM session, verify `$XDG_RUNTIME_DIR/infynitae-portal-has` exists and contains ` screencast Settings FileChooser |<home>/.local/bin/infynitae-portal`. Replace `~/.local/bin/infynitae-portal` with an older-mtime stub lacking `infynitae-screencast` (simulating `infynitae-update --rollback`), run `infynitae-reload portal`, then press a `Super+key` shortcut (`live/launch.sh`).
   - *Expected*: `~/.config/xdg-desktop-portal/infynitae-portals.conf` switches to `org.freedesktop.impl.portal.Screenshot=wlr` and `default=gtk;wlr` after `infynitae-reload portal` AND stays `wlr` after subsequent `Super+key` presses (even though the compositor inherited `INFYNITAE_PORTAL_HAS_SCREENCAST=1` at login). Restoring the real portal binary and running `infynitae-reload portal` switches it back to `infynitae` and `default=gtk`.

4. **Background `rustdesk.service` restart with real systemd, polkit, and autostart (`live/session.sh`)**
   - *Steps*: In a VM with `rustdesk.service` active and `live/remote/50-infynitae-rustdesk.rules` installed, log into Infynitae (both without RustDesk in autostart/restore, and with RustDesk in `~/.config/autostart` or `session.json`). Inspect `~/.local/state/infynitae/rustdesk.log` and test an incoming RustDesk connection.
   - *Expected*: Session reaches autostart/terminal without stalling on `rustdesk.service`; `rustdesk.log` records `restarted rustdesk.service for this Wayland session`; RustDesk attaches to the Wayland session (shows its Wayland indicator window). Note whether an autostarted or restored RustDesk GUI window fails to connect if it opens before the background restart finishes.

5. **Full `tools/test-env`, `tools/test-session`, and `tools/test-portal-remote-desktop` runs**
   - *Steps*: Run `sh tools/test-env`, `sh tools/test-session`, and `sh tools/test-portal-remote-desktop` in the VM or CI (not run directly here per worker rules).
   - *Expected*: All existing tests plus the three new regression sections (section 11 in `tools/test-env`, section 12 in `tools/test-session`, section 2c in `tools/test-portal-remote-desktop`) pass.
