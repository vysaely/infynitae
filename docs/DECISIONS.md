# Decisions

The choices behind how Infynitae behaves, newest understanding first within each topic. The
architecture decisions (`ADR-*`: why Core is a pure state machine, why fixed-point canvas
coordinates, why cameras move only on trusted input) are in
[foundation/FOUNDATION_DECISIONS.md](foundation/FOUNDATION_DECISIONS.md). Code comments cite
these by date, e.g. "(owner, 2026-10-24)".

## Why it exists

- **Apps may move, resize and maximize their own windows** (owner, 2026-11-02). A title bar drag and an app's edge start the same drag as Super+drag, only while the user holds a press the app owns on that window, so an app can never move itself by its own decision. An app's maximize button does what Super+Enter does, for the focused window only. An app's minimize button hides the focused window until it is picked again (2026-11-07); the bridge does not pass on an X11 app's maximize.
- **Its own compositor, after driftwm's idea** (2026-10-04). driftwm showed the idea: one endless
  canvas you drift over instead of workspaces. Infynitae is a separate compositor so that the
  spatial model (per-screen cameras, clusters, fit, fullscreen panning) and every default are its
  own. An earlier version was a Hyprland plugin; a plugin could not give per-screen cameras,
  constant-time panning or exact hit-testing (see the foundation evidence).
- **Nothing runs that is not needed** (owner, 2026-11-06: "we need 0 resources wasted ... the
  active app in RAM, other stuff only called when needed, not staying in the background"). What
  you look at gets the machine: windows in view draw at their full rate, windows out of view get
  no frames, apps out of sight for 15 s get a lower CPU priority, and a game filling the screen
  gets the GPU first (GPU relief slows the rest only then). Helpers sleep until something
  happens (no polling) or start only when used; a new feature that needs a process running all
  the time has to say why in its commit. Measured 2026-11-06: about 76 MB for all of Infynitae,
  2.7% of a core while drawing a busy desktop at 165 Hz.
- **Modular like a Framework laptop** (owner, 2026-11-06). A part is a module you can leave out,
  and the panels are made of modules listed in one line of the config: since 2026-11-07 every
  panel is a `PANEL_<NAME>="KEY PLACE MODULES"` line (search, favorites, apps, windows,
  clipboard, clock, volume, the switches, tray, notifications, session), the four built-in ones
  changed by it and any other name a new panel with its own key and place. No animation: a panel
  is there at once (owner: "if needed we could add it later").
  A module that cannot do anything on this machine hides itself, and the rest closes up. Lean
  over feature-rich: KDE's widgets are the reference for what, not for how much.
- **Updates never touch your settings** (owner, 2026-11-06, after Hyprland users rewriting their
  config every update). A new setting is added at the end of the config at its default, a
  renamed one keeps your value, and the defaults are in config.template; no setting changes
  meaning under you.
- **Ready by default, every piece your choice.** A fresh install is a whole desktop; each
  app is a setting, each key can be rebound, the optional helpers are switches, and the
  configuration is one commented file. No settings daemons.

## Keys

- **Super+W is the apps, Super+L the windows, Super+Shift+L locks** (owner, 2026-11-01; for a few
  hours that day Super+W was the windows and Super+D the apps, and Super+D is free now). One bar did both, so a search for a window also filled the panel with apps. Now
  Super+W only searches and starts apps, and Super+L only lists and narrows open windows.
  `LAUNCHER` and `BIND_LAUNCHER` follow the apps; `BIND_WINDOWS` moves the list. Without the edge
  Super+L does nothing.
- **Super+Shift+Escape opens a system monitor** (owner, 2026-11-01; `SYSTEM_MONITOR`), also over a
  fullscreen game holding the shortcuts, as a stuck game is when it is needed.
- **The launcher puts what you started often and lately first when you search** (owner, 2026-11-01;
  search only, 2026-11-22: "the launcher is not supposed to be recently started apps only; when
  searching it should"). Results go by how well the name matches (the exact name, then names
  starting with what was typed, then a word starting with it, and so on); within one of these, the
  apps started more often and more lately come first, then by name. The newest start counts 1 and a
  start's weight halves every 20 newer starts; an app's starts add up. With nothing typed the
  launcher shows the apps as before, and Enter starts nothing. Apps count as started only when the
  edge starts them (launcher, favorites, app list, a card's own app button), as there is no other
  record of them:
  `~/.local/state/infynitae/recent-apps`, one "seconds, tab, desktop file" line per start, newest
  first, the newest 200 kept.
- **Often used on the left hand, rare on the right** (2026-10-31). Super+Tab, Q, W, E, A, S, C,
  V and Space are the everyday keys; Super+Shift+L, Shift+O, Shift+P, Shift+I, Alt+P and
  Shift+BackSpace the rare ones. So **Super+S is the region screenshot** (Super+Shift+S the whole
  screen), **Super+Shift+O the tearing toggle** and **Super+Alt+P recording**; the old chords
  (Super+Shift+R, Super+Shift+T, Super+Alt+R) stay as aliases, and a binding of the user's
  (`BIND_*`, `EXEC_*`) still wins over both.
- **Super+Tab works as Alt+Tab on Windows, the canvas as the preview** (2026-11-28, replacing the
  flip between the last two of 2026-11-01). A tap goes to the window used before, so two apps
  are still switched in one press. With Super held, each Tab goes to the next window in the
  order of use, focused and brought into view; Super+Shift+Tab goes back; letting Super go
  puts the chosen window first in the order, and Escape returns to where the first Tab started.
  No thumbnails. **Super+arrow** goes to the
  nearest window that way on the canvas and brings it into view (2026-11-01). **Attention first:** a
  window that opened without the focus (FOCUS_ON_OPEN "user" or "priority" held it back) or
  whose activation was refused wants attention; Super+Tab goes to the most recent such window
  first, brings it into view as Super+1..9 does, and clears its mark; the next Super+Tab goes
  back. A window loses the mark whenever it is focused. The edge marks such a window's tile.
  **With focus following the mouse** (2026-11-01): hover moves the focus only when the pointer
  crosses into something else, so a nudge after Super+Tab keeps its window; and a window counts
  as used only after 0.3 s (or a click), so one the pointer just passed is not the "last window".
- **Super+Q / W / E** start the terminal, launcher and file manager through one dispatcher
  (`live/launch.sh`), so each is a config setting.
- **Super+Shift+C closes, Super+Shift+Delete force-closes** (owner, 2026-11-13: Super+Delete moved to Super+Shift+Delete; 2026-11-01; Super+C and Super+Shift+C from 2026-10-25, Super+Delete for closing before). Force close
  ends the window's client process, pinned by a pidfd so a reused pid is never killed. An X11
  window's process is the one the X server names (X-Resource, `infynitae-xres-pid`), never
  `_NET_WM_PID` alone, and only inside the session: never the satellite or Xwayland
  (2026-11-22, "infynitae is about freedom"). A window asked to close that is still there after
  5 s without answering a ping is asked about: "<title> is not responding", End or Wait.
- **A window that has not drawn is pinged** (2026-12-14): 0.25 s after its first configure, then
  on a doubling wait, seven times in 32 s at most. Waydroid's composer can sleep in a roundtrip
  until the next event of any kind, and Android hung with no window on screen
  (`crates/infynitae-wayland/src/unmapped_ping.rs`).
- **Super+Enter maximizes** (the shipped setting): the window takes the screen's size where it
  covers no other window (2026-11-10). `SUPER_ENTER_ACTION="fit"`, the default of a config
  without the line, makes it the fit toggle of 2026-10-21 (fit the window, again: the view
  before). Super+F was removed, it duplicated Super+Enter.
- **Super+Shift+Enter is native fullscreen** (2026-10-21), and with `FULLSCREEN_PAN` you can still
  pan out of it and use Super+1…9 (2026-10-25).
- **Super+Shift+Tab is the overview** (2026-10-21), except while Super+Tab cycles: there it
  steps back (2026-11-28). `FOCUS_CYCLE_NAVIGATE` makes Super+Tab centre the camera on each window.
- **Super+Space centres the focused window at 100%, Super+Shift+Space keeps the zoom**
  (2026-10-05, restated 2026-10-24). Super+Shift+Middle click no longer resets the zoom
  (2026-10-24).
- **Super+left / Super+right drag move and resize a window, "like Hyprland"** (2026-10-22), from
  the nearest corner; Super+Shift drags the whole cluster. Super+middle during a move pans the
  camera and carries the window (2026-10-22).
- **Clients hear first which formats the screen shows directly** (2026-11-01, Dota was composited
  every frame and stuttered at full FPS): a scanout tranche in the linux-dmabuf feedback, for every
  client, not per surface, as the simple first step. A game asking to tear gets game mode even when
  composited.
- **A client's frame is applied when the GPU has finished it** (2026-11-01, games lost about 1
  frame in 11 at full FPS): until then its window shows the previous frame. Every fullscreen window
  gets game mode, however it is shown. LATENCY_STATS also logs why frames are not shown directly.
- **An app can take the shortcuts while it has focus** (2026-10-25, `keyboard-shortcuts-inhibit`:
  a VM, a remote desktop, a game): its keys go to it until it lets go or loses focus. Every chord
  with Super stays yours, your own `BIND_`/`EXEC_` ones included (2026-11-29: Stalcraft in
  fullscreen "is taking all my hotkeys"; before, only Super+Shift+L, Super+Tab, Super+W, Super+L,
  Super+A and Super+Shift+Delete did), and so do Ctrl+Alt+Backspace (quit) and Ctrl+Alt+F1…
  (terminals); chords without Super (Print, media keys, your Ctrl+Alt+… ones) go to the app.
- **Holding Super frees a cursor a game captured** (2026-10-25, "feel free in my desktop";
  `SUPER_FREES_CURSOR`).

## Windows and focus

- **Focus follows the pointer, and empty canvas unfocuses** (2026-10-25, `FOCUS_FOLLOWS_MOUSE=
  "strict"`, the owner's choice: "strict is really nice"): leaving a game for the canvas lets go
  of its keyboard and cursor at once. `sloppy` keeps the focus over empty canvas, `click` only
  changes it on a click.
- **A window chosen by key takes the window keys until the mouse moves** (2026-11-22, owner: "the
  last used device has the priority over the window"): after Super+arrow, Super+Tab, Super+1..9,
  the window list or a window opened after the launcher was opened by key, Super+Shift+C, force
  close and the window menu by key act on that window wherever the pointer is. A mouse motion
  gives back today's rule: with strict focus, nothing over empty canvas.
- **Only windows you opened take focus and move the camera** (2026-10-24, `FOCUS_ON_OPEN` /
  `TELEPORT_ON_OPEN="user"`): windows from your shortcuts, your launcher or a command in the
  focused terminal; a popup an app opens by itself appears quietly. Since 2026-12-14 also the
  window that follows an app's focused window within a second of its closing: each page of a
  Windows installer is a window of its own.
- **A task bar's click focuses a window like your own click** (2026-10-25,
  `wlr-foreign-toplevel-management`): only from the bar you are using (it has your pointer or
  keyboard); a program in the background can only ask for attention, like any app.
- **A dialog opens over its parent** whatever the placement policy (2026-10-24).
- **An app's next window takes the place of the one that just closed** (2026-10-25: Steam's
  login window becoming the main window), if that place is still in view.
- **Cluster placement by default**: a new window goes to the next free spot beside the others:
  since 2026-11-22 beside the focused window's cluster or the one nearest the pointer, on screen
  when there is room; the first window in a view in its middle. No window moves for it.
  With `CLUSTER_SORT` "app" (2026-11-21, off by default) beside its own app's window when one is
  in view.

## Screen and session

- **Everyday basics work by default, each one a switch** (2026-10-25): a notification daemon
  (`NOTIFICATIONS`, mako when written; the edge by default since 2026-11-13), a keyring (gnome-keyring, started by D-Bus on first use),
  automount (`AUTOMOUNT`, infynitae-automount on udisks2; udiskie before 2026-10-31), the user folders, Noto fonts with emoji, and the control menu
  (`CONTROL_MENU`, Super+A) whose parts appear only when their tool is installed. NetworkManager is
  not installed for you: a machine on iwd or systemd-networkd keeps its networking.

- **The compositor draws the pointer on the console** (T8, 2026-10-22): nothing else does there.
  It uses your cursor theme (`CURSOR_THEME`, `CURSOR_SIZE`, sharp at the screen's scale), and a
  built-in arrow only if the theme cannot be found (2026-10-25). `cursor.rs` reads the theme's
  files itself, only the size in use (2026-11-23; the `xcursor` crate read every size).
- **The session owns its processes** (2026-10-16): everything the compositor starts, and
  everything those start, ends with the session, and nothing outside it is touched. Shutdown is
  orderly: signals reach the event loop through a self-pipe (2026-10-19).
- **The lock screen fails closed** (2026-10-25): with `START_LOCKED`, the session ends if the lock
  cannot be engaged, and only the client holding the lock can unlock or draw the lock surface.
- **One window can be shared** (2026-10-25): drawn by itself at zoom 1, the size of its window
  geometry (its shadow left out), wherever it is on the canvas and whether or not it is in view.
  The first screen's scale. Never a private window, never anything while locked.
- **A capture is never silent** (2026-10-25): while any client captures (the screen, a window, a
  screenshot), every screen shows a red dot, drawn by the compositor and never into a capture, so
  a remote desktop or a share cannot run unseen even when the app shows nothing itself (RustDesk's
  window could not open in this session and its connections ran without any sign). Only the
  replay buffer's helper is left out. Since 2026-10-31 (owner) it is known by the private socket
  the compositor opens for it (`$XDG_RUNTIME_DIR/infynitae/<socket>.recorder`, in a 0700
  directory no sandbox is given), never by an executable's name, which any app could copy.
- **A dead lock screen is started again** (owner, 2026-10-31): when the lock's holder dies
  while locked, the compositor runs the locker itself (`launch.sh lock-screen`), again every 5
  seconds until one holds the lock; until then the screens stay black and locked.
- **Input methods get nothing while locked** (2026-10-25): the keys go to the lock screen past
  an input method's keyboard grab, a virtual keyboard types nothing, and no text input is enabled,
  so no text (the password field included) reaches an input method or comes from one.
- **Layer surfaces** (bars, wallpaper, the launcher) follow decisions L1–L8 (2026-10-21) in
  [foundation/FOUNDATION_ARCHITECTURE.md](foundation/FOUNDATION_ARCHITECTURE.md).

## Security and trust

- **Privileged protocols go only to the apps allowed them** (owner, 2026-10-31;
  [SECURITY.md](SECURITY.md)). Screen capture, clipboard management, virtual input, the input
  method, the window list, display control, layer-shell and the session lock are each a power
  with a list (`ALLOW_*`). An app not allowed one is never shown those globals. Sandboxed apps
  connect through `security-context-v1` and get a power only when their app id is listed; a
  native app is known by its executable's device and inode, never its file name. The default
  lets every native app in (the word `native`) for all powers but the lock, so OBS, screenshot
  tools and `wtype` keep working; a native app runs with the user's rights anyway. Layer-shell
  is a power too: a sandboxed app drawing over every window could imitate a lock or password
  prompt. The lock is Infynitae's own (`infynitae-lock`) and the `SCREEN_LOCKER` command's.

- **Screen sharing asks once per app** (owner, 2026-10-31): the ScreenCast portal always goes
  through infynitae-portal, which asks before an app's first share (`SCREENSHARE_ASK="app"`, the
  new default; it was "false", sharing the first screen at once). "Always" is kept per sandbox
  app id; an app outside a sandbox has no id the portal can trust and is asked every time (the
  remote desktop's shared "(unsandboxed)" entry is gone for the same reason). Only
  xdg-desktop-portal may call the backend.

## Shell IPC

- **JSON lines over a unix socket** (2026-10-20, D1–D9): one JSON object per line, a minimal
  strict parser in-tree, the socket's admission check with rustix, a fixed command set (INC-11).
  Window titles and app ids are reported to the shell.

## How the project is run

- **Solo-project style** (2026-10-25). The phase gates, ratifications and sealed documents of the
  first weeks are in [archive/](archive). Now: the design spec is edited like any other doc and
  kept consistent by `tools/check-foundation-docs`; changes land on `main` once the tests and the
  checks pass; this file records the choices.
- **AI agents do a lot of the work, and nothing lands unreviewed.** Every agent change is read in
  full and must pass the whole test suite and the checks before it is merged.
- **No Python at run time** (2026-10-26): the session's helpers that talked to the compositor
  and restored the session were Python; they are the binary's own subcommands now (`infynitae msg`,
  `infynitae restore`), so the desktop needs no Python. Development tools still use it.
- **The capture dot steps aside over a fullscreen window** (2026-10-26): anything drawn over a
  game keeps it from going to the screen directly (tearing, game mode), so while a screen shows
  a fullscreen window the dot is hidden there and a notification announces the capture once.
- **Smithay patches, by decision** (D-B12-PIN): Smithay 0.7.0 is vendored with eight
  changes, listed in `patches/README.md`. The first four: P1, pointer constraints; P2 (2026-10-26), async page flips for tearing in
  games, which Smithay 0.7 cannot do; P3 (2026-10-26), an EGL context that is lost instead of
  aborted when the GPU resets or runs out of memory; P4 (2026-10-31), that context created at a
  high GPU priority (`EGL_IMG_context_priority`) and the granted one read back, so the desktop
  stays smooth while a game loads the GPU (written 2026-10-30 without a decision, approved
  2026-10-31). P5 to P7 (2026-11-13) are `POLISH_PLAN.md` 6.2's first batch: five unused
  imports, the right xdg error code (upstream `641d2ad`), a constraint's lifetime readable. P8
  (2026-11-15) tells a window losing the keyboard that no modifier is held.
- **Apps must not die with the compositor** (2026-10-26): out of GPU memory (a model training,
  several games), Mesa aborted the compositor and every window closed. The console renderer's
  context is now lost instead (P3, U-009), and the backend makes a new renderer: the screens
  freeze until GPU memory frees up, the windows stay. Qt 6 apps also reconnect after a restart
  (`QT_WAYLAND_RECONNECT`).
- **A new window takes the focus unless you are busy** (2026-10-29, `FOCUS_ON_OPEN="priority"`,
  the new default): windows rank against the focus. One you opened always takes it; with Do Not
  Disturb on (Super+A, a flag file the compositor reads) no other does; a fullscreen window (a
  game, a video) keeps it against all but its own dialogs; otherwise the new window takes it. A
  held window opens without the focus, asks for attention and leaves the camera where it is.
- **A window never moves another window** (2026-11-06, owner): "the only window that is
  supposed to move is the one getting resized", "maximize moves the window itself, not the
  other windows". A resize of any kind and a maximize change only that window; the push along
  the cluster (2026-10-31) is gone. A resize may cover a neighbour; a maximize does not since
  2026-11-09 ("it should fullscreen to the free space nearby"): since 2026-11-10 it takes the
  screen's size where it covers no other window, the view's top left when that is free, else the
  nearest free spot on the canvas, out of view if need be; the camera stays, and Super+Space goes
  to it ("it's supposed to go out of the viewport so I could Super+Space to it and it would be
  fullscreen"; 2026-11-09 to 11-10 it shrank into the free part of the screen instead). Resizing a maximized window
  ends the maximize. New windows still open in free space, and a window that grows by itself
  still moves itself off its neighbours.
- **Cluster layouts, when asked** (2026-11-21, owner: "cluster layouts" and "some auto sorting
  cluster mechanic"): the exception to the rule above, always on the person's asking. Super+G
  (Super+Shift+Space, the key first suggested, keeps the zoom of Super+Space) arranges the focused
  window's cluster, spiral, tiles or line at each press (2026-11-23, owner, in place of tidy, grid and columns), and `infynitae msg arrange` does one
  layout for the edge. Super+G lost its default on 2026-11-23 (owner: "remove super g and keep
  only super shift g"): Super+Shift+G sorts by app, the layouts stay on `BIND_CLUSTER_LAYOUT`. 2026-12-05 (owner: "i want the windows to magnet to each other the closes to each others borders"; by app stacked three apps as three rows): Super+Shift+G pulls the cluster together (magnet), by app moves to `BIND_CLUSTER_BY_APP` with no default key.
  2026-11-28 (owner: "make just proper sorting like 1x1 2x2 3x3 4x4", "just the positions, not
  changing the windows themselves", "dont make it auto fill out the lost window place"): one
  square grid in place of spiral, tiles and line, every window at its own size, empty slots left
  empty; `CLUSTER_SORT` "tidy" removed, nothing re-arranges by itself; "app" (off by default)
  opens a new window beside its app's window in view. Later the same day (owner: "make it
  dynamic so windows go close to where the others are"): the grid is packed, each window at its
  own width in its row and at the row's top, 12 px apart, no column or slot sizes.
  2026-11-29 (owner: "i want to make cluster sort by just magnetizing the closest windows to each
  other as close as possible", "like fill in places around the free space in the cluster";
  replace the grid, pull toward the cluster's middle): the magnet in place of the grid. The
  window nearest the middle stays and the others close up around it, nearest first, each on its
  side where it can; `infynitae msg arrange grid` is no longer accepted. Measured from the
  staying window's centre: from the middle itself, windows at the corners of a square crowd onto
  the empty centre's lines away from the one that stays.
  docs/WINDOWS.md "Cluster layouts".
- **Drag-and-drop is offered** (2026-11-23, owner: Discord's server list "doesnt hold the mouse";
  refused since 2026-10-16). An app drags only while you hold a press on it; the drag goes to the
  window under the pointer and drops there at the release, and the app's drag icon follows the
  pointer. Apps under xwayland-satellite drag the same way. OB-59 in the foundation test plan.
