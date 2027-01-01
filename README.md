# Infynitae

An infinite-canvas Wayland compositor and desktop for Arch Linux, written in Rust.
Windows sit on one endless canvas; each monitor is a camera you pan and zoom over it.

Includes a terminal, app launcher, lock screen, wallpaper, screenshots, screen sharing, clipboard
history, and settings panel out of the box. Everything is optional and configured in one file.

**Status:** daily driver, tested on my own hardware. See [docs/STATUS.md](docs/STATUS.md).

## Install

```bash
git clone https://github.com/vysaely/infynitae.git ~/infynitae
~/infynitae/install.sh
```

The installer detects your hardware (including NVIDIA/AMD drivers), lets you pick optional extras in
a menu, and sets up the session. Reboot when it finishes:

- **No display manager:** boots to the Infynitae lock screen (optional greetd login: `sudo infynitae-login-screen on`).
- **Existing display manager (GDM, SDDM, …):** pick **Infynitae** at login.

<details>
<summary>Non-interactive install &amp; flags (<code>./install.sh --help</code>)</summary>

Run with `--defaults` (or pipe `install.sh` via `curl`) to skip menus:

| Flag | Effect |
| :--- | :--- |
| `--defaults` | Install recommended defaults for this machine with no menus |
| `--minimal` | Skip optional components (keeps disk guard) |
| `--no-<part>` | Skip one part (`notifications`, `keyring`, `automount`, `clipboard`, `fonts`, `terminal`, `bluetooth`, `power-profiles`, `autorotate`, `osk`, `realtime`, `thermal`, `disk-guard`, `autologin`) |
| `--with-<extra>` | Add an extra (`recorder`, `files`, `viewers`, `gamemode`, `games`, `music`, `chat`, `foreign-apps`, `all`) |
| `--gaming` | 32-bit GPU drivers, Steam card, and game mode |
| `--replay-buffer` | Instant replay clips saved with `Super + Alt + C` |
| `--timezone=AREA/CITY` | Set timezone (e.g. `Europe/Kyiv`) |
| `--snap-pac` | Pre/post btrfs pacman snapshots ([docs/RECOVERY.md](docs/RECOVERY.md)) |

</details>

## Update & Rollback

```bash
infynitae-update
```

Updates never overwrite your config and keep your chosen install options. Previous binaries are
saved as `<name>.previous` — run `infynitae-update --rollback` to revert without `sudo`.

## Shortcuts

Press `Super + /` anytime to open the built-in shortcut overlay.

| Key | Action |
| :--- | :--- |
| `Super + Middle drag` / `Super + Shift + Wheel` | Pan / zoom the canvas (touch: 1-finger drag, 2-finger pinch) |
| `Super + Left drag` / `Super + Right drag` | Move / resize a window (`+ Shift` for the whole cluster) |
| `Super + Q` / `W` / `E` | Terminal / launcher / files |
| `Super + Space` | Center focused window at 100% zoom (`+ Shift` keeps zoom) |
| `Super + F` | Maximize or fit window (`+ Shift` for fullscreen) |
| `Super + Tab` / `Super + Shift + Tab` | Flip between last two windows / overview of all windows |
| `Super + 1..9` | Focus window slot 1..9 (`+ Shift` for cluster slot 1..9) |
| `Super + arrow` | Focus nearest window in that direction |
| `Super + S` | Region screenshot (`+ Shift` or `Print` for whole screen) |
| `Super + V` / `Super + A` | Clipboard history / control menu (Wi-Fi, Bluetooth, audio, power) |
| `Super + L` | List of open windows |
| `Super + Shift + C` | Close window (`Super + Shift + Delete` to force close) |
| `Super + Shift + L` | Lock screen |

<details>
<summary>All other shortcuts</summary>

| Key | Action |
| :--- | :--- |
| `Super + Shift + Space` | Center the focused window, keep the zoom |
| `Super + Shift + F` | Fullscreen (you can still pan out of it) |
| `Super + Shift + 1..9` | Focus cluster slot 1..9 |
| `Super + Shift + G` | Sort the focused window's cluster by app |
| `Super + M` | Window menu (keep on top, minimize, maximize, fullscreen, close) |
| `Super + /` | Shortcut help overlay (`Super + F1` too) |
| `Super + Shift + S` or `Print` | Screenshot of the whole screen |
| `Super + Shift + Delete` | Force close (ends unresponsive apps, X11 apps, or games) |
| `Super + Shift + K` | Keep the window on top |
| `Super + Shift + Escape` | System monitor |
| `Super + Shift + P` | Hide the window from screenshots and sharing |
| `Super + Shift + I` | Stay awake |
| `Super + Shift + O` | Tearing while fullscreen for lowest game latency (`Super + Shift + T` too) |
| `Super + Alt + P` | Start / stop recording (`Super + Alt + R` too) |
| `Super + Alt + C` | Save a replay clip |
| `Super` (held) | Free a cursor captured by a game |
| `Super + Shift + Backspace` | Reload config (windows stay open) |
| `Ctrl + Alt + Backspace` | Restart the compositor (windows close) |

</details>

## Configuration

All settings live in **`~/.config/infynitae/config`** (auto-reloaded on save), or open Settings
with `Super + I`.

```bash
TERMINAL="kitty"                # "auto" or any command
BIND_TERMINAL="SUPER+RETURN"    # rebind a shortcut
BIND_LAUNCHER="none"            # disable a shortcut
EXEC_BROWSER="SUPER+B:firefox"  # custom shortcut
```

## Logs & Crash Recovery

- Session log: `~/.local/state/infynitae/session.log`
- Crash reports: `~/.local/state/infynitae/crashes/`
- On a crash, the session restarts locked automatically; if a new update crashes twice at startup,
  it falls back to `infynitae.previous`. Run `infynitae-session stop` to exit.

## Documentation

[STATUS](docs/STATUS.md) · [COMPONENTS](docs/COMPONENTS.md) · [WINDOWS](docs/WINDOWS.md) ·
[EDGE_APPS](docs/EDGE_APPS.md) · [EDGE_SETTINGS](docs/EDGE_SETTINGS.md) ·
[RECOVERY](docs/RECOVERY.md) · [SECURITY](docs/SECURITY.md) ·
[DEVELOPMENT](docs/DEVELOPMENT.md) · [ROADMAP](docs/ROADMAP.md) ·
[foundation/](docs/foundation)

## Acknowledgements & License

Inspired by [driftwm](https://github.com/malbiruk/driftwm) and
[hyprland-infinitie-desktop-v2](https://github.com/sarodscommits/hyprland-infinitie-desktop-v2).

[MIT](LICENSE) © vysaely
