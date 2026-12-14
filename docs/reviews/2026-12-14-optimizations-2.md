# Second optimization pass (2026-12-14)

Audit and implementation of the four candidate areas on branch `agy/inf-opt-2` (base `a402b4c`).

Every measurement ran with `nice -n 19`, `env -u WAYLAND_DISPLAY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS`, throwaway `HOME` and `XDG_RUNTIME_DIR`, and no access to the host desktop or session bus. Spread is reported as interquartile range (IQR) and min-max across at least 30 runs (`n=60` alternating for shell paths, `n=30` for IPC idle-hour emulation, `n=40` for Rust per-frame paths).

## Summary

| Candidate | Old number | New number | Verdict | Reason |
|---|---|---|---|---|
| 1. Wallpaper `wl_buffer` destroy after upload (`live/wallpaper/infynitae-wallpaper.c`) | 8,100 KB (1080p) / 32,400 KB (4K) compositor SHM mapping per screen | Unchanged (not implemented) | **unsafe** | Smithay 0.7.0 never emits `wl_buffer.release` after SHM upload, keeps `Arc<Pool>` alive inside `RendererSurfaceState.buffer` even if the client destroys `wl_buffer`, and `recover_renderer` needs `data.buffer` to re-upload onto a new GL context. Changing `vendor/` is out of scope. |
| 2a. `live/config.sh`: cache `sh -n` syntax check by mtime stamp (`63346b5`) | `config.sh`: 3.065 ms (IQR 0.053, n=60); `env.sh`: 3.991 ms (IQR 0.089); `launch.sh apps`: 5.624 ms (IQR 0.123) | `config.sh`: 1.903 ms (IQR 0.042, -37.9%); `env.sh`: 2.791 ms (IQR 0.088, -30.1%); `launch.sh apps`: 4.380 ms (IQR 0.140, -22.1%) | **done** | Skips spawning `sh -n` when `$HOME/.config/infynitae/config` has the exact same nanosecond mtime and path as `$XDG_RUNTIME_DIR/infynitae-config-ok`. |
| 2b. `live/env.sh`: find newest `infynitae-xauth-*` in shell (`1a85fce`) | `env.sh` (no xauth): 3.753 ms (IQR 0.119, n=60), spawns `ls -t` and `head -1` | `env.sh` (no xauth): 2.793 ms (IQR 0.081, n=60, -25.6%), 0 child execs | **done** | Uses a shell glob and `-nt` loop instead of `ls -t \| head -1`. |
| 2c. `live/launch.sh`: resolve terminal in-shell and lazily for `file-manager` (`0600c2f`) | `launch.sh terminal`: 4.799 ms (IQR 0.127, n=60); `file-manager`: 4.781 ms (IQR 0.134) | `launch.sh terminal`: 4.432 ms (IQR 0.087, -7.6%); `file-manager`: 4.388 ms (IQR 0.082, -8.2%) | **done** | Removes the `$(resolve_terminal)` subshell fork on `terminal` and skips terminal lookup completely when a GUI file manager exists. |
| 2d. Remaining pure-shell blocks in `env.sh` / `config.sh` | `config-renames`: 0.228 ms; `_infy_put x2`: 0.123 ms; `command -v` x2: 0.039 ms; `. config/config`: 0.324 ms (n=200 inner loop) | Unchanged | **not worth it** | Zero child processes remain on any warm `Super+key` path. Further caching risks stale config values for tenths of a millisecond. |
| 3a. `crates/infynitae/src/restore.rs`: `infynitae restore watch` (`6f4ed7f`) | 240 watcher wakes/h, 960 compositor wakes/h, 480 server thread spawns/h; 22.150 ms/h (IQR 1.036, n=30) | 0 watcher wakes/h, 0 compositor wakes/h, 0 thread spawns/h while idle | **done** | Keeps one subscribed `shell.sock` connection, sleeps in `read_line` with no timeout while idle, coalesces session-affecting events for 15 s, and exits on EOF without overwriting `session.json`. |
| 3b. All other timers/polls in `crates/` and `live/` | See section 3 table (0/h idle for most; 60/h for `infynitae-tasks --sample`) | Unchanged | **not worth it** | Either 0/h while idle, require `/proc` polling with no kernel event (`infynitae-tasks --sample`), or sit in excluded components (lock screen, replay recorder). |
| 4a. `infynitae-wayland`: zero-alloc `is_element_transparent` and `is_element_private` (`496d33a`) | `is_element_transparent` (60 calls): 4.154 us (IQR 0.019, n=40); `is_element_private` (60 calls, 2+2): 6.021 us (IQR 0.023); `output_elements`: 34.429 us (IQR 0.338) | `is_element_transparent`: 1.221 us (IQR 0.008, -70.6%); `is_element_private`: 5.207 us (IQR 0.023, -13.5%); `output_elements`: 30.704 us (IQR 0.340, -10.8%) | **done** | Avoids per-call `app_id.to_lowercase()` and `title.to_lowercase()` heap allocations on ASCII needles (including non-ASCII window titles with em-dashes). |
| 4b. `infynitae-wayland`: per-run `window_elements`, reusable `frame_entries`, merged `border_state` (`886f96a`) | `output_elements`: 30.704 us (IQR 0.340, n=40); `output_elements_screencopy` (2+2 priv): 35.791 us (IQR 0.585) | `output_elements`: 23.606 us (IQR 0.072, -23.1%); `screencopy` (2+2 priv): 24.824 us (IQR 0.085, -30.6%) | **done** | Removes `frame.entries.clone()`, `geometry`/`radii` HashMaps, `bordered` HashSet, mid-frame `elements` reallocations, duplicate per-surface lookups, and fixes `border_shapes` leaking on `toplevel_destroyed`. |
| 4c. `infynitae-wayland`: binary search `SurfaceRegistry::surface` and `WaylandState::window` (`e29b80e`) | `registry.surface`: 0.625 us @ 60s / 5.750 us @ 180s (n=40); `state.window`: 0.070 us @ 20w / 0.612 us @ 60w | `registry.surface`: 0.231 us (-63.0%) / 0.965 us (-83.2%); `state.window`: 0.061 us (-12.9%) / 0.218 us (-64.4%) | **done** | Both `Vec`s append monotonically and remove via `retain`, so `binary_search_by_key` removes quadratic scaling with open surfaces/windows. |
| 4d. `infynitae-wayland`: zero-alloc cursor cache lookup and single mutex lock (`ec75553`) | `cursor_animation_due`: 122.859 ns/call (12f wait, IQR 0.686, n=40), 66.616 ns/call (1f default, IQR 1.696) | `cursor_animation_due`: 9.759 ns/call (-92.1%, IQR 0.081), 8.232 ns/call (-87.6%, IQR 0.066) | **done** | Move-to-front `Vec` queried by `&str`, precomputed `total_delay_ms`, and one `cursor_theme` lock per frame and per loop turn. |
| 4e. `infynitae-ipc`: skip `Model::of` rebuild in `ShellServer::refresh` when unchanged (`3c6eaa8`) | `ShellServer::service` unchanged (20w, 1 subscriber): 9.660 us/call (IQR 0.387, n=40) | 1.154 us/call (IQR 0.009, -88.1%) | **done** | Typed `RawOutput`/`RawElement` comparison checks `Core` with zero heap allocations on every 8 ms tick where nothing changed. |

Combined warm `Super+key` comparison (`a402b4c` vs `HEAD`, n=60 alternating, isolated `HOME`/`XDG_RUNTIME_DIR`, live portal PID fast path, stubbed target binaries):

| Path | `execve` count | Old (`a402b4c`) | New (`HEAD`) | Delta |
|---|---|---|---|---|
| `warm env.sh` (with xauth) | 2 -> 1 | 3.736 ms (IQR 0.087, 3.659-4.314) | 2.505 ms (IQR 0.064, 2.443-2.827) | -1.231 ms (-33.0%) |
| `warm env.sh` (no xauth) | 4 -> 1 | 4.744 ms (IQR 0.195, 4.583-5.880) | 2.527 ms (IQR 0.056, 2.445-3.456) | -2.217 ms (-46.7%) |
| `warm launch.sh apps` | 3 -> 2 | 5.324 ms (IQR 0.075, 5.189-6.863) | 4.106 ms (IQR 0.089, 3.994-5.370) | -1.218 ms (-22.9%) |
| `warm launch.sh terminal` | 3 -> 2 | 5.677 ms (IQR 0.160, 5.592-6.425) | 4.141 ms (IQR 0.089, 4.041-4.450) | -1.536 ms (-27.1%) |
| `warm launch.sh file-manager` | 3 -> 2 | 5.752 ms (IQR 0.155, 5.627-6.650) | 4.104 ms (IQR 0.057, 4.030-5.174) | -1.648 ms (-28.6%) |
| `warm launch.sh apps` (no xauth) | 5 -> 2 | 6.437 ms (IQR 0.308, 6.201-7.350) | 4.126 ms (IQR 0.146, 4.015-5.808) | -2.311 ms (-35.9%) |

Combined per-frame `output_elements` comparison (`a402b4c` vs `HEAD`, release `perf_frame_path`, n=40, 20 windows x 3 surfaces = 60 surfaces):

- `output_elements` (static cursor): **34.429 us/frame** (IQR 0.338) -> **23.475 us/frame** (IQR 0.023), **-10.954 us (-31.8%)**
- `output_elements_screencopy` (empty privacy): **37.023 us/frame** (IQR 0.051) -> **23.130 us/frame** (IQR 0.047), **-13.893 us (-37.5%)**
- `output_elements_screencopy` (2+2 privacy): **39.353 us/frame** (IQR 1.085) -> **24.866 us/frame** (IQR 0.055), **-14.487 us (-36.8%)**

---

## 1. Wallpaper buffer (`live/wallpaper/infynitae-wallpaper.c`)

**Verdict: unsafe (not done).**

### Cost measured in code and prior proof

In `live/wallpaper/infynitae-wallpaper.c:348-375`, each output allocates an `ARGB8888` SHM buffer of `(width + 2*margin) * (height + 2*margin) * 4` bytes:

- 1920x1080, no parallax: 8,294,400 bytes (8,100 KiB)
- 3840x2160, no parallax: 33,177,600 bytes (32,400 KiB)
- 3840x2160, strong parallax (`margin = 0.06 * width`): 4300x2620x4 = 45,064,000 bytes (44,008 KiB)

`docs/reviews/2026-12-14-optimization-proof.md` (§6) measured combined physical SHM PSS across client + compositor as 10,934.5 KiB (1080p) and 35,235.0 KiB (4K) even after the client `munmap`s its side (`#274`).

### Why destroying `wl_buffer` in the client does not work in Smithay 0.7.0

1. **Smithay never sends `wl_buffer.release` after uploading an SHM buffer.**
   - `vendor/smithay-0.7.0/src/backend/renderer/utils/wayland.rs:169` stores the attached `WlBuffer` inside `RendererSurfaceState.buffer = Some(Buffer { inner: Arc::new(InnerBuffer { buffer, ... }) })`.
   - `import_surface` (`vendor/smithay-0.7.0/src/backend/renderer/utils/wayland.rs:493-533`) uploads SHM pixels via `GlesRenderer::import_shm_buffer`, caches the resulting `GlesTexture` in `data.textures[context_id]`, and leaves `data.buffer` untouched.
   - `InnerBuffer::drop` (`wayland.rs:71`) is the only place Smithay releases a committed buffer — it runs only when a newer buffer replaces it, a `NULL` buffer is attached, or the `wl_surface` is destroyed. A listener on `wl_buffer.release` in `infynitae-wallpaper.c` would therefore never fire for a static wallpaper.
2. **Client-side `wl_buffer_destroy` before `release` frees 0 bytes of compositor SHM and breaks Wayland semantics.**
   - Calling `wl_buffer_destroy` before `wl_buffer.release` violates the core Wayland protocol ("destroying a buffer before receiving the release event is undefined").
   - In `wayland-scanner` (`WlBuffer` holds a strong `Arc` to `ResourceData<WlBuffer, ShmBufferUserData>`, which holds `Arc<Pool>` with the compositor's `MemMap` and `OwnedFd`, `vendor/smithay-0.7.0/src/wayland/shm/{mod.rs:478,pool.rs:49-57}`). `WaylandState::buffer_destroyed` (`crates/infynitae-wayland/src/handlers.rs:547`) is a no-op, and `RendererSurfaceState.buffer` keeps `Arc<Pool>` alive until surface destruction.
   - Even if the compositor cleared `RendererSurfaceState.buffer`, `WaylandSurfaceRenderElement::from_state` (`vendor/smithay-0.7.0/src/backend/renderer/element/surface.rs:224-235`) returns `None` when `data.buffer()` is `None`, and Infynitae itself checks `data.buffer().is_some()` in `handlers.rs:495`, `layers.rs:117`, `snapshot.rs:49`, and `fitted.rs:99`.

### Re-import audit (what happens if the compositor ever released SHM after upload)

| Scenario | Compositor path | Needs `data.buffer` re-import? | Result if SHM dropped |
|---|---|---|---|
| VT switch | `crates/infynitae-backend-drm/src/lib.rs:910-952` | No, unless EGL context is lost (which triggers GPU reset below) | Reuses cached `GlesTexture` on normal VT switch |
| GPU reset / GL OOM recovery | `crates/infynitae-backend-drm/src/render.rs:9-57` (`recover_renderer`) | **Yes.** Builds a new `GlesRenderer` with a new `ContextId`; `data.textures` has no entry for the new context, so `import_surface` must re-upload from `data.buffer`. | **Black/missing wallpaper.** `recover_renderer` sends no `zwlr_layer_surface_v1.configure` or IPC event today. |
| Second GPU / renderer | Not present (single `GlesRenderer` in DRM and winit) | **Yes** if multi-GPU is ever added (second `ContextId`). | Black/missing wallpaper on second GPU |
| Output added | `crates/infynitae-backend-drm/src/screens.rs:313-450` | No on existing outputs; wallpaper creates a new `wl_surface` per new `wl_output`. | Safe |
| Screenshot & screencast | `crates/infynitae-backend-drm/src/capture.rs:8-360` | No texture re-upload (shares `data.renderer`), but still calls `WaylandSurfaceRenderElement::from_surface` which requires `data.buffer().is_some()`. | Missing wallpaper if `data.buffer` is cleared |
| Lock screen | `crates/infynitae-wayland/src/lock.rs`, `drm/src/render.rs:290` | No (renderer and `data.textures` stay intact across lock/unlock). | Safe |
| Scale change | `drm/src/screens.rs:112`, `core/src/layer.rs:632` | When logical size changes, `Effect::LayerConfigure` makes `infynitae-wallpaper` render a new SHM buffer (`infynitae-wallpaper.c:342`). Otherwise cached texture is reused. | Safe |

### Could the wallpaper redraw on GPU reset instead?

`infynitae-wallpaper.c:342-375` already reloads from `app->path` whenever `zwlr_layer_surface_v1.configure` arrives (`render_output`). If Smithay were patched (or a custom static-texture surface path were added outside `vendor/`), `recover_renderer` could re-send `zwlr_layer_surface_v1.configure` to background layer surfaces to trigger a redraw — except that redraw still fails if the wallpaper file on disk was moved/deleted or if `--overlay` was given a temporary transition screenshot that was already unlinked. Because freeing the SHM pool requires patching `vendor/smithay-0.7.0` (forbidden here) and GPU reset currently leaves the wallpaper blank without it, no code was changed.

---

## 2. Warm `Super+key` path (`live/launch.sh`, `live/env.sh`, `live/config.sh`)

### Process inventory on `a402b4c` (`strace -f -e execve`)

Every external process started on a warm `Super+key` invocation (`XKB_DEFAULT_LAYOUT=us`, `INFYNITAE_SETTINGS_APPLIED=1`, portal running with valid `infynitae-portal.pid`, portal stamp primed):

| Caller | Process / fork | Cost (median, n=60) | Can its answer change? | Action |
|---|---|---|---|---|
| `live/config.sh:57` | `sh -n "$INFYNITAE_CONFIG"` | ~1.16 ms | Only when the user config file's mtime or path changes | **Cached by mtime+path stamp** (`63346b5`) |
| `live/env.sh:359` (when `XAUTHORITY` unset / `XWAYLAND=false`) | `ls -t "$XDG_RUNTIME_DIR"/infynitae-xauth-* \| head -1` (2 execs + pipe subshell) | ~0.96 ms | Can change at any time, but shell glob + `-nt` answers it with 0 execs | **Replaced with shell `-nt` loop** (`1a85fce`) |
| `live/launch.sh:104,132` | `$(resolve_terminal)` subshell fork (plus unnecessary call on `file-manager` when `infynitae-files`/GUI file manager exists) | ~0.37-0.39 ms | Can change when `TERMINAL` or `$PATH` changes; in-shell variable assignment answers it without forking | **In-shell `TERMINAL_BIN` + lazy resolution for `file-manager`** (`0600c2f`) |
| `live/config.sh` / `live/env.sh` pure-shell work | `config-renames` loop (0.228 ms), `_infy_put` x2 (0.123 ms), `command -v qt6ct`/`infynitae` (0.039 ms), `. config/config` (0.324 ms) | ~0.71 ms combined (n=200 inner loop) | Config file or installed binaries can change | **Not worth it** (0 forks; caching risks stale settings) |
| `live/launch.sh` final dispatch | `exec "$target"` | Target app startup | Always required | Kept |

### 2a. `live/config.sh`: cache `sh -n` syntax check by mtime stamp (`63346b5`)

- **Change**: Before spawning `sh -n "$INFYNITAE_CONFIG"`, check `$XDG_RUNTIME_DIR/infynitae-config-ok` (a regular file matching the user config's mtime via `! [ "$f" -nt "$stamp" ] && ! [ "$f" -ot "$stamp" ]` and containing the exact path `"$INFYNITAE_CONFIG"`). On a miss, run `sh -n`; if syntax is valid, atomically write the path to a temp file, `touch -r "$INFYNITAE_CONFIG"`, and `mv -f` onto the stamp. On syntax error, remove any stale stamp so invalid edits are never cached.
- **Measurements** (n=60 alternating, `nice -n 19`, isolated `HOME`/`XDG_RUNTIME_DIR`):
  - Warm `config.sh`: **3.065 ms** (IQR 0.053, 3.002-3.373) -> **1.903 ms** (IQR 0.042, 1.848-2.260), **-1.162 ms (-37.9%)**
  - Warm `env.sh`: **3.991 ms** (IQR 0.089, 3.906-4.774) -> **2.791 ms** (IQR 0.088, 2.702-3.172), **-1.200 ms (-30.1%)**
  - Warm `launch.sh apps`: **5.624 ms** (IQR 0.123, 5.476-5.959) -> **4.380 ms** (IQR 0.140, 4.280-4.986), **-1.245 ms (-22.1%)**
- **Inputs where old and new differ**:
  1. Two edits to `~/.config/infynitae/config` within the exact same filesystem timestamp tick where the second edit introduces a syntax error: on ext4/btrfs/tmpfs here, nanosecond mtime granularity showed `0/50` collisions across consecutive overwrites; on a coarse 1-second filesystem (FAT/old NFS) two edits inside one second could reuse the stamp.
  2. When `XDG_RUNTIME_DIR` is unset: falls back to running `sh -n` directly (identical to old).
  3. A symlink or directory placed at `$XDG_RUNTIME_DIR/infynitae-config-ok`: rejected (`[ ! -L ] && [ -f ]`) and treated as a miss.
- **Test**: `tools/test-launch-fast` checks warm hit (0 `sh -n` calls), edit invalidation (syntax error caught immediately), rollback (older mtime re-checked), and `HOME` switch (path mismatch re-checked). Failed before commit (`FAIL config.sh warm hit skips sh -n: expected 0, got 1`); passes after (`22 ok, 0 FAIL`).

### 2b. `live/env.sh`: find newest xauth file in shell (`1a85fce`)

- **Change**: Replaced `ls -t "$XDG_RUNTIME_DIR"/infynitae-xauth-* 2>/dev/null | head -1` with a POSIX shell loop over `"$XDG_RUNTIME_DIR"/infynitae-xauth-*` comparing `[ "$_infy_xa" -nt "$_infy_xauth_newest" ]`.
- **Measurements** (n=60 alternating, `nice -n 19`, `XAUTHORITY` unset / no xauth file):
  - Warm `env.sh`: **3.753 ms** (IQR 0.119, 3.633-4.027) -> **2.793 ms** (IQR 0.081, 2.725-3.181), **-0.960 ms (-25.6%)**; child `execve` count drops from 2 (`ls`, `head`) to 0.
- **Inputs where old and new differ**:
  1. Filenames containing a newline character: `ls -t | head -1` truncated at the newline; the shell loop preserves the full filename.
  2. Exact mtime tie between two `infynitae-xauth-*` files: `ls -t` broke ties alphabetically first; the shell loop keeps the first glob match (also alphabetically first because glob expansion is sorted).
  3. Unreadable directory or non-existent matches: `[ -f "$_infy_xa" ] || continue` skips the literal unexpanded glob pattern.
- **Test**: `tools/test-env` section 12 verifies newest-mtime selection, tie handling, empty directory, and wraps `ls` to fail if spawned. Failed on `a402b4c` (`FAIL xauth scan (none): spawned ls -t .../infynitae-xauth-*`); passes after (`12 ok, 0 FAIL`).

### 2c. `live/launch.sh`: in-shell terminal resolution and lazy lookup for `file-manager` (`0600c2f`)

- **Change**: `resolve_terminal` assigns `TERMINAL_BIN` directly instead of printing to stdout for `$(resolve_terminal)`. In the `file-manager` branch, `resolve_terminal` runs only in the fallback branch when no GUI file manager (`infynitae-files`, `nautilus`, `dolphin`, `thunar`, `pcmanfm`, `nemo`) is installed and `yazi`/`ranger`/`lf`/`mc` needs a terminal.
- **Measurements** (n=60 alternating, `nice -n 19`, isolated sandbox):
  - Warm `launch.sh terminal`: **4.799 ms** (IQR 0.127, 4.636-5.183) -> **4.432 ms** (IQR 0.087, 4.328-4.889), **-0.367 ms (-7.6%)**
  - Warm `launch.sh file-manager`: **4.781 ms** (IQR 0.134, 4.654-5.398) -> **4.388 ms** (IQR 0.082, 4.284-4.899), **-0.394 ms (-8.2%)**
  - `strace -f -e clone,clone3,fork,vfork,execve`: 0 intermediate child forks or execs between `sh launch.sh` and `exec <target>` across `apps`, `windows`, `control-menu`, `terminal`, and `file-manager`.
- **Inputs where old and new differ**:
  1. None on observable behaviour (`terminal` and `file-manager` exec the exact same binary and arguments). If a caller sourced `launch.sh` expecting `resolve_terminal` to print to stdout, it now sets `TERMINAL_BIN` instead; `launch.sh` is an executable dispatcher, not a sourced library.
- **Test**: `tools/test-launch-actions` section 2c verifies terminal resolution with configured `TERMINAL`, fallback order, GUI file manager precedence without running terminal probes, and TUI file manager fallback (`60 ok, 0 FAIL`).

---

## 3. Idle wake-ups audit

Every timer and polling loop across `crates/`, `live/**/*.rs`, `live/**/*.c`, and scripts launched by `live/session.sh`:

| Location (`file:line`) | Interval | Idle wakes / hour | Cost / hour | Replaceable by existing event? | Verdict |
|---|---|---|---|---|---|
| `crates/infynitae/src/restore.rs` (`watch`, formerly 15 s sleep) | 15 s | **240 -> 0** (plus **960 -> 0** compositor wakes, **480 -> 0** IPC threads) | **22.150 ms -> 0 ms** (IQR 1.036, n=30) | **Yes** (`shell.sock` `subscribe`) | **done** (`6f4ed7f`) |
| `live/tasks/src/history.rs:20,325` (`infynitae-tasks --sample`) | 60 s | 60 | Reads `/proc` stat + `/sys/class/kfd` GPU accounting once/min | No (Linux has no event for per-process cumulative CPU/GPU time) | **not worth it** (necessary) |
| `crates/infynitae-backend-drm/src/lib.rs:1267` & `winit/src/lib.rs:359` (`last_config_check`) | 250 ms throttle | 0 while idle | 0 ms while idle (does not arm event-loop timeout; runs `stat` only on active wake-ups) | No (`rustix` in workspace lacks `fs`/inotify feature; `#![deny(unsafe_code)]`) | **not worth it** (0 idle wakes) |
| `crates/infynitae-wayland/src/idle_inhibit.rs:71` & `drm/src/lib.rs:206,226,578` | 45 s while logind inhibits past `SCREENS_OFF_MIN` | 0 while active; 1 query 5 s before timeout; 80 while inhibited past timeout | 0 ms while active; `busctl` thread only while logind holds idle inhibit past timeout | Compositor has no D-Bus crate (uses `busctl` off-thread) | **not worth it** (0 wakes in active/normal idle) |
| `crates/infynitae-wayland/src/background.rs:48,372` (`SCAN_EVERY`) | 100 ms throttle | 0 while idle | 0 ms while idle (`due()` returns `None` when settled) | N/A (active throttle only) | **not worth it** |
| `crates/infynitae-backend-drm/src/capture.rs:449` | 2 ms | 0 while idle | 0 ms while idle (armed only during active SHM screencopy if fence export fails) | N/A | **not worth it** |
| `crates/infynitae-wayland/src/session.rs:547` | Frame cadence | 0 while idle | 0 ms while idle (all deadlines `None`; covered by unit test `an_idle_session_has_nothing_to_wake_for`) | N/A | **not worth it** |
| `live/edge-apps/src/wayland.rs:1344-1392`, `card.rs:28` | 60 s clock / 2 s cards / 100 ms `ask` dialog | 0 when closed with no pinned widgets; 60 (clock) or 1,800 (open monitor cards) when visible | 0 ms when closed without widgets | Clock and `/proc` monitor cards have no event source when visible; `ask` runs only while a prompt is open | **not worth it** |
| `live/lock/infynitae-lock.c:1753-1760` | 60 s clock / 16 ms animation | 0 when unlocked; 60 while locked | Out of scope | Do not touch lock screen | **not touched** |
| `live/record/infynitae-record-stream.c:467`, `live/record/infynitae-recorder` | Capture FPS / `wait` | Supervisor 0/h; stream active at FPS | Out of scope | Do not touch replay recorder's "always on" | **not touched** |
| `live/bus-watch/infynitae-bus-watch.c`, `live/portal/{infynitae-portal.c,screencast.c}`, `live/polkit/infynitae-polkit.c`, `live/wallpaper/infynitae-wallpaper.c`, `live/winapp/src/watch.rs`, `live/infynitae-supervise`, `live/autorotate` | Event-driven (`poll`/`epoll`/inotify/`wait`) | 0 | 0 ms | Already event-driven | **not worth it** (0 idle wakes) |

### 3a. `crates/infynitae/src/restore.rs`: `infynitae restore watch` (`6f4ed7f`)

- **Change**: Replaced the 15 s polling loop (which read config, opened a new Unix socket to `shell.sock`, sent `snapshot`, spawned two server I/O threads, woke the compositor four times, and tore down the socket every 15 s even when nothing changed) with one persistent `subscribe` connection to `shell.sock`. While idle, `watch_at` blocks in `read_line` with `read_timeout(None)` (zero wake-ups). When a session-affecting event arrives (`output_added`, `output_removed`, `output_changed`, `element_added`, `element_removed`, `element_changed`, `stacking`), it arms a 15 s coalescing deadline while continuing to drain events so the server's outbound queue cannot fill, then requests one `snapshot` on the same socket and writes `session.json` if its text changed. On socket EOF, it exits without saving so a closing session never overwrites the last good file.
- **Measurement** (`cargo test --release -p infynitae --bin infynitae bench_watch_idle_hour_cost -- --ignored --nocapture`, real `ShellServer` with 10 mapped windows, n=30 runs of 240 idle polls = 1 hour):
  - Old 1 h idle polling: median **22.150 ms** (IQR 1.036 ms, range 21.392-25.451 ms), **240** watcher wakes/h, **960** compositor wakes/h, **480** server thread spawns/h.
  - New idle subscriber: **0** watcher wakes/h, **0** compositor wakes/h, **0** poll requests/h, **0** thread spawns/h.
- **Inputs where old and new differ**:
  1. User edits `~/.config/infynitae/config` to `SESSION_RESTORE=off` while the desktop is completely idle: old removed `session.json` and exited within 15 s; new checks `SESSION_RESTORE` at startup and on the next session-affecting event (and `infynitae restore restore` checks `SESSION_RESTORE` again at next startup, so a disabled session is never restored).
  2. Compositor exits while `watch` is running: old took up to 4 x 15 s = 60 s to give up; new exits immediately on socket EOF without saving.
  3. Startup race before `shell.sock` exists: unchanged — retries `connect_subscribe` up to 4 times at 15 s intervals (1 minute window).
- **Tests**: Three unit tests added to `crates/infynitae/src/restore.rs` (`watch_subscribes_sleeps_when_idle_coalesces_events_and_keeps_snapshot_on_eof`, `watch_stops_and_removes_file_when_disabled_before_save`, `watch_gives_up_when_socket_is_absent`). All 48 tests in `infynitae` pass (`35` unit + `1` shell + `12` shutdown).

---

## 4. Compositor per-frame path (display-free benchmarks)

Benchmarked in release (`nice -n 19`) with:
- `crates/infynitae-backend-headless/tests/perf_frame_path.rs` (`PixmanRenderer` element construction, no display; 20 windows x 3 surfaces = 60 visible surfaces with realistic `app_id` and em-dash `title`, borders, rounded corners, clipping, named static `default` and 12-frame animated `wait` Xcursor, plus a 60-window / 180-surface lookup scene; `n=40` runs).
- `crates/infynitae-ipc/tests/t1_shell.rs::bench_service_unchanged_with_subscriber` (real `Core` + `ShellServer`, 20 mapped windows, 1 subscriber; `n=40` runs of 500 calls).

### 4a. Zero-allocation transparency and privacy predicates (`496d33a`)

- **Find**: `WaylandState::is_element_transparent` (`crates/infynitae-wayland/src/lib.rs`) allocated `app_id.to_lowercase()` and `title.to_lowercase()` on every visible surface of every frame (120 heap `String` allocations per frame at 20 windows x 3 surfaces), even when `force_transparent_apps` was empty. `is_element_private` did the same for every surface on every screencopy frame, even when `privacy_apps` and `privacy_titles` were empty.
- **Change**: Skip empty lists early, and match ASCII needles in-place on UTF-8 bytes (`contains_ascii_lowercased`, `ends_with_ascii_lowercased`), falling back to `to_lowercase()` only for non-ASCII needles or when `haystack` contains the two non-ASCII Unicode scalars whose lowercase emits ASCII (`U+0130` `İ` and `U+212A` `K`). This keeps window titles with em-dashes (`—`) allocation-free.
- **Measurements** (vs `a402b4c`, n=40):
  - `is_element_transparent` (60 calls/frame): **4.154 us** (IQR 0.019, 4.140-4.193) -> **1.221 us** (IQR 0.008, 1.208-1.252), **-70.6%**
  - `is_element_private` (60 calls/frame, 2+2 lists): **6.021 us** (IQR 0.023, 5.918-6.072) -> **5.207 us** (IQR 0.023, 5.177-5.269), **-13.5%**
  - `output_elements` (static cursor): **34.429 us** (IQR 0.338) -> **30.704 us** (IQR 0.340), **-10.8%**
  - `output_elements_screencopy` (empty priv): **37.023 us** (IQR 0.051) -> **30.700 us** (IQR 0.475), **-17.1%**
  - `output_elements_screencopy` (2+2 priv): **39.353 us** (IQR 1.085) -> **35.791 us** (IQR 0.585), **-9.1%**
- **Inputs where old and new differ**: None. Unit tests in `case_match_tests` exhaustively verify over `'\u{80}'..=char::MAX` that only `U+0130` and `U+212A` lowercase to ASCII and check equivalence against `str::to_lowercase().contains(...)` across ASCII, uppercase needles, em-dashes, Cyrillic, Greek, `İ`, and `K`.

### 4b. Per-run `window_elements`, reusable `frame_entries`, merged `border_state` (`886f96a`)

- **Find**: Every call to `convert::output_elements_marked` and `output_elements_screencopy` (`crates/infynitae-wayland/src/convert.rs`) cloned `ProjectionFrame::entries` into a fresh `Vec`, under-sized `elements` (causing 2 reallocations when borders were enabled), allocated per-frame `geometry` and `radii` `HashMap`s and a `bordered` `HashSet`, repeated `stage.tree`, `fullscreen_of`, `fitted_windows`, `is_element_transparent`, and `is_element_private` per surface instead of per window, and hit three separate border `HashMap`s (`border_ids`, `border_commits`, `border_shapes`) per window. In addition, `handlers.rs:792` removed `border_ids` and `border_commits` on `toplevel_destroyed` but never removed `border_shapes`, leaking an entry for every closed window.
- **Change**: Reuse `WaylandState::frame_entries` across frames (cleared after each frame so `InputRegion` `Arc`s are not retained), pre-size `elements` for up to 4 border strips per window run, process `window_elements` by contiguous element run (lifting per-window lookups out of the surface loop and dropping all three per-frame maps/sets), deduplicate `is_element_private` per contiguous run in `output_elements_screencopy`, and merge the three border maps into `WaylandState::border_state` (removed on `toplevel_destroyed`).
- **Measurements** (vs `496d33a`, n=40):
  - `output_elements` (static cursor): **30.704 us** (IQR 0.340, 30.646-42.327) -> **23.606 us** (IQR 0.072, 23.506-23.695), **-23.1%**
  - `output_elements` (12f anim cursor): **30.358 us** (IQR 0.316, 30.228-32.202) -> **23.541 us** (IQR 0.072, 23.477-23.887), **-22.5%**
  - `output_elements_screencopy` (empty priv): **30.700 us** (IQR 0.475, 30.407-37.958) -> **23.151 us** (IQR 0.097, 23.064-23.554), **-24.6%**
  - `output_elements_screencopy` (2+2 priv): **35.791 us** (IQR 0.585, 35.290-54.252) -> **24.824 us** (IQR 0.085, 24.750-25.055), **-30.6%**
- **Inputs where old and new differ**:
  1. `ProjectionFrame::rebuild` always emits each element's surfaces contiguously, and `retain` preserves contiguity, so rendered elements, rounding entries, border IDs, and commit counters are identical.
  2. Closed windows no longer leave stale entries behind in `border_shapes`.
- **Tests**: Added `border_state_is_cleared_when_toplevel_is_destroyed` and `multi_window_borders_rounding_and_commit_counters` in `crates/infynitae-backend-headless/tests/t1_clip_border.rs` (all 10 tests pass, plus `t1_canonical_rect`, `t1_capture_damage`, `t1_damage_clips`, `t1_window_capture`).

### 4c. Binary search `SurfaceRegistry::surface` and `WaylandState::window` (`e29b80e`)

- **Find**: `SurfaceRegistry::surface` (`crates/infynitae-wayland/src/registry.rs`, called on every visible surface each frame) and `WaylandState::window` (`crates/infynitae-wayland/src/lib.rs`, called via `is_csd_element` per window each frame) linearly scanned `Vec`s whose keys (`SurfaceKey`, `ElementId`) are strictly monotonic and removed only with `retain`.
- **Change**: Replaced `.iter().find(...)` with `.binary_search_by_key(...)`.
- **Measurements** (vs `886f96a`, n=40):
  - `registry.surface` (60 lookups @ 60 surfaces): **0.625 us** (IQR 0.005) -> **0.231 us** (IQR 0.001), **-63.0%**
  - `registry.surface` (180 lookups @ 180 surfaces): **5.750 us** (IQR 0.050) -> **0.965 us** (IQR 0.008), **-83.2%**
  - `state.window` (20 lookups @ 20 windows): **0.070 us** (IQR 0.003) -> **0.061 us** (IQR 0.000), **-12.9%**
  - `state.window` (60 lookups @ 60 windows): **0.612 us** (IQR 0.006) -> **0.218 us** (IQR 0.004), **-64.4%**
  - `output_elements` (20w x 3s, static cursor): **23.606 us** (IQR 0.072) -> **23.009 us** (IQR 0.205), **-2.5%**
- **Inputs where old and new differ**: None; both collections preserve strictly ascending key order by construction.
- **Test**: Added `window_and_registry_binary_search_survive_churn` in `crates/infynitae-backend-headless/tests/t1_window_states.rs` (31 tests pass).

### 4d. Zero-allocation cursor cache lookup and single mutex lock (`ec75553`)

- **Find**: `CursorThemeManager::get_or_load` (`crates/infynitae-wayland/src/cursor.rs`) ran on every event-loop turn (`cursor_animation_due`) and every frame (`cursor_image`), allocating `(name.to_string(), target_size)`, cloning `LoadedCursor` (`Vec<CursorFrame>`, up to 60 frames for Adwaita's `progress`), summing `delay_ms` on every call, and locking `self.cursor_theme` twice (once for `cursor_size()`, once for the lookup).
- **Change**: Replaced the cache with a move-to-front `Vec<(String, u32, Option<LoadedCursor>)>` queried by `&str` via `get_or_load_ref`, precomputed `total_delay_ms` in `LoadedCursor::new`, and computed `target_size` inside the same mutex lock in `named_cursor_due` and `cursor_image_for_scale`.
- **Measurements** (vs `e29b80e`, n=40):
  - `cursor_animation_due` (12-frame animated `wait`): **122.859 ns/call** (IQR 0.686, 121.269-123.863) -> **9.759 ns/call** (IQR 0.081, 9.703-10.542), **-92.1%**
  - `cursor_animation_due` (1-frame static `default`): **66.616 ns/call** (IQR 1.696, 61.333-69.912) -> **8.232 ns/call** (IQR 0.066, 8.226-8.978), **-87.6%**
  - `output_elements` (20w x 3s): **23.475 us/frame** (IQR 0.023; the ~0.11 us saved per cursor call is within ~0.5 us cross-link variance on a 60-surface frame).
- **Inputs where old and new differ**: None. Multi-size lookups and negative cache hits are preserved.
- **Test**: Added `get_or_load_ref_caches_multiple_sizes_and_negative_hits` in `crates/infynitae-wayland/src/cursor.rs` (all 183 unit tests in `infynitae-wayland` and all 6 tests in `t1_cursor_theme` pass).

### 4e. Zero-allocation unchanged check in `ShellServer::refresh` (`3c6eaa8`)

- **Find**: With any subscriber connected (`infynitae-edge`, and now `infynitae restore watch`), `ShellServer::service` (`crates/infynitae-ipc/src/server.rs:257-265`) runs `refresh` every 8 ms while events arrive (mouse moves, video frames, games). Each unchanged refresh built a full JSON `Model::of(core)` (~30 heap allocations per window) and ran `BTreeMap`/`BTreeSet` diffs in `events_to` only to emit zero events.
- **Change**: Stored typed `RawOutput` and `RawElement` snapshots inside `Model` as the single source of truth for `to_value`, and added a zero-allocation `Model::matches(core, locked)` check in `ShellServer::refresh` that skips `Model::of` and `events_to` whenever every shell-visible field matches verbatim (comparing floats by `to_bits()`). Pending window/desktop menu events still run after the check.
- **Measurement** (`t1_shell::bench_service_unchanged_with_subscriber`, release, n=40 runs of 500 calls, 20 mapped windows, 1 subscriber):
  - Old: **9.660 us/call** (IQR 0.387, 9.444-10.510)
  - New: **1.154 us/call** (IQR 0.009, 1.147-1.176), **-8.506 us (-88.1%)**
- **Inputs where old and new differ**: None. Float comparisons use `to_bits()`, which is strictly more conservative than `PartialEq` (`-0.0` vs `+0.0` falls back to `Model::of` + `events_to`).
- **Test**: Added `matches_detects_every_shell_visible_change` in `crates/infynitae-ipc/src/model.rs` covering lock, title, `app_id`, size, anchor, camera, stacking, focus, `on_top`, minimized, and element destruction. All 29 tests in `infynitae-ipc` (5 unit + 24 `t1_shell` integration) pass.

---

## Checks that need a live session

1. **Warm `Super+key` under the real compositor**: press `Super+A`, `Super+Return`, `Super+E`, then edit `~/.config/infynitae/config` with a syntax error and verify the next `Super+key` reports the syntax error immediately rather than using a stale stamp.
2. **XWayland `XAUTHORITY` on a live session**: verify X11 apps open both with `XWAYLAND=true` (existing `infynitae-xauth-*`) and after an `xwayland-satellite` restart creating a newer `infynitae-xauth-*` file.
3. **`infynitae restore watch` idle and active behaviour**:
   - Leave an active session idle for 2+ minutes with `strace -p <pid>` or `powertop` and confirm 0 wake-ups from `infynitae restore watch`.
   - Open/move a window, wait 15 s, and confirm `~/.local/state/infynitae/session.json` updates once.
   - Restart or exit the session and confirm `session.json` still holds the windows that were open before teardown (not an empty list).
4. **Live DRM rendering with rounded corners, borders, and animated Xcursor**: hover a loading window (`wait`/`progress` cursor, e.g. Adwaita 60-frame cursor), move focus between windows with `WINDOW_CORNERS > 0` and `BORDER_WIDTH=1`, close windows, and run OBS/portal screencopy with `PRIVACY_APPS` / `PRIVACY_TITLES` set (including windows with em-dashes in their titles) to verify no visual artifacts or private-window leaks.
5. **Wallpaper on real GPU reset**: if wallpaper SHM release is ever pursued later via a Smithay patch, test GPU reset recovery (amdgpu reset or `recover_renderer`) with both a normal wallpaper and a deleted/temporary file before shipping.
