# Windows apps in one folder

Windows programs installed outside Steam (an `.exe` or `.msi` from a website) all go into one
Windows folder, and what they install shows in the launcher like any other app. Owner's request,
2026-11-29: "one directory for the whole windows related applications ... easy to just install and
then an application also appears in the launcher". Part 1 is built; part 2 is a design waiting for
the owner's decision.

## Part 1: how it works (built)

It comes with the foreign-apps extra (`install.sh --with-foreign-apps`, or later
`infynitae-update --with-foreign-apps`; [DEFAULT_BUILD.md](DEFAULT_BUILD.md)).

### The folder

One Wine prefix, `~/Games/Windows` unless `WINDOWS_APPS_PREFIX` names another. It is made the first
time a program runs in it (umu-run makes it; this takes a minute). Its `drive_c` is the C: drive of
every program installed there, so they share one registry, one set of fonts and one
`Program Files`.

### Opening a program: `infynitae-winapp run`

Double-clicking an `.exe` or `.msi` in a file manager runs
`infynitae-winapp run FILE`. It starts the file through **umu-run** with Proton:

| What | Where it comes from |
|---|---|
| umu-run | `PATH`, else the copy Faugus Launcher keeps (`~/.local/share/faugus-launcher/umu-run`); with neither, a notification says to install umu-launcher |
| Proton | `WINDOWS_APPS_PROTON`: `auto` (default) is the Proton whose `proton` script changed last in Steam's `compatibilitytools.d` or `steamapps/common` (native Steam, `~/.steam`, Flatpak Steam, and `/usr/share/steam/compatibilitytools.d`); a folder name there or a full path picks one. With none found, umu-run fetches its own UMU-Proton |
| The prefix | `WINEPREFIX` = `WINDOWS_APPS_PREFIX` |
| Always set | `PROTON_USE_XALIA=0`, and `WINEDLLOVERRIDES=tabtip.exe=d` (the touch keyboard froze Java launchers on password fields; a `WINEDLLOVERRIDES` already set is kept after it) |

An `.msi` runs as `msiexec /i FILE`. The program starts in its own folder, or in the working
folder its shortcut names (`--cwd DIR`). When it ends, the Start menu is read once more (below), so
a fresh install shows in the launcher even when the watcher is not running.

The programs here are **not sandboxed**: they run as you, with your files, like a program started
from Faugus, Lutris or Bottles. For a program you do not trust, `infynitae-windows-run` (Open with
"Windows program, in a sandbox", installed with `--with-foreign-apps`) runs it in its own C: drive inside
bubblewrap ([SECURITY.md](SECURITY.md), "Windows and Android programs").

### Installed programs in the launcher: `infynitae-winapp watch`

The session starts `infynitae-winapp watch` (and `infynitae-reload winapps` restarts it, to read a
changed `WINDOWS_APPS_PREFIX`). It ends at once on a PC with neither umu-run nor the folder. It
watches the Start menu folders of the prefix with inotify, so it does nothing until the kernel
says something changed there:

- `drive_c/ProgramData/Microsoft/Windows/Start Menu/Programs` (shortcuts for all users)
- `drive_c/users/*/AppData/Roaming/Microsoft/Windows/Start Menu/Programs` (each user's)

Before those folders exist it watches the nearest folder on the way to them for that one name
only. Half a second after the last change, each shortcut (`.lnk`) becomes
`~/.local/share/applications/infynitae-winapp-<name>.desktop`:

- **Name**: the shortcut's file name, as the Start menu shows it; **Comment**: its description.
- **Icon**: the largest picture in the program's icon (or the icon file the shortcut names), saved
  as `~/.local/share/infynitae/winapp-icons/infynitae-winapp-<name>.png`.
- **Exec**: `infynitae-winapp run --cwd <working folder> <program> <arguments>`; `\` in the
  arguments becomes `/` (Windows reads both in paths). **Path**: the working folder.

A shortcut whose file is removed (an uninstaller ran) has its entry and icon removed. Only entries
with the line `X-Infynitae-Winapp-Link=` are ever changed or removed.

Left out:

- uninstallers: the program is `unins*.exe` (Inno Setup), `*uninstall*.exe` (NSIS and others) or
  `msiexec.exe`, or the shortcut's name contains "uninst"
- readmes, websites and manuals: anything that is not a program (`.exe`, `.bat`, `.cmd`, `.com`),
  and shortcuts named "readme", "website" or "homepage"
- a shortcut whose program is not there (yet), whose target is only in `%VARIABLE%` form or only in
  the Explorer item list, and one whose arguments hold `"`, `` ` ``, `$` or a control character
  (they cannot be written in Exec the same way for the edge, which runs Exec through a shell, and
  for launchers that follow the desktop entry rules)

`infynitae-winapp sync` does one pass by hand and names each shortcut left out and why.

### Settings

```
WINDOWS_APPS_PREFIX="~/Games/Windows"   # the folder [reload]
WINDOWS_APPS_PROTON="auto"              # auto · a folder name, e.g. "GE-Proton10-25" · a path [use]
```

### Install

`live/build-helpers.sh` builds `infynitae-winapp` (crate `live/winapp`). On a PC with umu-run,
`install_winapp` (install and update) puts `live/winapp/infynitae-winapp.desktop` in
`~/.local/share/applications` and, the first time only, makes it the default for
`application/x-ms-dos-executable`, `application/x-msdownload` and `application/x-msi`, also when
another launcher (Faugus) had them. A default you choose after that is kept
(`~/.local/state/infynitae/winapp-default` records that it was done). With `--with-foreign-apps`,
`infynitae-windows-run` stays in "Open with" for the same files.

### Tests

- `live/winapp` (`cargo test`, CI job "Windows apps (Rust)"): shortcut parsing (Wine's form, Unicode
  LinkInfo, the environment block, broken files), Windows paths in the prefix, Windows command-line
  splitting, icons (bitmap and PNG pictures, `.ico`), the skip rules, Exec quoting, entries written,
  rewritten and removed with their shortcuts, the watch plan as the prefix is made, a new shortcut
  waking the watch, and the run command (umu-run, Proton, environment, `.msi`, working folder).
- `tools/test-install-lib`: the handler and its first-time default, with GLib's `gio` in a fake home.
- `tools/test-config-defaults`: the helper's defaults match `config/config`.

## Part 2: our own launcher for Windows apps (design, not built)

Owner, 2026-11-29: "would be nice if we could make our own launcher so all the windows apps
unified". A window that lists what is installed in the Windows folder and does the per-program
things part 1 has no place for. Mock-up: [windows-apps.html](mockups/windows-apps.html) (default
theme colours, every control works on example data).

### What it shows

One window, `infynitae-winapp` started without arguments (and a launcher entry "Windows apps"):

- **Top bar**: the folder (`WINDOWS_APPS_PREFIX`) and the default Proton, with **Add** and
  **Open folder** (the prefix's `drive_c` in the file manager).
- **List** (left): every program part 1 made an entry for, with its icon and name, and where it is
  under `C:`. Typing filters the list.
- **The chosen program** (right):
  - **Start**: runs it as its launcher entry does.
  - **Proton**: "Default (newest)" or one of the Protons found (the same folders as
    `WINDOWS_APPS_PROTON`).
  - **Settings**: arguments; Wayland or X11 (`PROTON_ENABLE_WAYLAND`); extra environment lines
    (`NAME=value`).
  - **Open folder**: the program's own folder in the file manager.
  - **Remove**: runs its uninstaller when part 1 found one (the `unins*.exe` it leaves out of the
    launcher, in the same folder); else deletes its shortcut, which removes its entry. Asks first.

**Add** opens the file picker for an `.exe` or `.msi` and runs it in the folder (an installer); its
shortcuts appear in the list when it ends. A program that needs no installing (a portable `.exe`)
gets an entry directly, with no shortcut file.

### Where the per-program choices live

`~/.config/infynitae/winapps`, one block per program, keyed by its path under the prefix, written
by the window and read by `infynitae-winapp run`, so a launcher entry, a double-click and the window
start a program the same way. Removing a program removes its block.

### Questions for the owner

1. Remove: run the uninstaller only, or also offer to delete what it leaves in `Program Files`?
2. Portable programs from **Add**: copy them into the folder (`C:\Programs\<name>`), or run them
   where they are?
3. Should the list also show games Steam or Faugus installed elsewhere, or only this folder?
4. More than one Windows folder (one per program that needs its own Windows settings), or always one?
