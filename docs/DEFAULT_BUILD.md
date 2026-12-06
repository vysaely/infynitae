# The default build and the extras

A new install has the system only: what it takes to log in, run apps, see and manage the machine,
and keep it working. Everything else is an extra, installed only when chosen (owner 2026-12-06:
"i mostly want minimal default build that has purely system related stuff").

## Adding an extra

- At install: `install.sh --with-<extra>` (several may be given), `--with-all` for every extra, or
  tick it in the installer's menu (shown when install.sh runs with no options; extras are not ticked).
- Later: `infynitae-update --with-<extra>`. The choice is saved in
  `~/.local/state/infynitae/install-choices` (the `WITH=` line) and kept by every update.
- Three install.sh options add extras with something else:
  - `--gaming` adds the 32-bit drivers plus the `games` and `gamemode` extras;
  - `--replay-buffer` adds `recorder` and turns the replay buffer on;
  - `--with-foreign-apps` also turns `--gaming` on (Wine needs the 32-bit drivers).

Nothing is ever removed: an update installs the extras chosen now and leaves the rest as it is.

## An install made before the extras

Its `install-choices` file has no `WITH=` line. Its first update counts every extra it did not leave
out with the old `--no-<group>` options as chosen, so it keeps all of them, writes them to `WITH=`,
and builds what it built before. The replay buffer keeps working: the recorder is among them.

## The parts

**System**: in every install (the optional system groups can still be left out with `--no-<group>`).
**Extra**: only with its group. **Unsure**: kept in the default, with the reason.

| Part | Kind | Why | Group |
| :--- | :--- | :--- | :--- |
| Compositor, its crates (`crates/`: core, wayland, ipc, backends) | System | the desktop itself | |
| Session, greeter, login screen (`live/session.sh`, `live/greeter`) | System | starts and logs in | |
| Lock screen (`live/lock`), sleep lock | System | | |
| Portal (`live/portal`), screen sharing, its questions (`live/remote/screenshare-ask`, `remote-desktop-ask`) | System | apps ask for the screen, files and input through it | |
| File picker (`live/files`, `infynitae-files`) | System | the portal's file dialog | |
| Polkit agent (`live/polkit`) | System | password questions | |
| Wallpaper (`live/wallpaper`) | System | | |
| Edge: panels, launcher, notifications, quick settings, settings pages (`live/edge-apps`) | System | the desktop's controls | |
| Edge cards: settings, sound, calendar, system monitor, drives, notifications, windows, clipboard, apps, app cards | System | | |
| Settings page "Recording" | System | hidden while the recorder is not installed | |
| Task manager (`live/tasks`, `live/sysread`) | System | | |
| Screenshots (`live/shot-rs`) | System | | |
| Health check (`live/health`), update check (`live/update-check`), disk guard, OOM alerts | System | keep the machine working | |
| Drives: automount, names, format, disk fix | System | | |
| Bus watch, X11 window process (`live/bus-watch`, `live/xres`) | System | the session and Xwayland apps need them | |
| Display and input: autorotate, on-screen keyboard, battery limit | System | | |
| Package groups notifications, keyring, automount, clipboard, fonts, autorotate, osk, realtime, thermal | System | can be left out with `--no-<group>` | |
| Terminal, Bluetooth, power modes (when the machine has them) | System | can be left out with `--no-<part>` | |
| Btrfs snapshots before updates (snap-pac) | System | not ticked; `--snap-pac` | |
| 32-bit graphics drivers | System | not ticked; `--gaming` (drivers for Steam and Wine) | |
| RustDesk support (`live/remote/50-infynitae-rustdesk.rules`, its restart in the session) | Unsure | remote desktop help, but installed and run only where RustDesk is installed, so it costs nothing elsewhere | |
| Screen recorder and replay buffer (`live/record`: `infynitae-recorder`, `infynitae-record-stream`; ffmpeg, gpu-screen-recorder) | Extra | not needed to use the machine | `recorder` |
| File manager app (thunar, tumbler, previews, archives, phones) | Extra | the file picker covers the system's needs | `files` |
| Viewers (celluloid, ristretto, mousepad) | Extra | apps | `viewers` |
| Game mode (gamemode) | Extra | games | `gamemode` |
| Steam card | Extra | games | `games` |
| Music card | Extra | media | `music` |
| Chat card | Extra | apps | `chat` |
| Windows and Android programs (`live/windows-run`, `android-run`, `sandbox-socket`, `winapp`; umu-launcher, bubblewrap, waydroid) | Extra | running other systems' apps | `foreign-apps` |

## How an extra stays out

- **Packages**: `live/packages-extra.txt` lists each extra's packages; only the chosen ones are
  installed. The foreign-apps packages are in `install-lib.sh` (`FOREIGN_APPS`).
- **Programs**: `live/build-helpers.sh` builds the recorder's stream helper only for `recorder`,
  and `sandbox-socket` and `winapp` only for `foreign-apps`. Their scripts (`infynitae-recorder`,
  `infynitae-windows-run`, `infynitae-android-run`) are installed only for the same groups.
  Without the third argument (CI, a manual run) it builds everything.
- **Edge cards**: the music, Steam and chat cards are Cargo features of `live/edge-apps`
  (`music`, `games`, `chat`; all on in a plain `cargo build`). The installer builds the edge with
  only the chosen ones. A panel that names a card left out of the build shows nothing in its place.
- **At login**: the session starts the replay buffer and the Windows apps watch only when their
  programs are installed. The quick settings' Replay switch shows only when `infynitae-recorder`
  is on PATH.
