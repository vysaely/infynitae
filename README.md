# Infynitae

An infinite-canvas Wayland compositor for Arch Linux, written in Rust. Your windows sit on one
endless canvas, and each screen is a camera you pan and zoom over it.

A fresh install is a complete desktop: terminal, launcher, lock screen, wallpaper, screenshots,
screen sharing, clipboard history and session restore. Every piece is a setting you can swap or
turn off, most keys can be rebound, and the whole configuration is one commented file.

**Status:** my daily desktop, tested on my own hardware only. [docs/STATUS.md](docs/STATUS.md)
says what is solid, what is untested and what is missing.

## Install

```bash
git clone https://github.com/vysaely/infynitae.git ~/infynitae
~/infynitae/install.sh
```

The clone can be in any folder: Infynitae runs from the one `install.sh` was run from.

It asks for your password once, then menus show what was found on the machine and what to
install, with what fits it already ticked. After the last menu it runs by itself. Reboot when it
is done:

- **No display manager:** the machine starts at the Infynitae lock screen. To use a login screen with username and password instead (in the lock screen's look, through greetd), run `sudo infynitae-login-screen on` afterwards (`off` restores the tty1 text login).
- **A display manager** (GDM, SDDM…): pick **Infynitae** at its login.

The installer updates the system first, installs the right graphics drivers (NVIDIA included),
and stops before changing anything if there is no internet, disk space or sudo. Its log is
`~/.local/state/infynitae/install.log`.

### Options

With an option, or through `curl -fsSL https://raw.githubusercontent.com/vysaely/infynitae/main/install.sh | bash`,
there are no menus: it installs what fits the machine, minus what the options leave out. The
extras (screen recording, the file manager and viewers, game mode, the Steam, music and chat cards,
Windows and Android programs) come only when chosen: in the menu, or with `--with-<extra>`
([docs/DEFAULT_BUILD.md](docs/DEFAULT_BUILD.md)).

| Flag | Effect |
| :--- | :--- |
| `--no-notifications` `--no-keyring` `--no-automount` `--no-clipboard` `--no-fonts` `--no-terminal` `--no-bluetooth` `--no-power-profiles` `--no-autorotate` `--no-osk` `--no-realtime` `--no-thermal` | Leave out that part |
| `--no-disk-guard` | Leave out the btrfs cleanup/reserve and alerts when systemd-oomd closes an app |
| `--minimal` | Leave out all optional parts above (except disk guard) |
| `--defaults` | No menus: what fits this machine |
| `--timezone=AREA/CITY` | Set the time zone (for example `--timezone=Europe/Kyiv`; later: `infynitae-settings timezone`) |
| `--with-recorder` `--with-files` `--with-viewers` `--with-gamemode` `--with-games` `--with-music` `--with-chat` | Add that extra (later too: `infynitae-update --with-<extra>`) |
| `--with-all` | Add every extra |
| `--replay-buffer` | Keep the last minutes of the screen, saved with `Super + Alt + C` (adds the recorder) |
| `--gaming` | 32-bit graphics drivers for Steam, Wine and 32-bit games (automatic when Steam or Wine is installed; later: `infynitae-drivers --gaming`); adds the Steam card and game mode |
| `--with-foreign-apps` | Windows programs (`.exe`, `.msi`), Android apps (`.apk`) and Flatpak apps, each in a sandbox (umu-launcher, bubblewrap, fuse2 and libsm for AppImages, waydroid, flatpak with Flathub; turns on `--gaming`). Android needs `sudo waydroid init` once afterwards (downloads ~1 GB). See docs/SECURITY.md, "Windows and Android programs" |
| `--snap-pac` | Pre/post btrfs snapshots around pacman runs (`snap-pac`; needs snapper set up for `/`; see [docs/RECOVERY.md](docs/RECOVERY.md)) |
| `--no-autologin` | Log in on tty1 instead of booting to the lock screen |

`./install.sh --help` explains each one.

### Update

```bash
infynitae-update
```

Your config is never overwritten, parts left out at install stay out, and an install made before
the extras existed keeps all of them. The helpers restart in
place with your windows open; at the end it says whether the compositor itself changed (then the
new one runs from the next login or reboot) or nothing needs a restart. Before replacing any
binary in `~/.local/bin`, the old copy is saved as `<name>.previous`; `infynitae-update --rollback`
puts the previous binaries and a clean checkout back without `sudo` (see
[docs/RECOVERY.md](docs/RECOVERY.md)).

## Shortcuts

One rule places the keys: what you use often is on the left hand, what you use rarely on the
right.

| Key | Action |
| :--- | :--- |
| `Super + 1..9` | Focus window slot 1..9 |
| `Super + Shift + 1..9` | Focus cluster slot 1..9 |
| `Super + Space` | Center the focused window at 100% zoom |
| `Super + Shift + Space` | Center the focused window, keep the zoom |
| `Super + Enter` | Maximize the window, or fit the view to it (`SUPER_ENTER_ACTION`) |
| `Super + Shift + Enter` | Fullscreen (you can still pan out of it) |
| `Super + Tab` | Flip between the last two windows (a window asking for attention first) |
| `Super + arrow` | Go to the nearest window that way on the canvas |
| `Super + Shift + Tab` | Overview of all windows |
| `Super + Left drag` | Move a window |
| `Super + Right drag` | Resize a window |
| `Super + Shift + Left / Right drag` | Move / resize a whole cluster |
| `Super + Shift + G` | Sort the focused window's cluster by app: one row per app, every window at its own size |
| `Super + M` | The window menu (keep on top, minimize, maximize, fullscreen, close) of the window under the pointer |
| `Super + Middle drag` | Pan the canvas |
| `Super + Shift + Wheel` | Zoom the canvas |
| Finger on empty canvas | Drag the canvas (two fingers: pinch to zoom) |
| `Super + Q` / `W` / `E` | Terminal / launcher / files |
| `Super + S` | Region screenshot (`Super + Shift + R` too), then marks on it: Enter copies, `Ctrl + S` saves, Escape keeps it without marks; Shift held as you pick skips the marks, `Ctrl + A` takes the whole screen |
| `Super + Shift + S` or `Print` | Screenshot of the whole screen |
| `Super + V` | Clipboard history |
| `Super + A` | Control menu: Wi-Fi, Bluetooth, volume (all sound or one app), sound output, power, battery limit, do not disturb |
| `Super + L` | List of open windows |
| `Super + /` | Shortcut help overlay (`Super + F1` too) |
| `Super + Shift + L` | Lock |
| `Super + Shift + C` | Close the window (an app that does not answer within 5 s: asked whether to end it) |
| `Super + Shift + Delete` | Force close (ends the app, also an X11 app or game, and while an app holds the shortcuts) |
| `Super + Shift + K` | Keep the window on top |
| `Super + Shift + Escape` | System monitor |
| `Super + Shift + P` | Hide the window from screenshots and sharing |
| `Super + Shift + I` | Stay awake |
| `Super + Shift + O` | Tearing for the window while fullscreen: lowest latency for games (`Super + Shift + T` too) |
| `Super + Alt + P` | Start / stop recording (`Super + Alt + R` too) |
| `Super + Alt + C` | Save a replay clip |
| `Super` (held) | Free a cursor a game captured |
| `Super + Shift + Backspace` | Reload the config (windows stay) |
| `Ctrl + Alt + Backspace` | Restart the compositor (windows close) |

## Configuration

Everything is in **`~/.config/infynitae/config`**. Each option is explained there with its
default, and most changes apply as soon as you save. `Super + I` opens the Settings panel in the
edge to change common settings with switches, lists and search, or open the file directly.

```bash
TERMINAL="kitty"                    # apps: "auto" or any command
BIND_TERMINAL="SUPER+RETURN"        # move a shortcut
BIND_LAUNCHER="none"                # free one
EXEC_BROWSER="SUPER+B:firefox"      # add your own
```

## Troubleshooting

`~/.local/state/infynitae/session.log` shows what the compositor saw: the screens it found,
config lines it skipped, errors.

After a crash the session restarts by itself (locked) and a notification says what happened.
The report, with the panic message and the end of the log, is in
`~/.local/state/infynitae/crashes/`; attach it to a bug report. If a newly updated compositor
crashes twice within 5 s at start, `infynitae-session` starts `~/.local/bin/infynitae.previous`
instead and notifies you to run `infynitae-update --rollback`. After three crashes in a row
within 5 s it stops restarting. `infynitae-session stop` ends the session.

## Documentation

| | |
| :--- | :--- |
| [STATUS](docs/STATUS.md) | What works, what is untested, what is missing |
| [ROADMAP](docs/ROADMAP.md) | What comes next, and ideas such as desktops on the canvas |
| [COMPONENTS](docs/COMPONENTS.md) | Every piece of the desktop and what to use instead |
| [WINDOWS](docs/WINDOWS.md) | Where windows open, move and grow, and why |
| [WINDOWS_APPS](docs/WINDOWS_APPS.md) | Windows programs in one folder, and in the launcher |
| [DRIVES](docs/DRIVES.md) | Drives named by Roman numeral (`/mnt/V`) |
| [RECOVERY](docs/RECOVERY.md) | Rolling back Infynitae updates and Arch snapshots |
| [SECURITY](docs/SECURITY.md) | Who may capture the screen, read the clipboard, send input |
| [EDGE_APPS](docs/EDGE_APPS.md) | The edge (panels, cards, widgets): its design and what the old edges did |
| [EDGE_SETTINGS](docs/EDGE_SETTINGS.md) | The Settings panel cards (`Super + I`) |
| [NO_SLOP](docs/NO_SLOP.md) | The rule for everything made here: no padding, nothing invented |
| [DEVELOPMENT](docs/DEVELOPMENT.md) | Layout, building, the test suite and the checks |
| [DECISIONS](docs/DECISIONS.md) | The choices behind how it behaves, and why |
| [foundation/](docs/foundation) | The design specification: invariants, state machines, formulas |

## Acknowledgements

Inspired by [driftwm](https://github.com/malbiruk/driftwm) and
[hyprland-infinitie-desktop-v2](https://github.com/sarodscommits/hyprland-infinitie-desktop-v2).

## License

[MIT](LICENSE) © vysaely
