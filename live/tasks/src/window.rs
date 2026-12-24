//! The Wayland window (`xdg_toplevel`, app id `infynitae-tasks`) on SCTK 0.20 and calloop:
//! software drawing into shared memory, the theme reloaded when `~/.cache/infynitae/look`
//! changes, and a one-second timer that reads the system. The timer stops while the compositor
//! sends no frame callback, which is while the window is not on any screen.

use crate::about::{self, About};
use crate::actions;
use crate::apps::{application_dirs, group, Desktop};
use crate::history::{self, History};
use crate::instance::{self, WindowMode};
use crate::lists::{self, Service, Startup};
use crate::look::{look_path, Look, LookWatcher};
use crate::procs::{read_details, Details, Machine, ProcReader};
use crate::screens::{self, Screen};
use crate::settings;
use crate::state::{Act, Effect, Hit, Press, State};
use crate::system::{space, Lines, SystemReader};
use crate::ui::{self, Facts, Hits, MIN_H, MIN_W};
use infynitae_settings::config::{
    change_command, checkout_dir, file_entries, open_file_command, parse_user_lines, ConfigData,
};
use infynitae_settings::pages::Page;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::channel::{channel, Event, Sender};
use smithay_client_toolkit::reexports::calloop::generic::Generic;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::LoopHandle;
use smithay_client_toolkit::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::pointer::{
    PointerEvent, PointerEventKind, PointerHandler, BTN_LEFT, BTN_RIGHT,
};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::xdg::window::{
    Window, WindowConfigure, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_dispatch2, delegate_registry, registry_handlers};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface};
use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};

const DEFAULT_W: u32 = 1180;
const DEFAULT_H: u32 = 760;
const TICK: Duration = Duration::from_secs(1);
/// The second read comes early, so the first CPU numbers do not take a whole second.
const FIRST_TICK: Duration = Duration::from_millis(300);

/// What a background thread brings back, with what failed before it read.
enum Loaded {
    Startup(Result<Startup, String>, Option<String>),
    Services(Result<Vec<Service>, String>, Option<String>),
    History(Result<History, String>),
    /// a Settings change ran: what failed, if it did
    Changed(Option<String>),
    /// the keys pressed for a shortcut; none when the capture was cancelled
    Captured(Result<Option<String>, String>),
    /// the About page's facts, after what ran before them failed, if it did
    About(Result<About, String>, Option<String>),
    /// the Display page's screens, after the change before them failed, if it did
    Screens(Result<Vec<Screen>, String>, Option<String>),
    /// plain text read from the clipboard off the window's thread
    Pasted(crate::state::TextTarget, Result<String, String>),
}

/// A serialized settings write job run on a dedicated FIFO worker thread so rapid clicks,
/// slider releases, saves, display changes, and Ctrl+Z undos never race on `config` or
/// `settings-changes`.
enum WriteJob {
    Change(Vec<settings::Change>),
    Undo,
    Save,
    Screen(String, String),
}

struct SliderDrag {
    key: &'static str,
    tx: f64,
    tw: f64,
    orig_old: Option<String>,
    orig_val: String,
    pending: Option<settings::Change>,
}

fn spawn_writer(tx: Sender<Loaded>) -> std::sync::mpsc::Sender<WriteJob> {
    let (wtx, wrx) = std::sync::mpsc::channel::<WriteJob>();
    std::thread::spawn(move || {
        while let Ok(job) = wrx.recv() {
            match job {
                WriteJob::Change(changes) => {
                    let failed = changes.iter().find_map(|c| {
                        let line = change_command(&c.key, c.old.as_deref(), &c.new, c.after);
                        actions::run_waiting(&line, &format!("Could not change {}", c.key)).err()
                    });
                    if tx.send(Loaded::Changed(failed)).is_err() {
                        break;
                    }
                }
                WriteJob::Undo => {
                    let failed = match std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .and_then(|h| about::read_last_change(&h))
                    {
                        Some((key, old)) => {
                            let line = about::undo_command(&key, &old);
                            actions::run_waiting(
                                &line,
                                &format!("Could not undo the change of {key}"),
                            )
                            .err()
                        }
                        None => Some("Nothing to undo".into()),
                    };
                    if tx.send(Loaded::About(read_about(), failed)).is_err() {
                        break;
                    }
                }
                WriteJob::Save => {
                    let failed =
                        actions::run_waiting(about::SAVE_COMMAND, "Could not save the settings")
                            .err();
                    if tx.send(Loaded::About(read_about(), failed)).is_err() {
                        break;
                    }
                }
                WriteJob::Screen(line, key) => {
                    let failed =
                        actions::run_waiting(&line, &format!("Could not change {key}")).err();
                    if tx.send(Loaded::Screens(screens::read(), failed)).is_err() {
                        break;
                    }
                }
            }
        }
    });
    wtx
}

/// Reads a list off the window's thread, after `change` if there is one: systemctl takes a
/// while, and a system unit waits for the password.
fn load(
    tx: &Sender<Loaded>,
    tab: Page,
    change: impl FnOnce() -> Result<(), String> + Send + 'static,
) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        let failed = change().err();
        let loaded = match tab {
            Page::Services => Loaded::Services(lists::read_services(), failed),
            Page::History => Loaded::History(history::read()),
            Page::About => Loaded::About(read_about(), failed),
            Page::Display => Loaded::Screens(screens::read(), failed),
            _ => Loaded::Startup(lists::read_startup(), failed),
        };
        // the window closed while this ran: nobody is left to tell
        let _ = tx.send(loaded);
    });
}

fn read_about() -> Result<About, String> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
    Ok(about::read(&home, &checkout_dir(&home)))
}

/// The owner's config file, and the checkout's `config/config` with the shipped defaults.
fn config_paths() -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
    let defaults = checkout_dir(&home).join("config/config");
    Ok((home.join(".config/infynitae/config"), defaults, home))
}

/// The config, the Settings rows this machine shows and the keys only the file has.
fn read_config(state: &mut State, procs: &[crate::procs::Proc]) -> Result<(), String> {
    let (config, defaults, home) = config_paths()?;
    let path = std::env::var("PATH").unwrap_or_default();
    let cfg = ConfigData::read(&config, &defaults, &path);
    let shown: Vec<_> = Page::ALL
        .into_iter()
        .filter(|p| !p.is_task())
        .flat_map(|p| settings::shown(p, &cfg, &home))
        .collect();
    let text = std::fs::read_to_string(&defaults)
        .map_err(|e| format!("Could not read {}: {e}", defaults.display()))?;
    // the Display page shows OUTPUT_SCALE with each screen; hidden table rows stay hidden
    let file_keys = file_entries(&text, |k| {
        k != screens::SCALE_KEY && settings::shown_file_key(k, &cfg)
    });
    state.set_config(cfg, shown, file_keys, procs);
    Ok(())
}

/// Opens the owner's config file in EDITOR, at `key`'s line when there is one and the file has it.
fn open_config_at(key: Option<&str>) -> Result<(), String> {
    let (config, _, _) = config_paths()?;
    let line = std::fs::read_to_string(&config)
        .ok()
        .and_then(|t| parse_user_lines(&t).get(key?).copied());
    let editor = std::env::var("EDITOR").ok();
    actions::open_shell(
        &open_file_command(editor.as_deref(), &config, line),
        "the editor",
    )
}

/// Everything read from the system, and the clock between reads.
struct Readers {
    procs: ProcReader,
    system: SystemReader,
    system_loaded: bool,
    desktop: Desktop,
    machine: Machine,
    boot: Option<i64>,
    lines: Lines,
    spaces: Vec<Option<(u64, u64)>>,
    service_mem: Vec<Option<u64>>,
    started: Option<String>,
    details: Option<Details>,
    passwd: String,
    passwd_loaded: bool,
    last_tab: Option<Page>,
    last_chosen: Option<(u32, u64)>,
    last_services_len: usize,
    perf_ticks: u64,
    last: Option<Instant>,
}

impl Readers {
    fn new(mode: WindowMode) -> Self {
        let proc_dir = Path::new("/proc");
        let machine = Machine::this();
        let is_tasks = mode == WindowMode::Tasks;
        let system = if is_tasks {
            let fstab = std::fs::read_to_string("/etc/fstab").unwrap_or_default();
            SystemReader::new(
                PathBuf::from("/proc"),
                Path::new("/sys"),
                &fstab,
                Path::new("/usr/share/libdrm/amdgpu.ids"),
            )
        } else {
            SystemReader::empty()
        };
        Self {
            procs: ProcReader::new(proc_dir, Path::new(crate::procs::KFD_DIR), machine),
            system,
            system_loaded: is_tasks,
            desktop: if is_tasks {
                Desktop::load(&application_dirs())
            } else {
                Desktop::default()
            },
            machine,
            boot: if is_tasks {
                std::fs::read_to_string("/proc/stat")
                    .ok()
                    .and_then(|t| actions::boot_time(&t))
            } else {
                None
            },
            lines: Lines::default(),
            spaces: Vec::new(),
            service_mem: Vec::new(),
            started: None,
            details: None,
            passwd: String::new(),
            passwd_loaded: false,
            last_tab: None,
            last_chosen: None,
            last_services_len: 0,
            perf_ticks: 0,
            last: None,
        }
    }

    fn ensure_system(&mut self) {
        if !self.system_loaded {
            let fstab = std::fs::read_to_string("/etc/fstab").unwrap_or_default();
            self.system = SystemReader::new(
                PathBuf::from("/proc"),
                Path::new("/sys"),
                &fstab,
                Path::new("/usr/share/libdrm/amdgpu.ids"),
            );
            self.system.read(0.0);
            self.system_loaded = true;
        }
    }

    /// One read of what the active Tasks tab shows.
    fn read(&mut self, state: &mut State) {
        if !matches!(state.tab, Page::Processes | Page::Performance) {
            return;
        }
        let now = Instant::now();
        let elapsed = self.last.map_or(0.0, |l| (now - l).as_secs_f64());
        self.last = Some(now);
        // On Performance, scan /proc processes only every 3rd tick (3s) for the "Busiest" footer
        // instead of walking every process and DRM fdinfo every second.
        let scan_procs = state.tab == Page::Processes || self.perf_ticks.is_multiple_of(3);
        if state.tab == Page::Performance {
            self.perf_ticks = self.perf_ticks.wrapping_add(1);
        }
        if scan_procs {
            // disk use is a file more a process: read only for the app the right card shows
            let io_for: Vec<u32> = match state.selected_group() {
                Some(g) if state.tab == Page::Processes => g
                    .procs
                    .iter()
                    .filter_map(|&i| self.procs.procs.get(i).map(|p| p.pid))
                    .collect(),
                _ => Vec::new(),
            };
            let procs = self.procs.read(elapsed, &self.desktop, &io_for);
            let groups = group(procs, &self.desktop.names, self.machine.uid);
            state.set_groups(groups, procs);
        }
        self.system.read(elapsed);
        self.lines.push(&self.system.now);
        self.read_shown(state, true);
    }

    /// What only the open tab shows, read again on timer tick (`force = true`) or when the tab,
    /// service list, or chosen process actually changed (avoiding disk/cgroup I/O per keystroke).
    fn read_shown(&mut self, state: &State, force: bool) {
        let tab_changed = self.last_tab != Some(state.tab);
        self.last_tab = Some(state.tab);

        if state.tab == Page::About {
            self.ensure_system();
        }
        if force || tab_changed {
            self.system.read_cpu_details(state.tab == Page::Performance);
            self.spaces.clear();
            if state.tab == Page::Performance {
                self.spaces
                    .extend(self.system.drives.iter().map(|d| space(&d.mount)));
            }
        }

        let services_len = state.services.as_ref().map_or(0, Vec::len);
        if force || tab_changed || services_len != self.last_services_len {
            self.last_services_len = services_len;
            self.service_mem.clear();
            if let (Page::Services, Some(list)) = (state.tab, &state.services) {
                self.service_mem.extend(list.iter().map(|s| {
                    let group = s.cgroup.as_ref()?;
                    std::fs::read_to_string(format!("/sys/fs/cgroup{group}/memory.current"))
                        .ok()?
                        .trim()
                        .parse()
                        .ok()
                }));
            }
        }
        // the chosen process's start, else the selected app's first process's
        let start = match state.chosen {
            Some((_, start)) => Some(start),
            None => state
                .selected_group()
                .and_then(|g| g.procs.first())
                .and_then(|&i| self.procs.procs.get(i))
                .map(|p| p.start),
        };
        self.started = start.and_then(|start| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?;
            actions::started_words(
                self.boot?,
                start,
                self.machine.clk_tck,
                now.as_secs() as i64,
            )
        });
        // users by name, cached once while the Details table or a chosen process shows them
        if state.tab == Page::Processes
            && (state.table_on || state.chosen.is_some())
            && !self.passwd_loaded
        {
            if let Ok(text) = std::fs::read_to_string("/etc/passwd") {
                self.passwd = text;
            }
            self.passwd_loaded = true;
        }
        // the chosen process's own files, read only when chosen changes or on timer tick
        let chosen_now = if state.tab == Page::Processes {
            state.chosen
        } else {
            None
        };
        if force || tab_changed || chosen_now != self.last_chosen {
            self.last_chosen = chosen_now;
            self.details = chosen_now.and_then(|(pid, start)| {
                read_details(Path::new("/proc"), pid, start, &self.passwd)
            });
        }
    }

    fn facts(&self) -> Facts<'_> {
        Facts {
            procs: &self.procs.procs,
            system: &self.system,
            lines: &self.lines,
            spaces: &self.spaces,
            service_mem: &self.service_mem,
            started: self.started.as_deref(),
            details: self.details.as_ref(),
            passwd: &self.passwd,
        }
    }
}

struct App {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    cursor_shape_mgr: Option<WpCursorShapeManagerV1>,
    viewport: Option<WpViewport>,
    fractional_scale: Option<WpFractionalScaleV1>,

    window: Window,
    pool: SlotPool,
    width: u32,
    height: u32,
    scale_120: u32,
    configured: bool,
    dirty: bool,
    /// what the frame on screen showed, on a list tab (`ui::read_view`)
    drawn: Option<String>,
    quit: bool,
    /// a frame callback was asked for and has not come: the window may not be on screen
    frame_pending: bool,
    /// the screens the window is on
    outputs: Vec<wl_output::WlOutput>,
    /// it has left the last of them. Infynitae still answers frame callbacks then, once a second.
    off_screen: bool,
    /// the timer stopped because the window is hidden; being seen starts it again
    asleep: bool,

    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    cursor_device: Option<WpCursorShapeDeviceV1>,
    pointer_serial: Option<u32>,
    last_cursor: Option<Shape>,
    modifiers: Modifiers,
    hover: Option<(f64, f64)>,
    hover_hit: Option<Hit>,
    scroll_accum: f64,
    dragging_slider: Option<SliderDrag>,
    hits: Hits,

    look: Look,
    state: State,
    readers: Readers,
    loads: Sender<Loaded>,
    writes: std::sync::mpsc::Sender<WriteJob>,
    handle: LoopHandle<'static, App>,
    qh: QueueHandle<App>,
}

fn needs_live_timer(state: &State) -> bool {
    state.mode == WindowMode::Tasks && matches!(state.tab, Page::Processes | Page::Performance)
}

fn start_timer(handle: &LoopHandle<'static, App>, first: Duration) -> Result<(), String> {
    handle
        .insert_source(Timer::from_duration(first), |_, _, app| {
            // Only Processes and Performance need live 1-second polling.
            if app.frame_pending || app.off_screen || !needs_live_timer(&app.state) {
                app.asleep = true;
                return TimeoutAction::Drop;
            }
            app.readers.read(&mut app.state);
            let view = app.read_view();
            app.dirty |= view.is_none() || view != app.drawn;
            if !app.dirty {
                app.ask_if_shown();
            }
            TimeoutAction::ToDuration(TICK)
        })
        .map(drop)
        .map_err(|e| format!("timer failed: {e}"))
}

pub fn run(mode: WindowMode, page: Option<Page>) -> Result<(), String> {
    let conn =
        Connection::connect_to_env().map_err(|e| format!("Wayland connection failed: {e}"))?;
    let (globals, event_queue) =
        registry_queue_init::<App>(&conn).map_err(|e| format!("Wayland registry failed: {e}"))?;
    let qh = event_queue.handle();

    let compositor =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("wl_compositor missing: {e}"))?;
    let xdg_shell =
        XdgShell::bind(&globals, &qh).map_err(|e| format!("xdg_wm_base missing: {e}"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("wl_shm missing: {e}"))?;
    let viewporter: Option<WpViewporter> = globals.bind(&qh, 1..=1, ()).ok();
    let fractional_mgr: Option<WpFractionalScaleManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
    let cursor_shape_mgr: Option<WpCursorShapeManagerV1> = globals.bind(&qh, 1..=1, ()).ok();

    let surface = compositor.create_surface(&qh);
    let viewport = viewporter
        .as_ref()
        .map(|vp| vp.get_viewport(&surface, &qh, ()));
    let fractional_scale = fractional_mgr
        .as_ref()
        .map(|fm| fm.get_fractional_scale(&surface, &qh, ()));
    let window = xdg_shell.create_window(surface, WindowDecorations::None, &qh);
    window.set_title(mode.title());
    window.set_app_id(mode.app_id());
    window.set_min_size(Some((MIN_W, MIN_H)));
    window.commit();

    let pool = SlotPool::new((DEFAULT_W * DEFAULT_H * 4) as usize, &shm)
        .map_err(|e| format!("shm pool failed: {e}"))?;
    let mut event_loop: EventLoop<'static, App> =
        EventLoop::try_new().map_err(|e| format!("event loop failed: {e}"))?;
    let handle = event_loop.handle();
    WaylandSource::new(conn.clone(), event_queue)
        .insert(handle.clone())
        .map_err(|e| format!("WaylandSource failed: {e}"))?;

    if let Some(watcher) = look_path().and_then(LookWatcher::watch) {
        handle
            .insert_source(
                Generic::new(watcher, Interest::READ, Mode::Level),
                |_, watcher, app| {
                    if let Some(updated) = watcher.poll_changed() {
                        if updated != app.look {
                            app.look = updated;
                            app.dirty = true;
                        }
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|e| format!("theme watcher failed: {e}"))?;
    }

    let (loads, loaded) = channel();
    let writes = spawn_writer(loads.clone());
    handle
        .insert_source(loaded, |event, _, app| {
            if let Event::Msg(l) = event {
                app.loaded(l);
            }
        })
        .map_err(|e| format!("list channel failed: {e}"))?;

    // the socket file this window made, removed when it closes
    let mut page_socket = None;
    if let Some(socket) = instance::page_socket_for(mode) {
        match instance::listen(&socket) {
            Ok(listener) => {
                page_socket = Some(socket);
                handle
                    .insert_source(
                        Generic::new(listener, Interest::READ, Mode::Level),
                        |_, listener, app| {
                            while let Ok((stream, _)) = listener.accept() {
                                match instance::read_page(stream) {
                                    Ok(Some(p)) if app.state.mode.includes(p) => {
                                        let fx = app.state.open_page(p);
                                        app.changed(fx);
                                    }
                                    Ok(Some(_)) | Ok(None) => {}
                                    Err(e) => app.state.message = Some(e),
                                }
                            }
                            Ok(PostAction::Continue)
                        },
                    )
                    .map_err(|e| format!("page socket failed: {e}"))?;
            }
            Err(e) => eprintln!("infynitae-tasks: --page will not reach this window: {e}"),
        }
    }

    let state = State::new_in_mode(Machine::this().uid, mode);
    let readers = Readers::new(mode);
    let initial_asleep = !needs_live_timer(&state);
    if !initial_asleep {
        start_timer(&handle, FIRST_TICK)?;
    }

    let mut app = App {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        shm,
        cursor_shape_mgr,
        viewport,
        fractional_scale,
        window,
        pool,
        width: DEFAULT_W,
        height: DEFAULT_H,
        scale_120: 120,
        configured: false,
        dirty: true,
        drawn: None,
        quit: false,
        frame_pending: false,
        outputs: Vec::new(),
        off_screen: false,
        asleep: initial_asleep,
        keyboard: None,
        pointer: None,
        cursor_device: None,
        pointer_serial: None,
        last_cursor: None,
        modifiers: Modifiers::default(),
        hover: None,
        hover_hit: None,
        scroll_accum: 0.0,
        dragging_slider: None,
        hits: Hits::default(),
        look: Look::load(),
        state,
        readers,
        loads,
        writes,
        handle,
        qh,
    };

    let start_page = page.unwrap_or_else(|| mode.default_page());
    if start_page != app.state.tab {
        let fx = app.state.open_page(start_page);
        app.changed(fx);
    } else if mode == WindowMode::Settings {
        let mut init_fx = vec![Effect::ReadConfig];
        if matches!(start_page, Page::About | Page::Display | Page::Services) {
            init_fx.push(Effect::Load(start_page));
        }
        app.changed(init_fx);
    }

    let mut listed = false;
    while !app.quit {
        if app.configured && app.dirty && !app.frame_pending {
            app.draw()?;
            if !listed {
                listed = true;
                if mode == WindowMode::Tasks && needs_live_timer(&app.state) {
                    app.readers.read(&mut app.state);
                    app.dirty = true;
                }
            }
        }
        event_loop
            .dispatch(None, &mut app)
            .map_err(|e| format!("event loop failed: {e}"))?;
    }
    if let Some(socket) = page_socket {
        // a later start would find the file and replace it, so a failure here costs nothing
        let _ = std::fs::remove_file(socket);
    }
    Ok(())
}

impl App {
    fn draw(&mut self) -> Result<(), String> {
        let wl_surf = self.window.wl_surface().clone();
        let look = &self.look;
        let state = &self.state;
        let facts = self.readers.facts();
        let hover = self.hover;
        self.hits = infynitae_ui::surface::draw_shm_frame(
            &mut self.pool,
            &wl_surf,
            self.viewport.as_ref(),
            Some(&self.qh),
            self.width,
            self.height,
            self.scale_120,
            |cr, w, h| ui::render(cr, look, state, &facts, w, h, hover),
        )?;
        self.frame_pending = true;
        self.dirty = false;
        self.drawn = self.read_view();
        self.hover_hit = self.hover.and_then(|(x, y)| self.hits.at(x, y));
        self.update_cursor();
        Ok(())
    }

    /// A frame callback with nothing drawn: without one a hidden window would go on reading.
    fn ask_if_shown(&mut self) {
        let wl_surf = self.window.wl_surface();
        wl_surf.frame(
            &self.qh,
            smithay_client_toolkit::compositor::FrameCallbackData(wl_surf.clone()),
        );
        wl_surf.commit();
        self.frame_pending = true;
    }

    fn read_view(&self) -> Option<String> {
        ui::read_view(&self.state, &self.readers.facts(), history::minute_now())
    }

    /// The compositor showed the last frame.
    fn shown(&mut self) {
        self.frame_pending = false;
        self.wake();
    }

    /// A window that was hidden, or on a non-live tab, reads at once when Processes or Performance opens.
    fn wake(&mut self) {
        if !self.frame_pending
            && !self.off_screen
            && needs_live_timer(&self.state)
            && std::mem::take(&mut self.asleep)
        {
            self.readers.read(&mut self.state);
            self.dirty = true;
            if let Err(e) = start_timer(&self.handle, TICK) {
                self.state.message = Some(e);
            }
        }
    }

    fn loaded(&mut self, loaded: Loaded) {
        let failed = match loaded {
            Loaded::Startup(Ok(s), failed) => {
                self.state.startup = Some(s);
                failed
            }
            Loaded::Services(Ok(v), failed) => {
                self.state.set_services(v);
                failed
            }
            Loaded::History(Ok(h)) => {
                self.state.history = Some(h);
                None
            }
            Loaded::Startup(Err(e), failed) => {
                if self.state.startup.is_none() {
                    self.state.startup = Some(Startup::default());
                }
                Some(failed.unwrap_or(e))
            }
            Loaded::Services(Err(e), failed) => {
                if self.state.services.is_none() {
                    self.state.services = Some(Vec::new());
                }
                Some(failed.unwrap_or(e))
            }
            Loaded::History(Err(e)) => {
                if self.state.history.is_none() {
                    self.state.history = Some(History::default());
                }
                Some(e)
            }
            // an undo changes the config: read again with the facts
            Loaded::About(about, failed) => match about {
                Ok(a) => {
                    self.state.about = Some(a);
                    read_config(&mut self.state, &self.readers.procs.procs)
                        .err()
                        .or(failed)
                }
                Err(e) => {
                    if self.state.about.is_none() {
                        self.state.about = Some(About::default());
                    }
                    Some(failed.unwrap_or(e))
                }
            },
            // a change writes the config: read again with the screens
            Loaded::Screens(read, failed) => match read {
                Ok(list) => {
                    self.state.screens = Some(list);
                    read_config(&mut self.state, &self.readers.procs.procs)
                        .err()
                        .or(failed)
                }
                Err(e) => {
                    self.state.screens = Some(Vec::new());
                    Some(failed.unwrap_or(e))
                }
            },
            // the file is read again: what was shown at once is now what it holds
            Loaded::Changed(failed) => {
                if let (Some(about), Some(home)) =
                    (self.state.about.as_mut(), std::env::var_os("HOME"))
                {
                    about.last_change = about::read_last_change(Path::new(&home));
                }
                read_config(&mut self.state, &self.readers.procs.procs)
                    .err()
                    .or(failed)
            }
            Loaded::Captured(got) => {
                let fx = self.state.captured(got);
                self.apply(fx);
                None
            }
            Loaded::Pasted(target, got) => match got {
                Ok(text) => {
                    let fx = self
                        .state
                        .apply_paste(target, &text, &self.readers.procs.procs);
                    self.apply(fx);
                    None
                }
                Err(e) => Some(e),
            },
        };
        if failed.is_some() {
            self.state.message = failed;
        }
        self.state.scroll_by(0, self.hits.page);
        self.readers.read_shown(&self.state, true);
        self.dirty = true;
    }

    fn apply(&mut self, effects: Vec<Effect>) {
        for e in effects {
            let failed = match e {
                Effect::Signal(sig, name, pids) => {
                    actions::send(Path::new("/proc"), sig, &name, &pids)
                }
                Effect::Lower(pid, start, nice) => {
                    let res = actions::lower_priority(Path::new("/proc"), pid, start, nice);
                    if res.is_ok() {
                        self.readers.last_chosen = None;
                    }
                    res.err()
                }
                Effect::OpenFolder(pid) => actions::program_folder(Path::new("/proc"), pid)
                    .and_then(|dir| actions::open_folder(&dir))
                    .err(),
                Effect::Load(tab) => {
                    load(&self.loads, tab, || Ok(()));
                    None
                }
                Effect::Toggle(i) => {
                    if let Some(item) = self.state.startup.as_ref().and_then(|s| s.items.get(i)) {
                        let (source, on) = (item.source.clone(), !item.on);
                        load(&self.loads, Page::Startup, move || {
                            lists::set_startup(&source, on)
                        });
                    }
                    None
                }
                Effect::Service(i, verb) => {
                    if let Some(s) = self.state.services.as_ref().and_then(|v| v.get(i)) {
                        let (unit, system) = (s.unit.clone(), s.system);
                        load(&self.loads, Page::Services, move || {
                            lists::change_service(&unit, system, verb)
                        });
                    }
                    None
                }
                Effect::ReadConfig => read_config(&mut self.state, &self.readers.procs.procs).err(),
                Effect::Change(changes) => {
                    let _ = self.writes.send(WriteJob::Change(changes));
                    None
                }
                Effect::Capture => {
                    let tx = self.loads.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(Loaded::Captured(actions::capture_chord()));
                    });
                    None
                }
                Effect::Screen(line, key) => {
                    let _ = self.writes.send(WriteJob::Screen(line, key));
                    None
                }
                Effect::OpenFile(key) => open_config_at(Some(&key)).err(),
                Effect::Run(Act::Update) => {
                    actions::open_shell(about::UPDATE_COMMAND, "the terminal").err()
                }
                Effect::Run(Act::OpenConfig) => open_config_at(None).err(),
                Effect::Run(Act::Save) => {
                    let _ = self.writes.send(WriteJob::Save);
                    None
                }
                Effect::Run(Act::Undo) => {
                    let _ = self.writes.send(WriteJob::Undo);
                    None
                }
                Effect::Run(Act::ExportHistory) => {
                    let h = self.state.history.clone().unwrap_or_default();
                    match history::export_csv(&h) {
                        Ok(path) => Some(format!("Saved {}", path.display())),
                        Err(e) => Some(e),
                    }
                }
                Effect::Run(Act::ClearHistory) => match history::clear() {
                    Ok(()) => {
                        self.state.history = Some(History::default());
                        Some("Cleared saved history and logs".to_string())
                    }
                    Err(e) => Some(e),
                },
                Effect::Log(i) => self
                    .state
                    .services
                    .as_ref()
                    .and_then(|v| v.get(i))
                    .and_then(|s| actions::open_log(&s.unit, s.system).err()),
                Effect::Copy(text) => actions::copy(&text).err(),
                Effect::CopyCommand => self
                    .readers
                    .details
                    .as_ref()
                    .and_then(|d| actions::copy(&d.command).err()),
                Effect::PasteText(target) => {
                    let tx = self.loads.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(Loaded::Pasted(target, actions::paste()));
                    });
                    None
                }
            };
            if failed.is_some() {
                self.state.message = failed;
            }
        }
    }

    /// After a key or click: what it asked for, and what the new view needs read.
    fn changed(&mut self, effects: Vec<Effect>) {
        self.apply(effects);
        self.readers.read_shown(&self.state, false);
        self.dirty = true;
        self.wake();
    }

    fn key(&mut self, event: KeyEvent) {
        let m = self.modifiers;
        let ctrl_key = if m.ctrl {
            event
                .keysym
                .key_char()
                .and_then(infynitae_ui::search::shortcut_latin)
        } else {
            None
        };
        if matches!(ctrl_key, Some('q' | 'w')) {
            self.quit = true;
            return;
        }
        if ctrl_key == Some('v') {
            self.state.menu = None;
            self.state.confirm = None;
            let target = match self.state.typing {
                Some((key, _)) => crate::state::TextTarget::Setting(key),
                None => crate::state::TextTarget::Search,
            };
            let tx = self.loads.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Loaded::Pasted(target, actions::paste()));
            });
            self.dirty = true;
            return;
        }
        if ctrl_key == Some('c') {
            if let Some((_, text)) = &self.state.typing {
                if !text.is_empty() {
                    if let Err(e) = actions::copy(text) {
                        self.state.message = Some(e);
                    }
                    self.changed(Vec::new());
                }
                return;
            }
            if !self.state.search.is_empty() {
                if let Err(e) = actions::copy(&self.state.search) {
                    self.state.message = Some(e);
                }
                self.changed(Vec::new());
                return;
            }
            if self.state.tab == infynitae_settings::pages::Page::Processes {
                self.changed(vec![Effect::CopyCommand]);
                return;
            }
        }
        if ctrl_key == Some('z') {
            if self.state.typing.is_none()
                && self.state.search.is_empty()
                && self.state.menu.is_none()
                && self.state.capturing.is_none()
            {
                self.changed(vec![Effect::Run(crate::state::Act::Undo)]);
            }
            return;
        }
        let press = match event.keysym {
            Keysym::Up | Keysym::KP_Up => Press::Up,
            Keysym::Down | Keysym::KP_Down => Press::Down,
            Keysym::Left | Keysym::KP_Left => Press::Left,
            Keysym::Right | Keysym::KP_Right => Press::Right,
            Keysym::Home | Keysym::KP_Home => Press::Home,
            Keysym::End | Keysym::KP_End => Press::End,
            Keysym::Page_Up | Keysym::KP_Page_Up => Press::PageUp,
            Keysym::Page_Down | Keysym::KP_Page_Down => Press::PageDown,
            Keysym::Return | Keysym::KP_Enter => Press::Enter,
            Keysym::Escape => Press::Escape,
            Keysym::BackSpace if m.ctrl => Press::BackspaceWord,
            Keysym::BackSpace => Press::Backspace,
            _ if ctrl_key == Some('u') => Press::ClearInput,
            Keysym::Delete | Keysym::KP_Delete => Press::Delete { shift: m.shift },
            Keysym::Menu => Press::Menu,
            Keysym::F10 if m.shift => Press::Menu,
            Keysym::Tab | Keysym::ISO_Left_Tab if m.ctrl && m.shift => Press::PrevTab,
            Keysym::Tab if m.ctrl => Press::NextTab,
            Keysym::Tab => Press::Tab { shift: m.shift },
            Keysym::ISO_Left_Tab => Press::Tab { shift: true },
            Keysym::_1 | Keysym::_2 | Keysym::_3 | Keysym::_4 | Keysym::_5 if m.ctrl => {
                Press::TabNumber((event.keysym.raw() - Keysym::_1.raw()) as usize)
            }
            _ => match event.utf8.as_deref().and_then(|s| s.chars().next()) {
                Some(c) if !c.is_control() && !m.ctrl && !m.alt => Press::Char(c),
                _ => return,
            },
        };
        if press == Press::Menu {
            let hit = self.state.menu_key_hit(&self.readers.procs.procs);
            self.state.menu_anchor = hit.and_then(|h| self.hits.under(h));
        }
        let fx = self
            .state
            .press(press, self.hits.page, &self.readers.procs.procs);
        self.changed(fx);
    }

    fn right_click(&mut self, pos: (f64, f64)) {
        if self.state.menu.is_some()
            && matches!(
                self.hits.at(pos.0, pos.1),
                Some(Hit::MenuBg | Hit::MenuItem(_, _))
            )
        {
            return;
        }
        let hit = self.hits.at_ignoring_menu(pos.0, pos.1);
        self.state.right_click(hit, pos, &self.readers.procs.procs);
        self.changed(Vec::new());
    }

    fn click(&mut self, pos: (f64, f64)) {
        let Some(hit) = self.hits.at(pos.0, pos.1) else {
            let cleared = self.state.typing.take().is_some()
                | self.state.open_pick.take().is_some()
                | self.state.pick_sel.take().is_some()
                | self.state.confirm.take().is_some()
                | self.state.conflict.take().is_some()
                | self.state.menu.take().is_some()
                | self.state.message.take().is_some();
            if cleared {
                self.dirty = true;
            }
            return;
        };
        let fx = match hit {
            Hit::Slide(key) => {
                self.state.typing = None;
                self.state.open_pick = None;
                self.state.pick_sel = None;
                self.state.confirm = None;
                self.state.conflict = None;
                self.state.menu = None;
                self.state.message = None;
                if let Some((tx, _, tw, _)) = self.hits.rect_of(Hit::Slide(key)) {
                    if tw > 0.0 {
                        let orig_old = self
                            .state
                            .config
                            .as_ref()
                            .and_then(|c| c.now.get(key).cloned());
                        let orig_val = self
                            .state
                            .config
                            .as_ref()
                            .map(|c| c.value(key).to_string())
                            .unwrap_or_default();
                        let part = ((pos.0 - tx) / tw).clamp(0.0, 1.0);
                        let pending = self.state.slide_preview(key, part).map(|mut ch| {
                            ch.old = orig_old.clone();
                            ch
                        });
                        self.dragging_slider = Some(SliderDrag {
                            key,
                            tx,
                            tw,
                            orig_old,
                            orig_val,
                            pending,
                        });
                        Vec::new()
                    } else {
                        self.state.slide(key, self.hits.along(pos.0, pos.1))
                    }
                } else {
                    self.state.slide(key, self.hits.along(pos.0, pos.1))
                }
            }
            Hit::Unit => match self.readers.details.as_ref().and_then(|d| d.unit.clone()) {
                Some(unit) => self.state.open_unit(unit),
                None => Vec::new(),
            },
            Hit::CopyCommand => {
                if let Some(res) = self
                    .readers
                    .details
                    .as_ref()
                    .map(|d| actions::copy(&d.command))
                {
                    self.state.message = Some(match res {
                        Ok(()) => "Copied command".into(),
                        Err(e) => e,
                    });
                }
                Vec::new()
            }
            _ => {
                let fx = self.state.click(hit, &self.readers.procs.procs);
                if matches!(hit, Hit::Pick(_)) && self.state.open_pick.is_some() {
                    self.state.ensure_pick_visible(self.hits.page);
                }
                fx
            }
        };
        self.changed(fx);
    }

    fn finish_slider_drag(&mut self) {
        let Some(drag) = self.dragging_slider.take() else {
            return;
        };
        if let Some(ch) = drag.pending {
            if ch.new != drag.orig_val {
                self.state.note_slider_committed(drag.key, ch.after);
                self.changed(vec![Effect::Change(vec![ch])]);
            } else {
                if let Some(cfg) = self.state.config.as_mut() {
                    match drag.orig_old {
                        Some(v) => {
                            cfg.now.insert(drag.key.to_string(), v);
                        }
                        None => {
                            cfg.now.remove(drag.key);
                        }
                    }
                }
                self.dirty = true;
            }
        }
        self.update_cursor();
    }

    fn scroll(&mut self, rows_delta: f64) {
        if rows_delta == 0.0 {
            return;
        }
        // Reset fractional remainder on direction reversal so scrolling feels crisp.
        if self.scroll_accum != 0.0 && self.scroll_accum.signum() != rows_delta.signum() {
            self.scroll_accum = 0.0;
        }
        self.scroll_accum += rows_delta;
        let step = self.scroll_accum.trunc() as isize;
        if step == 0 {
            return;
        }
        self.scroll_accum -= step as f64;
        let before = self.state.scroll;
        self.state.scroll_by(step, self.hits.page);
        if self.state.scroll == before {
            self.scroll_accum = 0.0;
        } else {
            self.dirty = true;
        }
    }

    fn update_cursor(&mut self) {
        let Some(serial) = self.pointer_serial else {
            return;
        };
        let shape = if self.dragging_slider.is_some() {
            Shape::Pointer
        } else {
            cursor_for_hit(self.hover_hit)
        };
        if self.last_cursor != Some(shape) {
            self.last_cursor = Some(shape);
            if let Some(dev) = &self.cursor_device {
                dev.set_shape(serial, shape);
            }
        }
    }
}

fn cursor_for_hit(hit: Option<Hit>) -> Shape {
    match hit {
        Some(Hit::Search | Hit::Type(_)) => Shape::Text,
        None | Some(Hit::MenuBackdrop | Hit::MenuBg) => Shape::Default,
        Some(_) => Shape::Pointer,
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if self.fractional_scale.is_none() {
            self.scale_120 = (new_factor.max(1) as u32) * 120;
            self.dirty = true;
        }
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.shown();
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        self.outputs.push(output.clone());
        self.off_screen = false;
        self.wake();
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        self.outputs.retain(|o| o != output);
        self.off_screen = self.outputs.is_empty();
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.quit = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        self.width = configure
            .new_size
            .0
            .map_or(self.width, |n| n.get())
            .max(MIN_W);
        self.height = configure
            .new_size
            .1
            .map_or(self.height, |n| n.get())
            .max(MIN_H);
        self.configured = true;
        self.dirty = true;
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(kbd) = self.seat_state.get_keyboard(qh, &seat, None) {
                self.keyboard = Some(kbd);
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(ptr) = self.seat_state.get_pointer(qh, &seat) {
                if let Some(mgr) = &self.cursor_shape_mgr {
                    self.cursor_device = Some(mgr.get_pointer(&ptr, qh, ()));
                }
                self.pointer = Some(ptr);
            }
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(kbd) = self.keyboard.take() {
                kbd.release();
            }
        }
        if capability == Capability::Pointer {
            self.cursor_device = None;
            if let Some(ptr) = self.pointer.take() {
                ptr.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        if self.state.menu.take().is_some() {
            self.dirty = true;
            self.wake();
        }
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key(event);
    }
    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key(event);
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            match ev.kind {
                PointerEventKind::Enter { serial } => {
                    self.pointer_serial = Some(serial);
                    self.last_cursor = None;
                    self.hover = Some(ev.position);
                    self.hover_hit = self.hits.at(ev.position.0, ev.position.1);
                    self.update_cursor();
                    self.dirty = true;
                }
                PointerEventKind::Leave { .. } => {
                    self.finish_slider_drag();
                    self.pointer_serial = None;
                    self.last_cursor = None;
                    self.hover = None;
                    self.hover_hit = None;
                    self.scroll_accum = 0.0;
                    if let Some(menu) = self.state.menu.as_mut() {
                        menu.hovered = None;
                    }
                    self.dirty = true;
                }
                PointerEventKind::Motion { .. } => {
                    self.hover = Some(ev.position);
                    if let Some(ref mut drag) = self.dragging_slider {
                        let part = ((ev.position.0 - drag.tx) / drag.tw).clamp(0.0, 1.0);
                        if let Some(mut ch) = self.state.slide_preview(drag.key, part) {
                            ch.old = drag.orig_old.clone();
                            drag.pending = Some(ch);
                            self.dirty = true;
                        }
                        continue;
                    }
                    // redrawn only when what is under the pointer changes
                    let hit = self.hits.at(ev.position.0, ev.position.1);
                    let mut menu_changed = false;
                    if let Some(menu) = self.state.menu.as_mut() {
                        if menu.selected.take().is_some() {
                            menu_changed = true;
                        }
                        let new_hov = match hit {
                            Some(Hit::MenuItem(i, _)) => Some(i),
                            _ => None,
                        };
                        if menu.hovered != new_hov {
                            menu.hovered = new_hov;
                            menu_changed = true;
                        }
                    }
                    if hit != self.hover_hit || menu_changed {
                        self.hover_hit = hit;
                        self.update_cursor();
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button, .. } => {
                    self.hover = Some(ev.position);
                    if button == BTN_LEFT {
                        self.click(ev.position);
                        self.update_cursor();
                    } else if button == BTN_RIGHT {
                        self.right_click(ev.position);
                    } else if self.state.menu.take().is_some() {
                        self.dirty = true;
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    if self.state.menu.take().is_some() {
                        self.dirty = true;
                        continue;
                    }
                    let rows = if vertical.discrete != 0 {
                        vertical.discrete as f64 * 3.0
                    } else {
                        vertical.absolute / ui::ROW_H
                    };
                    if rows != 0.0 {
                        self.scroll(rows);
                    }
                }
                PointerEventKind::Release { button, .. } => {
                    if button == BTN_LEFT {
                        self.finish_slider_drag();
                    }
                }
            }
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for App {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            if scale >= 120 && scale != state.scale_120 {
                state.scale_120 = scale;
                state.dirty = true;
            }
        }
    }
}

delegate_noop!(App: ignore WpViewporter);
delegate_noop!(App: ignore WpViewport);
delegate_noop!(App: ignore WpFractionalScaleManagerV1);
delegate_noop!(App: ignore WpCursorShapeManagerV1);
delegate_noop!(App: ignore WpCursorShapeDeviceV1);

delegate_dispatch2!(App);
delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}
