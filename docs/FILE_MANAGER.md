# Infynitae file manager

`infynitae-files` in `live/files/` is one Rust binary shared between two modes:

- **Stage 1 (portal picker):** `infynitae-files --portal` answers `OpenFile`,
  `SaveFile`, and `SaveFiles` requests from apps through `infynitae-portal`
  ([FILE_PICKER.md](FILE_PICKER.md)).
- **Stage 2 (file manager):** `infynitae-files [PATH]` (plus `--tab PATH`,
  `--select PATH`, and `--new-window`) opens a standalone Wayland file manager
  window sharing the picker's listing, Places sidebar, breadcrumbs, preview
  pane, and live `~/.cache/infynitae/look` theme sync.

An HTML mock-up using the default theme colours is in
[file-manager.html](mockups/file-manager.html).

---

## What ships in Stage 2

### Window layout and live theme

The window uses the same corners, 1 px borders, 16 px line icons, fonts, and
colours from `~/.cache/infynitae/look` as the portal picker and edge. Theme
changes reload live through `LookWatcher` (`inotify`). Drive usage bars switch
from the accent colour to the alert colour at 90% full or higher.

- **Tab strip:** Multiple directory tabs (`Ctrl+T` new tab, `Ctrl+W` close tab,
  `Ctrl+Shift+T` reopen last closed tab, `Ctrl+Tab` / `Ctrl+Shift+Tab` cycle,
  `Alt+1`–`9` jump to tab, middle-click folder or Place to open in a new tab).
- **Toolbar:** Back, Forward, Up, clickable breadcrumbs (`Ctrl+L` to type a
  path with `Tab` completion), folder filter (`Ctrl+F`) with an **All** global
  `plocate` search toggle, Grid/List view (`Ctrl+1` / `Ctrl+2`), Split view
  (`F3` or `Ctrl+\`), Preview pane (`Alt+P`), hidden files (`Ctrl+H`), and New
  folder (`Ctrl+Shift+N`).
- **Left column (Places):** Recent (`~/.local/share/recently-used.xbel`), Home
  and XDG folders plus writable GTK bookmarks (`~/.config/gtk-3.0/bookmarks`),
  **Trash**, and **Drives** (Roman-numeral mounts from `/etc/fstab` and
  `/proc/self/mountinfo`, `/mnt/*` and `/run/media/*`, refreshed live via
  `poll(POLLPRI)`, plus unmounted partitions from `lsblk` that mount on click
  via `udisksctl`).
- **Main file area & Split view:** Folders first, natural number sort
  (`track 2.flac` before `track 10.flac`), List view with sortable Name /
  Modified / Size columns or Grid view with Freedesktop Thumbnail Spec 0.8.0
  thumbnails (`~/.cache/thumbnails/normal/<md5>.png`, 128×128 max, mode `0600`
  atomic write, bounded 128-entry RAM LRU), and live non-recursive `inotify`
  refresh for open directories. Pressing `F3` or `Ctrl+\` opens a side-by-side
  second pane with its own folder, history, selection, filter, view mode, and
  sort order; `Tab` switches active panes and the active pane's path bar shows
  the accent border.
- **Right column (Preview):** Reuses the picker's asynchronous preview pane
  (images, 16 KiB capped text snippets, folder counts, and multi-select totals).

### Safe file operations (`live/files/src/manager/ops.rs`)

`ops.rs` carries no Wayland or Cairo dependency and runs copy/move jobs on a
background thread with live progress updates, pause/resume, cancellation, and
inline conflict prompts.

- **Pre-flight checks:**
  - Walks `(st_dev, st_ino)` ancestors up to `/` (lexical and canonical paths) to
    refuse copying or moving a folder into itself or a descendant, including
    through symlinks.
  - Scans source trees without following symlinks (`symlink_metadata`), skips
    FIFOs/sockets/devices cleanly, and checks cluster-aligned free space via
    `statvfs` before writing a byte.
  - Detects destination filesystem type via `statfs` (`MSDOS_SUPER_MAGIC` for
    FAT32, `EXFAT_SUPER_MAGIC` for exFAT): rejects copying or moving files
    `>= 4 GiB` onto FAT32 before writing a byte, and rejects filenames with
    FAT32/exFAT-forbidden characters (`<>:"|?*`, `\`, control chars, or
    trailing spaces/dots) with a sanitised rename suggestion.
- **Same-filesystem move:** Uses `renameat2(..., RENAME_NOREPLACE)` for O(1)
  moves with zero extra disk space; falls back to the cross-filesystem pipeline
  on `EXDEV`.
- **Copy and cross-filesystem move pipeline:**
  - Opens source with `O_NOFOLLOW`, writes chunks into a hidden sibling temp
    file (`.infynitae-part-<pid>-<seq>`, `O_CREAT | O_EXCL`, mode `0600`),
    preserves mode/timestamps (best-effort on non-POSIX mounts), calls `fsync`,
    publishes atomically via `renameat2` / `rename`, and calls `fsync` on the
    destination directory.
  - On cross-filesystem moves: checks source size/mtime did not change mid-read,
    calls `posix_fadvise(..., POSIX_FADV_DONTNEED)`, reads back the temp file to
    verify its FIPS 180-4 SHA-256 digest, and unlinks the source (and emptied
    source directories bottom-up) only after atomic publish succeeds.
  - On any error or cancellation before publish, an RAII guard unlinks
    `.infynitae-part-*` immediately so partial files never remain.
- **Conflict resolution:** Inline conflict bar offers **Replace** (or **Merge**
  for folder-on-folder), **Keep both** (`name (2).ext`), **Skip**, **Cancel**,
  and **Apply all**.
- **Single-item operations:** Inline rename (`F2`, stem selected before the
  extension, `RENAME_NOREPLACE`), New folder (`Ctrl+Shift+N`), Create empty file
  (`O_CREAT | O_EXCL`), permanent delete (`Shift+Delete` behind an inline
  confirmation bar), and Properties summary card (`Alt+Enter`, hardlink-deduped
  recursive folder size, symlink target, permissions).

### Freedesktop Trash 1.0 (`live/files/src/manager/trash.rs`)

- Resolves `$XDG_DATA_HOME/Trash` (default `~/.local/share/Trash`) for files on
  the home filesystem, and `$topdir/.Trash/<uid>` (only when `.Trash` is a real
  directory with the sticky bit set, never a symlink) or `$topdir/.Trash-<uid>`
  on other mounts.
- Allocates unique entry names with `O_CREAT | O_EXCL` on `info/<name>.trashinfo`,
  writes `[Trash Info]` with percent-encoded `Path=` (preserving raw non-UTF-8
  bytes) and `DeletionDate=YYYY-MM-DDTHH:MM:SS`, calls `fsync`, then moves the
  item into `files/<name>` via `renameat2`.
- Rejects `..` path traversal components when parsing `.trashinfo`.
- Supports browsing **Trash** in Places, **Restore** (recreating missing parent
  folders, removing `.trashinfo` only after the move succeeds), and **Empty
  trash** behind an inline confirmation bar (deleting `files/<entry>` before
  `info/<entry>.trashinfo`).

### Undo stack (`live/files/src/manager/undo.rs`)

- Bounded 50-entry in-memory stack (`Ctrl+Z` or the **Undo** button in the
  status bar) covering rename, move batches, trash batches, empty new folders,
  and empty new files.
- Verifies inode/existence before undoing and refuses without overwriting if the
  user recreated a path or added files to a folder.
- Permanent delete and copy are excluded from undo.

### Opening files and right-click context menu (`live/files/src/manager/launch.rs`)

- Opening a regular file (`Enter` / double-click) invokes `xdg-open` (in
  Infynitae, `live/xdg-open` runs `gio open`, routing `.exe`/`.msi` via
  `infynitae-winapp.desktop`), falling back to `infynitae-winapp run` for
  `.exe`/`.msi` and `infynitae-open-with` when present.
- Right-click context menu (or `Shift+F10` / Menu key) offers **Open**,
  **Open with** (`infynitae-open-with`), **Open in new tab** (folders),
  **Copy**, **Cut**, **Paste**, **Add to apps** / **Remove from apps** (below),
  **Rename**, **Move to trash**, **New folder**,
  **New file**, **Properties**, and **Open terminal here** (resolving `TERMINAL`
  from `~/.config/infynitae/config`, `$TERMINAL`, or the `live/launch.sh`
  fallback list). While it is open it takes the keyboard: arrows, `Tab`, `Home`
  and `End` choose an item, a letter chooses the next item starting with it,
  `Enter` or `Space` runs it, `Esc` closes it.
- Clipboard (`Ctrl+C` / `Ctrl+X` / `Ctrl+V`) exchanges
  `x-special/gnome-copied-files`, `text/uri-list`, and plain text paths over
  Wayland `wl_data_device`.
- **Wayland drag and drop (`live/files/src/manager/dnd.rs`):** Dragging
  selected files (8 px threshold) starts an outgoing `wl_data_device` drag
  offering `text/uri-list` and plain paths (`Copy | Move`). Incoming
  `text/uri-list` drops highlight the hovered folder row, Places folder or
  mounted drive, breadcrumb, or pane directory with a 2 px accent outline,
  move on the same filesystem or copy across filesystems (holding `Ctrl`
  forces copy), skip no-op drops, and run through the background job pipeline.

### Add to apps (`live/files/src/added/`)

One file selected: **Add to apps** puts it in the launcher as
`~/.local/share/applications/infynitae-added-<name>.desktop`, and **Remove from
apps** takes it out, with any entry the program wrote there itself to run the
file and the icons in `~/.local/share/icons/hicolor` that only those entries
name (KeePassXC's AppImage writes both on its first start). The file stays where
it is.

| File | What happens | Row shown when |
|---|---|---|
| `.AppImage` (type 2) | gets the exec bit; name and icon come from its own `.desktop` and icon, read by running its `--appimage-extract` inside bubblewrap (no network, no home folder); a bar offers **Move and add** (to `~/Applications`) | always (reading needs `bwrap`; one whose runtime loads `libfuse.so.2` is refused without `fuse2`, as it could not start; `libsm` is installed for Qt ones, which count on the system having it) |
| `.exe` | name from its version info, icon from its resources (else the file name and a generic icon); runs with `infynitae-windows-run` in a C: drive of its own | `infynitae-windows-run`, `umu-run`, `bwrap` |
| `.msi` | the installer runs; the shortcuts it makes are the apps, each with the icon of the program it starts (read as `infynitae-winapp` reads it); Remove takes the shortcuts and their icons; one that is cancelled or makes no shortcut leaves nothing, its new C: drive goes to the Trash | as `.exe` |
| `.lnk` inside such a C: drive | runs in that drive | as `.exe` |
| `.apk` | installed with `infynitae-android-run`; Waydroid makes the launcher entry; Remove uninstalls it; when Waydroid cannot, Android's own uninstall question opens, and Remove fails if the app is still there two minutes later | `infynitae-android-run`, `waydroid` |
| `.flatpak`, `.flatpakref` | installed for the user, runtimes from the user's Flathub remote (the installer adds it); Flatpak makes the launcher entry; Remove uninstalls it and every runtime no installed app uses (`flatpak uninstall --unused`), its settings in `~/.var/app` stay | `flatpak` |
| program or script with the exec bit | runs as it is (a script in a terminal) | always |

A program started from a `.exe` or `.msi` sees only the file, so a portable
program that needs DLLs or data beside it gets its whole folder (read and
write) as well. The folder is left out when it is a broad one: the home folder,
Downloads, Desktop, Documents, `/tmp`, any XDG user folder, `/` or the top of a
mounted drive. A program in one of those sees only its own file; move it into a
folder of its own to give it its neighbours.

While an app is being added or removed, closing Files warns once; closing it again
leaves that unfinished.

**Remove from apps** moves the C: drive a `.exe` or `.msi` got to the Trash, with
the settings and saves in it. The drive stays when another added app uses it or
when the added file itself is inside it.

Opening a `.exe` that is not added asks once: **Run** or **Add to apps**.

An AppImage entry runs `infynitae-files --run-added FILE`, which sets the exec
bit again (a new version saved over the file may lack it) and then becomes the
AppImage. Renames, moves, their undo and permanent deletes done in Files update
or delete the entry. After a change made elsewhere the launcher leaves the entry
out until the file is back at its path.

### Single-instance IPC, live mounts, global search, and bookmarks (Stage 2b)

- **Single-instance IPC (`live/files/src/manager/ipc.rs`):** Standalone mode
  listens on `$XDG_RUNTIME_DIR/infynitae/files.sock`. Invoking
  `infynitae-files --tab <path>`, `--select <path>`, or a default path forwards
  the request to a live window (opening a new tab, or opening the parent folder
  and selecting the item) and exits 0. Dead sockets are removed automatically;
  `--new-window` always starts a separate window without taking over the socket.
- **Live mount watcher and drive actions (`live/files/src/manager/drives.rs`):**
  Watches `/proc/self/mountinfo` with `poll(POLLPRI)` on a sleeping thread (no
  busy-polling) so plugging or ejecting drives updates Places automatically.
  Unmounted partitions from `lsblk` (excluding swap, LUKS, LVM, and small
  non-removable EFI partitions) appear in Places; clicking one mounts it via
  `udisksctl mount -b <device> --no-user-interaction` on a background thread
  and opens the mounted path. Right-clicking a mounted drive in Places offers
  **Open**, **Open in new tab**, **Eject** / **Unmount**
  (`infynitae-automount eject`, falling back to `udisksctl` or `umount`), and
  **Format** (`infynitae-format-drive` for removable drives).
- **Grid view and Freedesktop Thumbnail Cache (`live/files/src/thumbs.rs`):**
  Per-pane `List` (`Ctrl+1`) and `Grid` (`Ctrl+2`) modes with a toolbar toggle,
  auto-sized columns, arrow-key navigation, and background thumbnail decoding
  (PNG, JPEG, WebP, GIF) backed by `~/.cache/thumbnails/normal/<md5>.png`
  (RFC 1321 MD5 URI keys, mode `0600` atomic write) and a 128-entry RAM LRU.
- **Launcher entry (`live/applications/infynitae-files.desktop`):** Installed
  into `~/.local/share/applications/` by `live/install-lib.sh` when
  `infynitae-files` is built.
- **Global `plocate` search (`live/files/src/manager/search.rs`):** Toggling
  **All** in the search bar runs bounded NUL-delimited `plocate` queries (capped
  at 200 matches), kills in-flight search processes on newer keystrokes, shows
  parent paths beneath results, and reports plainly when `plocate` is missing.
- **GTK bookmark write-back (`live/files/src/places.rs`):** `Ctrl+D` or
  right-click **Bookmark folder** / **Remove bookmark** updates
  `~/.config/gtk-3.0/bookmarks` via atomic temp-file + `fsync` + `rename` with
  percent-encoded `file://` URIs, preserving comments, blank lines, and
  non-`file://` entries.

### Keyboard shortcuts

| Key | Action |
| :--- | :--- |
| `Ctrl+T` / `Ctrl+W` / `Ctrl+Shift+T` | New tab / close tab / reopen closed tab |
| `Ctrl+Tab` / `Ctrl+Shift+Tab`, `Alt+1`–`9` | Next or previous tab / jump to tab |
| `F3` or `Ctrl+\` | Toggle dual-pane split view |
| `Tab` (in split view) | Switch active pane |
| `F2` | Rename selected item inline |
| `Ctrl+C` / `Ctrl+X` / `Ctrl+V` | Copy / cut / paste |
| `Delete` / `Shift+Delete` | Move to Trash / delete permanently (confirms) |
| `Ctrl+Z` | Undo last rename, move, trash, or empty new folder/file |
| `Ctrl+Shift+N` | Create new folder |
| `Ctrl+D` | Bookmark current folder in Places |
| `Alt+Enter` | Open Properties card |
| `Ctrl+L` / `Ctrl+F` | Edit path bar (`Tab` completes) / filter current folder |
| `Ctrl+H` / `Alt+P` | Toggle hidden files / toggle preview pane |
| `Ctrl+1` / `Ctrl+2` | Switch active pane to List / Grid view |
| `Alt+Left` / `Alt+Right` / `Alt+Up` / `Backspace` | Back / forward / parent folder |
| `F5` or `Ctrl+R` | Refresh active tab |
| `Shift+F10` or `Menu` | Open context menu |

---

## Module layout (`live/files/src/`)

```
live/files/src/
  main.rs              CLI dispatch: --portal vs standalone manager (--tab, --select, --new-window)
  look.rs              LOOK_* theme loader + inotify live reload
  draw.rs              Cairo/Pango primitives and 16 px line icons
  ui.rs                Portal picker renderer + shared button/input/preview widgets
  text_input.rs        Single-line editor + Tab path completion
  places.rs            Home, XDG dirs, GTK bookmarks read/write, drive place types
  recent.rs            recently-used.xbel read and atomic write
  thumbs.rs            Freedesktop Thumbnail Spec 0.8.0 disk cache, inline MD5, RAM LRU, worker
  mime.rs              shared-mime-info loader and plain type labels
  fs_list.rs           Async directory worker, .hidden, natural sort
  preview.rs           Async bounded image/text/folder preview worker
  wayland.rs           Portal picker Wayland client
  portal/              Stage 1 FileChooser protocol, filters, state machine
  manager/
    mod.rs             Stage 2 module root
    dnd.rs             Pure drop-target resolution, copy-vs-move device check, no-op drop check
    ipc.rs             Single-instance Unix socket server/client ($XDG_RUNTIME_DIR/infynitae/files.sock)
    drives.rs          /proc/self/mountinfo parser, POLLPRI watcher, eject/format helpers
    search.rs          Bounded, cancellable global plocate search worker
    ops.rs             Safe copy/move/rename/create/delete/properties + SHA-256 + FAT32/exFAT checks
    trash.rs           Freedesktop Trash 1.0 (trash, list, restore, empty)
    undo.rs            Bounded 50-entry undo stack
    launch.rs          xdg-open / infynitae-open-with / infynitae-winapp / TERMINAL + URI clipboard
    state.rs           Pure manager state machine (tabs, split view, shortcuts, jobs, bookmarks, search)
    ui.rs              Cairo/Pango manager renderer and hit-testing
    wayland.rs         Standalone Wayland client, inotify dir watcher, IPC, mount watcher, clipboard
```

---

## Not yet built

The items below remain outside this stage:

- **Drag-and-drop polish:** custom drag icon surface and 700 ms hover
  spring-loading of folders during drag.
- **Disk-queue scheduler and interactive FAT32/exFAT rename prompts:**
  per-physical-disk queueing for > 64 MiB transfers and interactive inline
  rename prompts on FAT32/exFAT collisions (pre-flight rejection with a
  sanitised name suggestion is built).
- **Desktop integration:** `FILE_MANAGER="auto"` prefers `infynitae-files`,
  and `infynitae-portal` answers `org.freedesktop.FileManager1` (`ShowFolders`,
  `ShowItems`, `ShowItemProperties`) whenever `infynitae-files` is installed
  and `FILE_MANAGER` is unset, `auto`, or `infynitae-files`. Still remaining:
  `Settings -> Apps -> Files` updating `inode/directory` and VM tests
  (`tools/vm-edge/pfilemanager.py`).
