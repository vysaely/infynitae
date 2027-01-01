# Edge (`live/edge-apps`)

The Edge is Infynitae's panel, launcher, control menu, notification strip, OSD, and desktop-widget host (`live/edge-apps`, single Rust crate using Cairo/Pango and `wlr-layer-shell`).

## Architecture

- **Panels (`PANEL_<NAME>`):** Each panel sits on a screen edge (`top`, `bottom`, `left`, `right`) and lists cards (`apps/search`, `windows/list`, `settings/network`, `sound/volume`, `settings/bluetooth`, `settings/power`, `settings/session`, `music/playing`, `calendar/month`, `calendar/clock`, `clipboard/history`, `monitor/memory`, `monitor/gpu`, etc.).
- **One surface per output:** One `wlr-layer-shell` `Top` surface per monitor draws open panels, popups, and hover strips. Closed panels shrink their input region to 2 px hover strips (or empty when hover is disabled) and set `KeyboardInteractivity::None`.
- **Keyboard priority:** Key-opened panels request `Exclusive` interactivity until `wl_keyboard::enter` arrives, then demote to `OnDemand`. Hovering over windows or empty desktop does not steal focus; clicking outside the panel or pressing `Escape` closes it and releases focus.
- **Background workers (`wayland/workers.rs`):** D-Bus, `/proc`/sysfs, desktop-entry scanning, and MPRIS queries run off the UI thread so rendering never blocks.
- **Theme colours ([NO_SLOP.md](NO_SLOP.md)):** Every colour comes from the active theme (`live/ui` `Look`); zero hardcoded colour literals.
- **Desktop widgets (`WIDGETS`):** Rendered on a `Bottom` layer surface below windows, configured via `config/config`.

## IPC & commands

- `infynitae-edge <panel>` (or `infynitae-edge panel <panel>`) — toggle a named panel (`apps`, `windows`, `control`, `settings`, etc.)
- `infynitae-edge ask ...` — prompt card for scripts/portals
- `infynitae-edge stop` — stop the running edge daemon
- `infynitae-edge --print-panels` / `--print-theme` — inspect configured panels or resolved theme colours

## Testing

```bash
cd live/edge-apps && cargo test
```

Mock Wayland tests in `src/wayland/` cover multi-output routing, fractional scaling, input regions, keyboard focus/leave, idle wakeups, and card interactions without touching a live desktop.
