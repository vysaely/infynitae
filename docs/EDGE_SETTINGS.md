# Settings (`live/settings` & `infyae-settings`)

Infyae's settings live in a single shell-readable file (`~/.config/infyae/config`, template at `config/config`) and are edited either by hand, via the Settings GUI (`infyae-tasks --settings`, powered by `live/settings`), or through `infyae-settings set <KEY> <VALUE>` (`live/settings.sh`).

## Design

- **Single source of truth (`live/settings`):** The `live/settings` crate defines every setting's key, label, control type (toggle, choice, slider, text, keybind), and apply mode (`After::Save`, `After::Reload(&str)`, `After::Restart`, `After::Use`, or `After::Login`) in `src/pages/*.rs`.
- **Safe writes (`live/settings.sh`):** Writes update or append keys atomically without clobbering unrelated user lines. Removing a key restores the shipped default.
- **Live reload:**
  - `[save]` keys are picked up automatically by the compositor every 250 ms (`reload_config()`), including focus mode, borders, accent, scaling, keymap (`XKB_*`), display scale/mode/rate/transform/layout, VRR, and virtual screen.
  - `[reload]` keys apply via `infyae-reload` (`Super+Shift+Backspace`), such as portal routing, battery limit, autorotate, and OSK.
  - `[restart]` keys (such as `XWAYLAND`) require starting a new session.
- **Theme colours ([NO_SLOP.md](NO_SLOP.md)):** Settings UI reads all colours from the system theme (`live/ui`).
