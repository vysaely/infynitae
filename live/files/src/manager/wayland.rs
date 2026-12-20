//! Wayland `xdg_toplevel` client for standalone file manager mode (`infynitae-files [path]`),
//! sharing SCTK 0.20 + `calloop`, live `~/.cache/infynitae/look` reload via `inotify`, live
//! directory `inotify` refresh, background copy/move jobs, and Wayland file/text clipboard.

use crate::added;
use crate::draw;
use crate::fs_list::{DirLoaded, DirWorker};
use crate::look::{look_path, Look, LookWatcher};
use crate::manager::dnd::{
    default_drop_is_copy, resolve_drop_target, resolve_spring_load_target, DropTarget,
    SpringLoadTracker,
};
use crate::manager::drives::{
    load_system_drives, spawn_eject_drive, spawn_format_drive, spawn_mount_drive,
    DriveActionResult, MountWatcher,
};
use crate::manager::ipc::{BindError, IpcServer};
use crate::manager::launch::{
    encode_gnome_copied_files, encode_plain_paths, encode_uri_list, parse_gnome_copied_files,
    parse_uri_list, spawn_open_file, spawn_open_with, spawn_terminal_in, ClipboardMode,
};
use crate::manager::ops::{spawn_job, JobControl, JobEvent};
use crate::manager::search::{SearchLoaded, SearchWorker};
use crate::manager::state::{
    ManagerEffect, ManagerFocus, ManagerKey, ManagerState, PaneId, ViewMode,
};
use crate::manager::ui::{
    self, ManagerHit, ManagerLayoutHits, DEFAULT_MGR_H, DEFAULT_MGR_W, MIN_MGR_H, MIN_MGR_W,
};
use crate::portal::mode::KeyMods;
use crate::preview::{PreviewLoaded, PreviewWorker};
use crate::thumbs::{default_thumb_cache_dir, ThumbLoaded, ThumbWorker};
use crate::ui::CursorKind;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::data_device_manager::data_device::{DataDevice, DataDeviceHandler};
use smithay_client_toolkit::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use smithay_client_toolkit::data_device_manager::data_source::{
    CopyPasteSource, DataSourceHandler, DragSource,
};
use smithay_client_toolkit::data_device_manager::{DataDeviceManagerState, WritePipe};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::channel::{self, Sender};
use smithay_client_toolkit::reexports::calloop::generic::Generic;
use smithay_client_toolkit::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::pointer::{
    PointerEvent, PointerEventKind, PointerHandler, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT,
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
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::{
    wl_data_device, wl_data_source, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface,
};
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

const DOUBLE_CLICK_MS: u64 = 400;
const DOUBLE_CLICK_PX: f64 = 6.0;
const DRAG_START_PX: f64 = 8.0;
const MAX_CLIPBOARD_BYTES: usize = 256 * 1024;

enum WorkerMsg {
    Dir {
        pane: PaneId,
        tab_idx: usize,
        loaded: DirLoaded,
    },
    Search {
        pane: PaneId,
        tab_idx: usize,
        loaded: SearchLoaded,
    },
    Preview(PreviewLoaded),
    Thumb(ThumbLoaded),
    Job(JobEvent),
    PasteText(String),
    PasteFiles(ClipboardMode, Vec<PathBuf>),
    DropFiles {
        paths: Vec<PathBuf>,
        dest: PathBuf,
        copy: bool,
    },
    MountsChanged,
    DrivesLoaded(Vec<crate::places::DrivePlace>),
    DriveActionDone(DriveActionResult),
    AppsDone(PathBuf, Result<added::Done, String>),
}

enum ClipboardPayload {
    Text(String),
    Files {
        mode: ClipboardMode,
        paths: Vec<PathBuf>,
    },
}

struct LastClick {
    pane: PaneId,
    row: usize,
    at: Instant,
    pos: (f64, f64),
}

/// Non-recursive Linux `inotify` watcher tracking the currently visible pane directories.
struct DirWatcher {
    fd: OwnedFd,
    watches: Mutex<HashMap<i32, PathBuf>>,
}

impl DirWatcher {
    fn new() -> Option<Self> {
        let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw < 0 {
            return None;
        }
        Some(Self {
            fd: unsafe { OwnedFd::from_raw_fd(raw) },
            watches: Mutex::new(HashMap::new()),
        })
    }

    fn set_dirs(&self, dirs: &[PathBuf]) {
        let Ok(mut watches) = self.watches.lock() else {
            return;
        };
        let stale: Vec<i32> = watches
            .iter()
            .filter(|(_, p)| !dirs.contains(p))
            .map(|(&wd, _)| wd)
            .collect();
        for wd in stale {
            unsafe {
                libc::inotify_rm_watch(self.fd.as_raw_fd(), wd);
            }
            watches.remove(&wd);
        }

        let mask = libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVED_FROM
            | libc::IN_MOVED_TO
            | libc::IN_CLOSE_WRITE
            | libc::IN_ATTRIB;
        for dir in dirs {
            if watches.values().any(|p| p == dir) {
                continue;
            }
            let Ok(c_dir) = CString::new(dir.as_os_str().as_bytes()) else {
                continue;
            };
            let wd = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), c_dir.as_ptr(), mask) };
            if wd >= 0 {
                watches.insert(wd, dir.clone());
            }
        }
    }

    fn poll_changed_dirs(&self) -> Vec<PathBuf> {
        let mut buf = [0u8; 4096];
        let mut changed = Vec::new();
        let hdr_size = std::mem::size_of::<libc::inotify_event>();
        let Ok(watches) = self.watches.lock() else {
            return changed;
        };
        loop {
            let n = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                )
            };
            if n <= 0 {
                break;
            }
            let total = n as usize;
            let mut off = 0;
            while off + hdr_size <= total {
                let mut ev = std::mem::MaybeUninit::<libc::inotify_event>::uninit();
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        buf.as_ptr().add(off),
                        ev.as_mut_ptr().cast::<u8>(),
                        hdr_size,
                    );
                }
                let ev = unsafe { ev.assume_init() };
                let name_len = ev.len as usize;
                let next = off.saturating_add(hdr_size).saturating_add(name_len);
                if next > total {
                    break;
                }
                if let Some(dir) = watches.get(&ev.wd) {
                    if !changed.contains(dir) {
                        changed.push(dir.clone());
                    }
                }
                off = next;
            }
        }
        changed
    }
}

struct SharedDirWatcher(Arc<DirWatcher>);

impl AsFd for SharedDirWatcher {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.fd.as_fd()
    }
}

struct ManagerApp {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    _compositor: CompositorState,
    shm: Shm,
    _xdg_shell: XdgShell,
    data_device_mgr: Option<DataDeviceManagerState>,
    cursor_shape_mgr: Option<WpCursorShapeManagerV1>,
    viewport: Option<WpViewport>,
    _fractional_scale: Option<WpFractionalScaleV1>,

    qh: QueueHandle<ManagerApp>,
    window: Window,
    pool: SlotPool,
    width: u32,
    height: u32,
    scale_120: u32,
    configured: bool,
    dirty: bool,
    frame_pending: bool,

    seat: Option<wl_seat::WlSeat>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    cursor_device: Option<WpCursorShapeDeviceV1>,
    data_device: Option<DataDevice>,
    copy_source: Option<CopyPasteSource>,
    clipboard_payload: ClipboardPayload,
    drag_source: Option<DragSource>,
    drag_paths: Vec<PathBuf>,
    drag_press: Option<(f64, f64, u32)>,
    dnd_target: Option<DropTarget>,
    dnd_selected_action: DndAction,
    spring_load: SpringLoadTracker,
    last_serial: u32,
    pointer_enter_serial: u32,
    last_cursor: Option<CursorKind>,

    modifiers: Modifiers,
    hover_pos: Option<(f64, f64)>,
    last_hover_rect: Option<crate::ui::Rect>,
    tooltip: crate::ui::TooltipTimer,
    last_click: Option<LastClick>,
    hits: ManagerLayoutHits,

    look: Look,
    state: ManagerState,
    left_worker: DirWorker,
    left_tab_ref: Arc<AtomicUsize>,
    left_gen: (usize, u64),
    right_worker: DirWorker,
    right_tab_ref: Arc<AtomicUsize>,
    right_gen: (usize, u64),
    left_search_worker: SearchWorker,
    left_search_tab_ref: Arc<AtomicUsize>,
    left_search_gen: (usize, u64),
    right_search_worker: SearchWorker,
    right_search_tab_ref: Arc<AtomicUsize>,
    right_search_gen: (usize, u64),
    preview_worker: PreviewWorker,
    preview_gen: u64,
    thumb_worker: ThumbWorker,
    thumb_in_flight: HashSet<(PathBuf, i64)>,
    active_job_ctrl: Option<JobControl>,
    worker_tx: Sender<WorkerMsg>,
    dir_watcher: Option<Arc<DirWatcher>>,
    _mount_watcher: Option<MountWatcher>,
}

pub fn run_manager_window(
    initial_dir: Option<PathBuf>,
    select_path: Option<PathBuf>,
    ipc_socket: Option<PathBuf>,
) -> Result<(), String> {
    let conn =
        Connection::connect_to_env().map_err(|e| format!("Wayland connection failed: {e}"))?;
    let (globals, event_queue) = registry_queue_init::<ManagerApp>(&conn)
        .map_err(|e| format!("Wayland registry failed: {e}"))?;
    let qh = event_queue.handle();

    let compositor =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("wl_compositor missing: {e}"))?;
    let xdg_shell =
        XdgShell::bind(&globals, &qh).map_err(|e| format!("xdg_wm_base missing: {e}"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("wl_shm missing: {e}"))?;
    let data_device_mgr = DataDeviceManagerState::bind(&globals, &qh).ok();
    let viewporter: Option<WpViewporter> = globals.bind(&qh, 1..=1, ()).ok();
    let fractional_mgr: Option<WpFractionalScaleManagerV1> = globals.bind(&qh, 1..=1, ()).ok();
    let cursor_shape_mgr: Option<WpCursorShapeManagerV1> = globals.bind(&qh, 1..=1, ()).ok();

    let (state, initial_effects) = ManagerState::from_system(initial_dir, select_path);
    let look = Look::load();

    let surface = compositor.create_surface(&qh);
    let viewport = viewporter
        .as_ref()
        .map(|vp| vp.get_viewport(&surface, &qh, ()));
    let fractional_scale = fractional_mgr
        .as_ref()
        .map(|fm| fm.get_fractional_scale(&surface, &qh, ()));

    let window = xdg_shell.create_window(surface, WindowDecorations::None, &qh);
    window.set_title("Files");
    window.set_app_id("infynitae-files");
    window.set_min_size(Some((MIN_MGR_W, MIN_MGR_H)));
    window.commit();

    let pool = SlotPool::new((DEFAULT_MGR_W * DEFAULT_MGR_H * 4) as usize, &shm)
        .map_err(|e| format!("shm pool failed: {e}"))?;

    let mut event_loop: EventLoop<ManagerApp> =
        EventLoop::try_new().map_err(|e| format!("event loop failed: {e}"))?;
    let loop_handle = event_loop.handle();

    let (worker_tx, worker_rx) = channel::channel::<WorkerMsg>();

    let left_tx = worker_tx.clone();
    let left_tab_ref = Arc::new(AtomicUsize::new(0));
    let left_tab_worker = Arc::clone(&left_tab_ref);
    let left_worker = DirWorker::spawn(Arc::clone(&state.mime_db), move |loaded| {
        let tab_idx = left_tab_worker.load(Ordering::Relaxed);
        let _ = left_tx.send(WorkerMsg::Dir {
            pane: PaneId::Left,
            tab_idx,
            loaded,
        });
    });

    let right_tx = worker_tx.clone();
    let right_tab_ref = Arc::new(AtomicUsize::new(0));
    let right_tab_worker = Arc::clone(&right_tab_ref);
    let right_worker = DirWorker::spawn(Arc::clone(&state.mime_db), move |loaded| {
        let tab_idx = right_tab_worker.load(Ordering::Relaxed);
        let _ = right_tx.send(WorkerMsg::Dir {
            pane: PaneId::Right,
            tab_idx,
            loaded,
        });
    });

    let prev_tx = worker_tx.clone();
    let preview_worker = PreviewWorker::spawn(Arc::clone(&state.mime_db), move |loaded| {
        let _ = prev_tx.send(WorkerMsg::Preview(loaded));
    });

    let left_search_tx = worker_tx.clone();
    let left_search_tab_ref = Arc::new(AtomicUsize::new(0));
    let left_search_tab_worker = Arc::clone(&left_search_tab_ref);
    let left_search_worker = SearchWorker::spawn(
        Arc::clone(&state.mime_db),
        state.home.clone(),
        move |loaded| {
            let tab_idx = left_search_tab_worker.load(Ordering::Relaxed);
            let _ = left_search_tx.send(WorkerMsg::Search {
                pane: PaneId::Left,
                tab_idx,
                loaded,
            });
        },
    );

    let right_search_tx = worker_tx.clone();
    let right_search_tab_ref = Arc::new(AtomicUsize::new(0));
    let right_search_tab_worker = Arc::clone(&right_search_tab_ref);
    let right_search_worker = SearchWorker::spawn(
        Arc::clone(&state.mime_db),
        state.home.clone(),
        move |loaded| {
            let tab_idx = right_search_tab_worker.load(Ordering::Relaxed);
            let _ = right_search_tx.send(WorkerMsg::Search {
                pane: PaneId::Right,
                tab_idx,
                loaded,
            });
        },
    );

    let thumb_tx = worker_tx.clone();
    let thumb_worker = ThumbWorker::spawn(default_thumb_cache_dir(), move |loaded| {
        let _ = thumb_tx.send(WorkerMsg::Thumb(loaded));
    });

    WaylandSource::new(conn.clone(), event_queue)
        .insert(loop_handle.clone())
        .map_err(|e| format!("WaylandSource failed: {e}"))?;

    loop_handle
        .insert_source(worker_rx, |ev, _, app| {
            if let channel::Event::Msg(msg) = ev {
                app.handle_worker_msg(msg);
            }
        })
        .map_err(|e| format!("worker channel source failed: {e}"))?;

    // Watch ~/.cache/infynitae/look so theme changes apply live without reopening the window.
    if let Some(watcher) = look_path().and_then(LookWatcher::watch) {
        let _ = loop_handle.insert_source(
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
        );
    }

    // Single-instance IPC socket listener (skipped cleanly when another window already owns it,
    // such as a secondary --new-window instance).
    if let Some(sock_path) = ipc_socket {
        match IpcServer::bind(sock_path) {
            Ok(server) => {
                let _ = loop_handle.insert_source(
                    Generic::new(server, Interest::READ, Mode::Level),
                    |_, server, app| {
                        for req in server.accept_pending() {
                            let fx = app.state.apply_ipc_request(req);
                            app.apply_effects(fx);
                            app.dirty = true;
                        }
                        Ok(PostAction::Continue)
                    },
                );
            }
            Err(BindError::AlreadyRunning) => {}
            Err(BindError::Io(e)) => {
                eprintln!("infynitae-files: IPC socket disabled: {e}");
            }
        }
    }

    // Watch open pane directories with non-recursive inotify for live listing refresh.
    let dir_watcher = DirWatcher::new().map(Arc::new);
    if let Some(ref dw) = dir_watcher {
        let _ = loop_handle.insert_source(
            Generic::new(
                SharedDirWatcher(Arc::clone(dw)),
                Interest::READ,
                Mode::Level,
            ),
            |_, shared, app| {
                let changed = shared.0.poll_changed_dirs();
                if !changed.is_empty() {
                    let fx = app.state.refresh_dirs(&changed);
                    app.apply_effects(fx);
                    app.dirty = true;
                }
                Ok(PostAction::Continue)
            },
        );
    }

    // Watch /proc/self/mountinfo with POLLPRI so plugging/ejecting drives refreshes Places live.
    let mount_tx = worker_tx.clone();
    let mount_watcher = MountWatcher::spawn(PathBuf::from("/proc/self/mountinfo"), move || {
        let _ = mount_tx.send(WorkerMsg::MountsChanged);
    })
    .ok();

    let seat_state = SeatState::new(&globals, &qh);
    // SCTK only calls `SeatHandler::new_seat` for hot-plugged seats; seats already present in the
    // registry when `SeatState::new` runs must be bound here so clipboard & DnD `wl_data_device` work.
    let seat = seat_state.seats().next();
    let data_device = seat.as_ref().and_then(|s| {
        data_device_mgr
            .as_ref()
            .map(|ddm| ddm.get_data_device(&qh, s))
    });

    let mut app = ManagerApp {
        registry_state: RegistryState::new(&globals),
        seat_state,
        output_state: OutputState::new(&globals, &qh),
        _compositor: compositor,
        shm,
        _xdg_shell: xdg_shell,
        data_device_mgr,
        cursor_shape_mgr,
        viewport,
        _fractional_scale: fractional_scale,
        qh,
        window,
        pool,
        width: DEFAULT_MGR_W,
        height: DEFAULT_MGR_H,
        scale_120: 120,
        configured: false,
        dirty: true,
        frame_pending: false,
        seat,
        keyboard: None,
        pointer: None,
        cursor_device: None,
        data_device,
        copy_source: None,
        clipboard_payload: ClipboardPayload::Text(String::new()),
        drag_source: None,
        drag_paths: Vec::new(),
        drag_press: None,
        dnd_target: None,
        dnd_selected_action: DndAction::None,
        spring_load: SpringLoadTracker::new(),
        last_serial: 0,
        pointer_enter_serial: 0,
        last_cursor: None,
        modifiers: Modifiers::default(),
        hover_pos: None,
        last_hover_rect: None,
        tooltip: crate::ui::TooltipTimer::default(),
        last_click: None,
        hits: ManagerLayoutHits::default(),
        look,
        state,
        left_worker,
        left_tab_ref,
        left_gen: (0, 0),
        right_worker,
        right_tab_ref,
        right_gen: (0, 0),
        left_search_worker,
        left_search_tab_ref,
        left_search_gen: (0, 0),
        right_search_worker,
        right_search_tab_ref,
        right_search_gen: (0, 0),
        preview_worker,
        preview_gen: 0,
        thumb_worker,
        thumb_in_flight: HashSet::new(),
        active_job_ctrl: None,
        worker_tx,
        dir_watcher,
        _mount_watcher: mount_watcher,
    };

    app.apply_effects(initial_effects);
    app.spawn_drives_reload();

    while !app.state.should_quit {
        app.check_spring_load();
        if app.tooltip.poll(Instant::now()) {
            app.dirty = true;
        }
        if app.configured && app.dirty && !app.frame_pending {
            app.draw();
        }
        let now = Instant::now();
        let timeout = match (app.spring_load.remaining(now), app.tooltip.remaining(now)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        event_loop
            .dispatch(timeout, &mut app)
            .map_err(|e| format!("event loop dispatch error: {e}"))?;
    }

    Ok(())
}

impl ManagerApp {
    fn handle_worker_msg(&mut self, msg: WorkerMsg) {
        match msg {
            WorkerMsg::Dir {
                pane,
                tab_idx,
                loaded,
            } => {
                let expected = match pane {
                    PaneId::Left => self.left_gen,
                    PaneId::Right => self.right_gen,
                };
                if expected == (tab_idx, loaded.generation) {
                    let fx = self
                        .state
                        .apply_dir_loaded(tab_idx, pane, loaded.dir, loaded.result);
                    self.apply_effects(fx);
                    self.dirty = true;
                }
            }
            WorkerMsg::Search {
                pane,
                tab_idx,
                loaded,
            } => {
                let expected = match pane {
                    PaneId::Left => self.left_search_gen,
                    PaneId::Right => self.right_search_gen,
                };
                if expected == (tab_idx, loaded.generation) {
                    let fx = self.state.apply_global_search_loaded(
                        tab_idx,
                        pane,
                        loaded.query,
                        loaded.result,
                    );
                    self.apply_effects(fx);
                    self.dirty = true;
                }
            }
            WorkerMsg::Preview(loaded) => {
                if loaded.generation == self.preview_gen {
                    self.state.apply_preview_loaded(loaded.content);
                    self.dirty = true;
                }
            }
            WorkerMsg::Thumb(loaded) => {
                self.thumb_in_flight
                    .remove(&(loaded.path.clone(), loaded.modified_secs));
                self.state
                    .thumbs
                    .insert(loaded.path, loaded.modified_secs, loaded.image);
                self.dirty = true;
            }
            WorkerMsg::Job(ev) => match ev {
                JobEvent::Progress { id, progress } => {
                    self.state.apply_job_progress(id, progress);
                    self.dirty = true;
                }
                JobEvent::Conflict { id, info, reply } => {
                    self.state.apply_job_conflict(id, info, reply);
                    self.dirty = true;
                }
                JobEvent::Finished(outcome) => {
                    self.active_job_ctrl = None;
                    let fx = self.state.apply_job_finished(outcome);
                    self.apply_effects(fx);
                    self.dirty = true;
                }
            },
            WorkerMsg::PasteText(text) => {
                let fx = self.state.handle_text_paste(&text);
                self.apply_effects(fx);
                self.dirty = true;
            }
            WorkerMsg::PasteFiles(mode, paths) => {
                let fx = self.state.start_paste_job(mode, paths);
                self.apply_effects(fx);
                self.dirty = true;
            }
            WorkerMsg::DropFiles { paths, dest, copy } => {
                let fx = self.state.start_drop_transfer(paths, dest, copy);
                self.apply_effects(fx);
                self.dirty = true;
            }
            WorkerMsg::MountsChanged => {
                self.spawn_drives_reload();
            }
            WorkerMsg::DrivesLoaded(drives) => {
                let fx = self.state.update_drives(drives);
                self.apply_effects(fx);
                self.dirty = true;
            }
            WorkerMsg::AppsDone(file, result) => {
                let fx = self.state.apply_apps_finished(&file, result);
                self.apply_effects(fx);
                self.dirty = true;
            }
            WorkerMsg::DriveActionDone(res) => {
                let reload = res.reload_places;
                if reload {
                    self.spawn_drives_reload();
                }
                let nav_fx = self.state.apply_drive_action_result(res);
                self.apply_effects(nav_fx);
                self.dirty = true;
            }
        }
    }

    /// Reads `lsblk` + mountinfo + `statvfs` off the Wayland UI thread so startup and mount events
    /// never stall the file manager window.
    fn spawn_drives_reload(&self) {
        let tx = self.worker_tx.clone();
        let _ = std::thread::Builder::new()
            .name("files-drives".into())
            .spawn(move || {
                let drives = load_system_drives();
                let _ = tx.send(WorkerMsg::DrivesLoaded(drives));
            });
    }

    /// Adding and removing run installers and read files: off the window's thread.
    fn spawn_apps(
        &self,
        file: PathBuf,
        work: impl FnOnce(&added::Env, &Path) -> Result<added::Done, String> + Send + 'static,
    ) {
        let Some(env) = self.state.apps.clone() else {
            return;
        };
        let tx = self.worker_tx.clone();
        std::thread::spawn(move || {
            let result = work(&env, &file);
            // a closed window has nobody to tell
            let _ = tx.send(WorkerMsg::AppsDone(file, result));
        });
    }

    fn apply_effects(&mut self, effects: Vec<ManagerEffect>) {
        let scale = (self.scale_120 as f64 / 120.0).max(1.0);
        let prev_w = (200.0 * scale).round() as u32;
        let prev_h = (132.0 * scale).round() as u32;

        for eff in effects {
            match eff {
                ManagerEffect::LoadDir { pane, tab_idx, dir } => match pane {
                    PaneId::Left => {
                        self.left_tab_ref.store(tab_idx, Ordering::Relaxed);
                        let g = self.left_worker.request(dir);
                        self.left_gen = (tab_idx, g);
                        self.dirty = true;
                    }
                    PaneId::Right => {
                        self.right_tab_ref.store(tab_idx, Ordering::Relaxed);
                        let g = self.right_worker.request(dir);
                        self.right_gen = (tab_idx, g);
                        self.dirty = true;
                    }
                },
                ManagerEffect::RunGlobalSearch {
                    pane,
                    tab_idx,
                    query,
                } => match pane {
                    PaneId::Left => {
                        self.left_search_tab_ref.store(tab_idx, Ordering::Relaxed);
                        let g = self.left_search_worker.request(query);
                        self.left_search_gen = (tab_idx, g);
                        self.dirty = true;
                    }
                    PaneId::Right => {
                        self.right_search_tab_ref.store(tab_idx, Ordering::Relaxed);
                        let g = self.right_search_worker.request(query);
                        self.right_search_gen = (tab_idx, g);
                        self.dirty = true;
                    }
                },
                ManagerEffect::CancelGlobalSearch { pane } => match pane {
                    PaneId::Left => {
                        self.left_search_worker.cancel();
                        self.left_search_gen.1 = self.left_search_gen.1.wrapping_add(1);
                    }
                    PaneId::Right => {
                        self.right_search_worker.cancel();
                        self.right_search_gen.1 = self.right_search_gen.1.wrapping_add(1);
                    }
                },
                ManagerEffect::LoadPreview(path) => {
                    self.preview_gen = self.preview_worker.request(path, prev_w, prev_h);
                    self.dirty = true;
                }
                ManagerEffect::ClearPreview => {
                    self.preview_worker.cancel();
                    self.preview_gen = self.preview_gen.wrapping_add(1);
                    self.dirty = true;
                }
                ManagerEffect::SetTextClipboard(text) => {
                    self.set_text_clipboard(text);
                }
                ManagerEffect::RequestTextPaste => {
                    self.request_text_paste();
                }
                ManagerEffect::SetFileClipboard { mode, paths } => {
                    self.set_file_clipboard(mode, paths);
                }
                ManagerEffect::StartJob(spec) => {
                    let tx = self.worker_tx.clone();
                    let ctrl = spawn_job(spec, move |ev| {
                        let _ = tx.send(WorkerMsg::Job(ev));
                    });
                    self.active_job_ctrl = Some(ctrl);
                    self.dirty = true;
                }
                ManagerEffect::CancelActiveJob => {
                    if let Some(ref ctrl) = self.active_job_ctrl {
                        ctrl.cancel();
                    }
                }
                ManagerEffect::SetActiveJobPaused(paused) => {
                    if let Some(ref ctrl) = self.active_job_ctrl {
                        ctrl.set_paused(paused);
                    }
                }
                ManagerEffect::OpenFile(path) => {
                    if let Err(e) = spawn_open_file(path) {
                        self.state.notice = Some(crate::manager::state::StatusNotice {
                            message: e,
                            can_undo: false,
                            is_error: true,
                        });
                        self.dirty = true;
                    }
                }
                ManagerEffect::OpenWith(path) => {
                    if let Err(e) = spawn_open_with(path) {
                        self.state.notice = Some(crate::manager::state::StatusNotice {
                            message: e,
                            can_undo: false,
                            is_error: true,
                        });
                        self.dirty = true;
                    }
                }
                ManagerEffect::OpenTerminal(dir) => {
                    if let Err(e) = spawn_terminal_in(&dir) {
                        self.state.notice = Some(crate::manager::state::StatusNotice {
                            message: e,
                            can_undo: false,
                            is_error: true,
                        });
                        self.dirty = true;
                    }
                }
                ManagerEffect::MountDrive(drive) => {
                    let tx = self.worker_tx.clone();
                    spawn_mount_drive(drive, move |res| {
                        let _ = tx.send(WorkerMsg::DriveActionDone(res));
                    });
                }
                ManagerEffect::EjectDrive(drive) => {
                    let tx = self.worker_tx.clone();
                    spawn_eject_drive(drive, move |res| {
                        let _ = tx.send(WorkerMsg::DriveActionDone(res));
                    });
                }
                ManagerEffect::AddToApps { file, move_it } => {
                    self.spawn_apps(file, move |env, file| added::add(env, file, move_it));
                }
                ManagerEffect::RemoveFromApps(file) => {
                    self.spawn_apps(file, added::remove);
                }
                ManagerEffect::FormatDrive(drive) => {
                    if let Err(e) = spawn_format_drive(&drive) {
                        self.state.notice = Some(crate::manager::state::StatusNotice {
                            message: e,
                            can_undo: false,
                            is_error: true,
                        });
                        self.dirty = true;
                    }
                }
                ManagerEffect::UpdateTitle(title) => {
                    self.window.set_title(&title);
                }
                ManagerEffect::WatchDirs(dirs) => {
                    if let Some(ref dw) = self.dir_watcher {
                        dw.set_dirs(&dirs);
                    }
                }
                ManagerEffect::Quit => {
                    self.left_worker.cancel();
                    self.right_worker.cancel();
                    self.left_search_worker.cancel();
                    self.right_search_worker.cancel();
                    self.preview_worker.cancel();
                    self.thumb_worker.clear_pending();
                    self.state.should_quit = true;
                    return;
                }
            }
        }
        self.ensure_cursor_visible();
    }

    fn ensure_cursor_visible(&mut self) {
        let pane_id = self.state.current_tab().active_pane;
        let (rect, max_scroll, row_h) = match pane_id {
            PaneId::Left => (
                self.hits.left_list_rect,
                self.hits.left_max_scroll,
                self.hits.left_row_h,
            ),
            PaneId::Right => (
                self.hits.right_list_rect,
                self.hits.right_max_scroll,
                self.hits.right_row_h,
            ),
        };
        let (Some(cur), Some(list_r)) = (self.state.active_pane().cursor, rect) else {
            return;
        };
        let rh = if row_h > 0.0 { row_h } else { 34.0 };
        let pane = self.state.active_pane_mut();
        let (top, bot) = if pane.view_mode == ViewMode::Grid {
            let cols = pane.grid_cols.max(1);
            let row = cur / cols;
            let top = 10.0 + row as f64 * rh;
            (top, top + rh)
        } else {
            let top = 4.0 + cur as f64 * rh;
            (top, top + rh)
        };
        if top < pane.list_scroll {
            pane.list_scroll = top;
        } else if bot > pane.list_scroll + list_r.h {
            pane.list_scroll = (bot - list_r.h).max(0.0);
        }
        pane.list_scroll = pane.list_scroll.clamp(0.0, max_scroll);
    }

    fn set_text_clipboard(&mut self, text: String) {
        self.clipboard_payload = ClipboardPayload::Text(text);
        let (Some(mgr), Some(dd)) = (&self.data_device_mgr, &self.data_device) else {
            return;
        };
        let source =
            mgr.create_copy_paste_source(&self.qh, ["text/plain;charset=utf-8", "text/plain"]);
        source.set_selection(dd, self.last_serial);
        self.copy_source = Some(source);
    }

    fn set_file_clipboard(&mut self, mode: ClipboardMode, paths: Vec<PathBuf>) {
        self.clipboard_payload = ClipboardPayload::Files { mode, paths };
        let (Some(mgr), Some(dd)) = (&self.data_device_mgr, &self.data_device) else {
            return;
        };
        let source = mgr.create_copy_paste_source(
            &self.qh,
            [
                "x-special/gnome-copied-files",
                "text/uri-list",
                "text/plain;charset=utf-8",
                "text/plain",
            ],
        );
        source.set_selection(dd, self.last_serial);
        self.copy_source = Some(source);
    }

    fn request_text_paste(&self) {
        let Some(dd) = &self.data_device else { return };
        let Some(offer) = dd.data().selection_offer() else {
            return;
        };
        let mime = offer.with_mime_types(|mimes| {
            if mimes.iter().any(|m| m == "text/plain;charset=utf-8") {
                Some("text/plain;charset=utf-8".to_string())
            } else if mimes.iter().any(|m| m == "text/plain") {
                Some("text/plain".to_string())
            } else {
                None
            }
        });
        let Some(mime) = mime else { return };
        let Ok(mut pipe) = offer.receive(mime) else {
            return;
        };
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let mut limited = (&mut pipe).take(MAX_CLIPBOARD_BYTES as u64);
            if limited.read_to_end(&mut buf).is_ok() {
                if let Ok(s) = String::from_utf8(buf) {
                    let _ = tx.send(WorkerMsg::PasteText(s));
                }
            }
        });
    }

    fn request_file_paste_or_local(&mut self) {
        if self.copy_source.is_some() {
            let fx = self.state.paste_into_active();
            self.apply_effects(fx);
            self.dirty = true;
            return;
        }
        if let Some(dd) = &self.data_device {
            if let Some(offer) = dd.data().selection_offer() {
                let mime = offer.with_mime_types(|mimes| {
                    if mimes.iter().any(|m| m == "x-special/gnome-copied-files") {
                        Some("x-special/gnome-copied-files".to_string())
                    } else if mimes.iter().any(|m| m == "text/uri-list") {
                        Some("text/uri-list".to_string())
                    } else {
                        None
                    }
                });
                if let Some(mime) = mime {
                    if let Ok(mut pipe) = offer.receive(mime.clone()) {
                        let tx = self.worker_tx.clone();
                        thread::spawn(move || {
                            let mut buf = Vec::new();
                            let mut limited = (&mut pipe).take(MAX_CLIPBOARD_BYTES as u64);
                            if limited.read_to_end(&mut buf).is_ok() {
                                if let Ok(s) = String::from_utf8(buf) {
                                    if mime == "x-special/gnome-copied-files" {
                                        if let Some((mode, paths)) = parse_gnome_copied_files(&s) {
                                            let _ = tx.send(WorkerMsg::PasteFiles(mode, paths));
                                        }
                                    } else {
                                        let paths = parse_uri_list(&s);
                                        if !paths.is_empty() {
                                            let _ = tx.send(WorkerMsg::PasteFiles(
                                                ClipboardMode::Copy,
                                                paths,
                                            ));
                                        }
                                    }
                                }
                            }
                        });
                        return;
                    }
                }
            }
        }
        let fx = self.state.paste_into_active();
        self.apply_effects(fx);
        self.dirty = true;
    }

    fn draw(&mut self) {
        let lw = self.width.max(1);
        let lh = self.height.max(1);
        let phys_w = ((lw as u64 * self.scale_120 as u64 + 60) / 120).max(1) as u32;
        let phys_h = ((lh as u64 * self.scale_120 as u64 + 60) / 120).max(1) as u32;
        let stride = (phys_w * 4) as i32;

        let Ok((buffer, canvas)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            return;
        };

        let sx = phys_w as f64 / lw as f64;
        let sy = phys_h as f64 / lh as f64;
        let need = (stride as usize) * (phys_h as usize);
        if canvas.len() < need {
            return;
        }

        let hits = {
            let Ok(surf) = (unsafe {
                cairo::ImageSurface::create_for_data_unsafe(
                    canvas.as_mut_ptr(),
                    cairo::Format::ARgb32,
                    phys_w as i32,
                    phys_h as i32,
                    stride,
                )
            }) else {
                return;
            };
            let hits = {
                let Ok(cr) = cairo::Context::new(&surf) else {
                    return;
                };
                cr.scale(sx, sy);
                let hits = ui::render(
                    &cr,
                    &self.look,
                    &self.state,
                    lw as f64,
                    lh as f64,
                    self.hover_pos,
                    self.dnd_target.as_ref().map(|t| t.rect),
                );
                if self.state.context_menu.is_none() && self.state.properties.is_none() {
                    if let Some((anchor, label)) = self.tooltip.visible() {
                        crate::ui::draw_tooltip(
                            &cr, &self.look, anchor, label, lw as f64, lh as f64,
                        );
                    }
                }
                hits
            };
            surf.flush();
            hits
        };
        self.state.current_tab_mut().left.grid_cols = hits.left_grid_cols.max(1);
        if let Some(ref mut right) = self.state.current_tab_mut().right {
            right.grid_cols = hits.right_grid_cols.max(1);
        }
        for (path, mtime) in &hits.missing_thumbs {
            if self.thumb_in_flight.insert((path.clone(), *mtime)) {
                self.thumb_worker.request(path.clone(), *mtime);
            }
        }
        self.hits = hits;
        self.last_hover_rect = self
            .hover_pos
            .and_then(|(x, y)| self.hits.hit_test(x, y))
            .map(|h| h.rect);

        let wl_surf = self.window.wl_surface();
        if let Some(ref vp) = self.viewport {
            vp.set_destination(lw as i32, lh as i32);
        } else {
            wl_surf.set_buffer_scale(((self.scale_120 + 60) / 120).max(1) as i32);
        }
        wl_surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        if buffer.attach_to(wl_surf).is_ok() {
            wl_surf.frame(
                &self.qh,
                smithay_client_toolkit::compositor::FrameCallbackData(wl_surf.clone()),
            );
            self.frame_pending = true;
            wl_surf.commit();
        }
        self.dirty = false;
        self.update_cursor();
    }

    fn update_cursor(&mut self) {
        let kind = self
            .hover_pos
            .and_then(|(x, y)| self.hits.hit_test(x, y))
            .map_or(CursorKind::Default, |t| t.cursor);
        if self.last_cursor == Some(kind) {
            return;
        }
        self.last_cursor = Some(kind);
        if let Some(ref dev) = self.cursor_device {
            let shape = match kind {
                CursorKind::Default => Shape::Default,
                CursorKind::Pointer => Shape::Pointer,
                CursorKind::Text => Shape::Text,
            };
            dev.set_shape(self.pointer_enter_serial, shape);
        }
    }

    fn handle_left_click(&mut self, pos: (f64, f64), serial: u32) {
        self.last_serial = serial;
        self.drag_press = None;
        self.tooltip.clear();
        let hit = self.hits.hit_test(pos.0, pos.1).cloned();
        let Some(hit) = hit else {
            if self.state.context_menu.is_some() {
                self.state.context_menu = None;
                self.dirty = true;
            }
            return;
        };

        let mods = KeyMods {
            ctrl: self.modifiers.ctrl,
            alt: self.modifiers.alt,
            shift: self.modifiers.shift,
        };

        if self.state.context_menu.is_some() {
            match hit.action {
                ManagerHit::ContextItem(_, action) => {
                    let fx = self.state.trigger_context_action(action);
                    self.apply_effects(fx);
                    self.dirty = true;
                    return;
                }
                ManagerHit::ContextMenuBg => return,
                _ => {
                    self.state.context_menu = None;
                    self.dirty = true;
                    return;
                }
            }
        }

        let effects = match hit.action {
            ManagerHit::WindowDrag => {
                if let Some(ref seat) = self.seat {
                    self.window.move_(seat, serial);
                }
                Vec::new()
            }
            ManagerHit::CloseWindow => self.state.request_quit(),
            ManagerHit::SelectTab(i) => self.state.select_tab(i),
            ManagerHit::CloseTab(i) => self.state.close_tab(i),
            ManagerHit::NewTabBtn => self.state.new_tab(None),
            ManagerHit::BackBtn => self.state.go_back(),
            ManagerHit::ForwardBtn => self.state.go_forward(),
            ManagerHit::UpBtn => self.state.go_up(),
            ManagerHit::Breadcrumb(pane, path) => {
                let mut fx = self.state.focus_pane(pane);
                fx.extend(self.state.navigate_to(path));
                fx
            }
            ManagerHit::PathBarEdit(pane) => {
                let fx = self.state.focus_pane(pane);
                self.state.start_path_edit();
                fx
            }
            ManagerHit::PathInput => {
                self.state.focus = ManagerFocus::PathEdit;
                self.place_text_caret(ManagerFocus::PathEdit, pos.0);
                Vec::new()
            }
            ManagerHit::SearchInput => {
                self.state.focus = ManagerFocus::Search;
                self.place_text_caret(ManagerFocus::Search, pos.0);
                Vec::new()
            }
            ManagerHit::SearchClear => self.state.clear_search(),
            ManagerHit::SearchScopeToggle => self.state.toggle_search_scope(),
            ManagerHit::ToggleViewMode => self.state.toggle_view_mode(),
            ManagerHit::ToggleSplit => self.state.toggle_split_view(),
            ManagerHit::TogglePreview => self.state.toggle_preview(),
            ManagerHit::ToggleHidden => self.state.toggle_hidden(),
            ManagerHit::NewFolderBtn => {
                if self.state.inline_bar.is_some() {
                    self.state.dismiss_inline_bar();
                } else {
                    self.state.start_new_folder();
                }
                Vec::new()
            }
            ManagerHit::Place(target) => self.state.open_place(target),
            ManagerHit::FocusPane(pane) => self.state.focus_pane(pane),
            ManagerHit::SortCol(pane, col) => self.state.set_sort(pane, col),
            ManagerHit::PaneBackground(pane) => {
                let fx = self.state.focus_pane(pane);
                self.state.focus = ManagerFocus::FileList;
                fx
            }
            ManagerHit::FileRow(pane, vi) => {
                let now = Instant::now();
                let is_double = self.last_click.as_ref().is_some_and(|lc| {
                    lc.pane == pane
                        && lc.row == vi
                        && now.duration_since(lc.at) <= Duration::from_millis(DOUBLE_CLICK_MS)
                        && (lc.pos.0 - pos.0).abs() <= DOUBLE_CLICK_PX
                        && (lc.pos.1 - pos.1).abs() <= DOUBLE_CLICK_PX
                });
                if is_double && !mods.ctrl && !mods.shift {
                    self.last_click = None;
                    self.state.activate_row(pane, vi)
                } else {
                    self.last_click = Some(LastClick {
                        pane,
                        row: vi,
                        at: now,
                        pos,
                    });
                    let can_drag = self
                        .state
                        .current_tab()
                        .pane(pane)
                        .is_some_and(|p| !p.in_trash());
                    if can_drag {
                        self.drag_press = Some((pos.0, pos.1, serial));
                    }
                    self.state.click_row(pane, vi, mods)
                }
            }
            ManagerHit::TrashRestoreBtn => self.state.restore_selected_from_trash(),
            ManagerHit::TrashEmptyBtn => {
                self.state.prompt_empty_trash();
                Vec::new()
            }
            ManagerHit::InlineInput => {
                self.state.focus = ManagerFocus::InlineInput;
                self.place_text_caret(ManagerFocus::InlineInput, pos.0);
                Vec::new()
            }
            ManagerHit::InlineConfirm => self.state.confirm_inline_bar(),
            ManagerHit::InlineAlternate => self.state.alternate_inline_bar(),
            ManagerHit::InlineCancel => {
                self.state.dismiss_inline_bar();
                Vec::new()
            }
            ManagerHit::ConflictChoice(choice) => {
                self.state.answer_conflict(choice);
                Vec::new()
            }
            ManagerHit::ConflictApplyAll => {
                self.state.toggle_conflict_apply_to_all();
                Vec::new()
            }
            ManagerHit::JobTogglePause => self.state.toggle_pause_active_job(),
            ManagerHit::JobCancel => self.state.cancel_active_job(),
            ManagerHit::UndoBtn => self.state.undo_last(),
            ManagerHit::ContextBackdrop | ManagerHit::ContextMenuBg => Vec::new(),
            ManagerHit::ContextItem(_, action) => self.state.trigger_context_action(action),
            ManagerHit::PropertiesClose | ManagerHit::ModalBackdrop => {
                self.state.properties = None;
                Vec::new()
            }
        };

        self.apply_effects(effects);
        self.dirty = true;
    }

    fn handle_right_click(&mut self, pos: (f64, f64), serial: u32) {
        self.last_serial = serial;
        self.tooltip.clear();
        if self.state.context_menu.is_some()
            && matches!(
                self.hits.hit_test(pos.0, pos.1).map(|h| &h.action),
                Some(ManagerHit::ContextMenuBg | ManagerHit::ContextItem(_, _))
            )
        {
            return;
        }
        // Look past any ContextBackdrop so right-clicking a new row or field opens its menu at once.
        let hit = self
            .hits
            .targets
            .iter()
            .rev()
            .find(|t| {
                t.rect.contains(pos.0, pos.1)
                    && !matches!(
                        t.action,
                        ManagerHit::ContextBackdrop
                            | ManagerHit::ContextMenuBg
                            | ManagerHit::ContextItem(_, _)
                    )
            })
            .cloned();
        let effects = match hit.map(|h| h.action) {
            Some(ManagerHit::FileRow(pane, vi)) => {
                self.state.open_context_menu(pane, Some(vi), pos)
            }
            Some(ManagerHit::PaneBackground(pane)) => self.state.open_context_menu(pane, None, pos),
            Some(ManagerHit::Place(target)) => {
                self.state.open_place_context_menu(target, pos);
                Vec::new()
            }
            Some(ManagerHit::PathInput) => {
                self.state
                    .open_text_context_menu(ManagerFocus::PathEdit, pos);
                Vec::new()
            }
            Some(ManagerHit::SearchInput) => {
                self.state.open_text_context_menu(ManagerFocus::Search, pos);
                Vec::new()
            }
            Some(ManagerHit::InlineInput) => {
                self.state
                    .open_text_context_menu(ManagerFocus::InlineInput, pos);
                Vec::new()
            }
            _ => {
                self.state.context_menu = None;
                Vec::new()
            }
        };
        self.apply_effects(effects);
        self.dirty = true;
    }

    fn handle_middle_click(&mut self, pos: (f64, f64), serial: u32) {
        self.last_serial = serial;
        self.tooltip.clear();
        if self.state.context_menu.is_some() {
            self.state.context_menu = None;
            self.dirty = true;
            return;
        }
        let hit = self.hits.hit_test(pos.0, pos.1).cloned();
        let effects = match hit.map(|h| h.action) {
            Some(ManagerHit::SelectTab(i)) => self.state.close_tab(i),
            Some(ManagerHit::Place(target)) => self.state.open_place_in_new_tab(target),
            Some(ManagerHit::FileRow(pane_id, vi)) => {
                let dir_path = self
                    .state
                    .current_tab()
                    .pane(pane_id)
                    .and_then(|p| p.visible_entry(vi))
                    .filter(|e| e.is_dir)
                    .map(|e| e.path.clone());
                match dir_path {
                    Some(d) => self
                        .state
                        .new_tab(Some(crate::manager::state::PaneLocation::Dir(d))),
                    None => Vec::new(),
                }
            }
            _ => Vec::new(),
        };
        self.apply_effects(effects);
        self.dirty = true;
    }

    fn place_text_caret(&mut self, target_focus: ManagerFocus, click_x: f64) {
        let Some(&(_, rect, size, mono)) = self
            .hits
            .text_boxes
            .iter()
            .find(|(f, _, _, _)| *f == target_focus)
        else {
            return;
        };
        let font = if mono {
            self.look.mono_font.clone()
        } else {
            self.look.font.clone()
        };
        let ti = match target_focus {
            ManagerFocus::PathEdit => Some(&mut self.state.active_pane_mut().path_input),
            ManagerFocus::Search => Some(&mut self.state.active_pane_mut().search_input),
            ManagerFocus::InlineInput => self.state.inline_input_mut(),
            _ => None,
        };
        if let Some(ti) = ti {
            let local_x = (click_x - rect.x).max(0.0);
            if let Some(idx) = draw::with_measure_context(|cr| {
                draw::with_font(&font, || {
                    let caret_x = draw::text_index_x(cr, size, ti.as_str(), ti.cursor());
                    let scroll = (caret_x - (rect.w - 4.0)).max(0.0);
                    draw::text_x_to_index(cr, size, ti.as_str(), local_x + scroll)
                })
            }) {
                ti.set_cursor(idx, self.modifiers.shift);
            }
        }
    }

    fn maybe_start_drag(&mut self, pos: (f64, f64)) {
        let Some((px, py, serial)) = self.drag_press else {
            return;
        };
        let dx = pos.0 - px;
        let dy = pos.1 - py;
        if dx * dx + dy * dy < DRAG_START_PX * DRAG_START_PX {
            return;
        }
        self.drag_press = None;

        let paths: Vec<PathBuf> = self
            .state
            .active_pane()
            .selected_entries()
            .into_iter()
            .map(|e| e.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        let (Some(ddm), Some(dd)) = (&self.data_device_mgr, &self.data_device) else {
            return;
        };
        let source = ddm.create_drag_and_drop_source(
            &self.qh,
            ["text/uri-list", "text/plain;charset=utf-8", "text/plain"],
            DndAction::Copy | DndAction::Move,
        );
        source.start_drag(dd, self.window.wl_surface(), None, serial);
        self.drag_paths = paths;
        self.drag_source = Some(source);
    }

    fn check_spring_load(&mut self) {
        if let Some(dir) = self.spring_load.take_ready(Instant::now()) {
            let fx = self.state.navigate_to(dir.clone());
            self.apply_effects(fx);
            let list_rect = match self.state.current_tab().active_pane {
                PaneId::Left => self.hits.left_list_rect,
                PaneId::Right => self.hits.right_list_rect,
            };
            if let Some(rect) = list_rect {
                self.dnd_target = Some(DropTarget { dest: dir, rect });
            }
            self.dirty = true;
        }
    }

    fn update_dnd_hover(&mut self, x: f64, y: f64) {
        let Some(offer) = self
            .data_device
            .as_ref()
            .and_then(|dd| dd.data().drag_offer())
        else {
            self.spring_load.reset();
            return;
        };
        let has_uri_list =
            offer.with_mime_types(|mimes| mimes.iter().any(|m| m == "text/uri-list"));
        if !has_uri_list {
            offer.accept_mime_type(offer.serial, None);
            offer.set_actions(DndAction::None, DndAction::None);
            self.spring_load.reset();
            if self.dnd_target.take().is_some() {
                self.dirty = true;
            }
            return;
        }

        let target = resolve_drop_target(x, y, &self.state, &self.hits);
        let spring_target = if target.is_some() {
            resolve_spring_load_target(x, y, &self.state, &self.hits)
        } else {
            None
        };
        self.spring_load
            .update(spring_target.as_deref(), Instant::now());
        if let Some(ref tgt) = target {
            offer.accept_mime_type(offer.serial, Some("text/uri-list".to_string()));
            let prefer_copy = if !self.drag_paths.is_empty() {
                default_drop_is_copy(&self.drag_paths, &tgt.dest, self.modifiers.ctrl)
            } else {
                self.modifiers.ctrl
            };
            let preferred = if prefer_copy {
                DndAction::Copy
            } else {
                DndAction::Move
            };
            offer.set_actions(DndAction::Copy | DndAction::Move, preferred);
        } else {
            offer.accept_mime_type(offer.serial, None);
            offer.set_actions(DndAction::None, DndAction::None);
        }

        if self.dnd_target != target {
            self.dnd_target = target;
            self.dirty = true;
        }
    }

    fn compute_menu_anchor(&self) -> (f64, f64) {
        if matches!(
            self.state.focus,
            ManagerFocus::PathEdit | ManagerFocus::Search | ManagerFocus::InlineInput
        ) {
            if let Some(&(_, r, _, _)) = self
                .hits
                .text_boxes
                .iter()
                .find(|(f, _, _, _)| *f == self.state.focus)
            {
                return (r.x + 12.0, r.y + r.h + 2.0);
            }
        }
        let pane_id = self.state.current_tab().active_pane;
        if let Some(cur) = self.state.active_pane().cursor {
            if let Some(t) = self
                .hits
                .targets
                .iter()
                .find(|t| t.action == ManagerHit::FileRow(pane_id, cur))
            {
                return (t.rect.x + 28.0, t.rect.y + t.rect.h);
            }
        }
        let list_r = match pane_id {
            PaneId::Left => self.hits.left_list_rect,
            PaneId::Right => self.hits.right_list_rect,
        };
        list_r.map_or((260.0, 140.0), |r| (r.x + 24.0, r.y + 24.0))
    }

    fn handle_key_event(&mut self, event: KeyEvent, serial: u32) {
        self.last_serial = serial;
        if self.tooltip.clear() {
            self.dirty = true;
        }
        let mods = KeyMods {
            ctrl: self.modifiers.ctrl,
            alt: self.modifiers.alt,
            shift: self.modifiers.shift,
        };

        if self.state.context_menu.is_none()
            && mods.ctrl
            && !mods.alt
            && event
                .keysym
                .key_char()
                .and_then(infynitae_ui::search::shortcut_latin)
                == Some('v')
        {
            if matches!(
                self.state.focus,
                ManagerFocus::PathEdit | ManagerFocus::Search | ManagerFocus::InlineInput
            ) {
                self.request_text_paste();
            } else {
                self.request_file_paste_or_local();
            }
            return;
        }

        let Some(key) = map_manager_key_event(&event, mods) else {
            return;
        };
        self.state.menu_anchor = Some(self.compute_menu_anchor());
        let fx = self.state.handle_key(key, mods);
        self.apply_effects(fx);
        self.dirty = true;
    }
}

fn map_manager_key_event(event: &KeyEvent, mods: KeyMods) -> Option<ManagerKey> {
    let ks = event.keysym;
    match ks {
        Keysym::Up => return Some(ManagerKey::Up),
        Keysym::Down => return Some(ManagerKey::Down),
        Keysym::Left => return Some(ManagerKey::Left),
        Keysym::Right => return Some(ManagerKey::Right),
        Keysym::Page_Up => return Some(ManagerKey::PageUp),
        Keysym::Page_Down => return Some(ManagerKey::PageDown),
        Keysym::Home => return Some(ManagerKey::Home),
        Keysym::End => return Some(ManagerKey::End),
        Keysym::Return | Keysym::KP_Enter => return Some(ManagerKey::Enter),
        Keysym::Escape => return Some(ManagerKey::Escape),
        Keysym::Tab | Keysym::ISO_Left_Tab => return Some(ManagerKey::Tab),
        Keysym::BackSpace => return Some(ManagerKey::Backspace),
        Keysym::Delete => return Some(ManagerKey::Delete),
        Keysym::space => return Some(ManagerKey::Space),
        Keysym::F2 => return Some(ManagerKey::F2),
        Keysym::F3 => return Some(ManagerKey::F3),
        Keysym::F5 => return Some(ManagerKey::F5),
        Keysym::F10 => return Some(ManagerKey::F10),
        Keysym::Menu => return Some(ManagerKey::Menu),
        _ => {}
    }

    if mods.ctrl || mods.alt {
        let raw = ks.raw();
        if (0x20..=0x7e).contains(&raw) {
            if let Some(ch) = char::from_u32(raw) {
                return Some(ManagerKey::Char(ch));
            }
        }
        if let Some(ch) = ks.key_char().and_then(infynitae_ui::search::shortcut_latin) {
            return Some(ManagerKey::Char(ch));
        }
    }

    if let Some(ref s) = event.utf8 {
        if let Some(ch) = s.chars().next() {
            if !ch.is_control() {
                return Some(ManagerKey::Char(ch));
            }
        }
    }
    None
}

/* ---- SCTK and Wayland protocol trait implementations ---- */

impl CompositorHandler for ManagerApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if self._fractional_scale.is_none() {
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
        self.frame_pending = false;
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for ManagerApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for ManagerApp {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        let fx = self.state.request_quit();
        self.apply_effects(fx);
        self.dirty = true;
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
            .map(|n| n.get())
            .unwrap_or(self.width)
            .max(MIN_MGR_W);
        self.height = configure
            .new_size
            .1
            .map(|n| n.get())
            .unwrap_or(self.height)
            .max(MIN_MGR_H);
        self.configured = true;
        self.frame_pending = false;
        self.dirty = true;
    }
}

impl SeatHandler for ManagerApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        if self.seat.is_none() {
            if let Some(ref ddm) = self.data_device_mgr {
                self.data_device = Some(ddm.get_data_device(qh, &seat));
            }
            self.seat = Some(seat);
        }
    }
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if self.seat.is_none() {
            if self.data_device.is_none() {
                if let Some(ref ddm) = self.data_device_mgr {
                    self.data_device = Some(ddm.get_data_device(qh, &seat));
                }
            }
            self.seat = Some(seat.clone());
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(kbd) = self.seat_state.get_keyboard(qh, &seat, None) {
                self.keyboard = Some(kbd);
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(ptr) = self.seat_state.get_pointer(qh, &seat) {
                if let Some(ref mgr) = self.cursor_shape_mgr {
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

impl KeyboardHandler for ManagerApp {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        serial: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        self.last_serial = serial;
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        let mut changed = self.tooltip.clear();
        if self.state.context_menu.take().is_some() {
            changed = true;
        }
        if changed {
            self.dirty = true;
        }
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.handle_key_event(event, serial);
    }
    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.handle_key_event(event, serial);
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

impl PointerHandler for ManagerApp {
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
                    self.pointer_enter_serial = serial;
                    self.hover_pos = Some(ev.position);
                    self.last_hover_rect = self
                        .hits
                        .hit_test(ev.position.0, ev.position.1)
                        .map(|h| h.rect);
                    self.update_cursor();
                    self.dirty = true;
                }
                PointerEventKind::Leave { .. } => {
                    self.hover_pos = None;
                    self.last_hover_rect = None;
                    self.drag_press = None;
                    self.last_cursor = None;
                    self.tooltip.clear();
                    if let Some(menu) = self.state.context_menu.as_mut() {
                        menu.hovered = None;
                    }
                    self.dirty = true;
                }
                PointerEventKind::Motion { .. } => {
                    self.hover_pos = Some(ev.position);
                    self.maybe_start_drag(ev.position);
                    let hit = self.hits.hit_test(ev.position.0, ev.position.1);
                    let new_hover_rect = hit.map(|h| h.rect);
                    let mut changed = new_hover_rect != self.last_hover_rect;
                    self.last_hover_rect = new_hover_rect;
                    let tip_was_visible = self.tooltip.visible().is_some();
                    if let Some(menu) = self.state.context_menu.as_mut() {
                        let prev_hov = menu.hovered;
                        let prev_sel = menu.selected;
                        menu.selected = None;
                        menu.hovered = match hit.map(|h| &h.action) {
                            Some(ManagerHit::ContextItem(idx, _)) => Some(*idx),
                            _ => None,
                        };
                        if menu.hovered != prev_hov || menu.selected != prev_sel {
                            changed = true;
                        }
                        self.tooltip.clear();
                    } else if self.state.properties.is_none() {
                        let tip = self
                            .hits
                            .tooltips
                            .iter()
                            .rev()
                            .find(|(r, _)| r.contains(ev.position.0, ev.position.1))
                            .copied();
                        self.tooltip.hover(tip, Instant::now());
                    } else {
                        self.tooltip.clear();
                    }
                    if self.tooltip.visible().is_some() != tip_was_visible {
                        changed = true;
                    }
                    self.update_cursor();
                    if changed {
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button, serial, .. } => {
                    self.hover_pos = Some(ev.position);
                    if button == BTN_LEFT {
                        self.handle_left_click(ev.position, serial);
                    } else if button == BTN_RIGHT {
                        self.handle_right_click(ev.position, serial);
                    } else if button == BTN_MIDDLE {
                        self.handle_middle_click(ev.position, serial);
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    if self.tooltip.clear() {
                        self.dirty = true;
                    }
                    if self.state.context_menu.take().is_some() {
                        self.dirty = true;
                        continue;
                    }
                    let delta = if vertical.discrete != 0 {
                        vertical.discrete as f64 * 36.0
                    } else {
                        vertical.absolute * 2.0
                    };
                    if let Some(pos) = self.hover_pos {
                        if self
                            .hits
                            .places_rect
                            .is_some_and(|r| r.contains(pos.0, pos.1))
                        {
                            let next = (self.state.places_scroll + delta)
                                .clamp(0.0, self.hits.places_max_scroll);
                            if (next - self.state.places_scroll).abs() > f64::EPSILON {
                                self.state.places_scroll = next;
                                self.dirty = true;
                            }
                        } else if self
                            .hits
                            .left_list_rect
                            .is_some_and(|r| r.contains(pos.0, pos.1))
                        {
                            let pane = &mut self.state.current_tab_mut().left;
                            let next =
                                (pane.list_scroll + delta).clamp(0.0, self.hits.left_max_scroll);
                            if (next - pane.list_scroll).abs() > f64::EPSILON {
                                pane.list_scroll = next;
                                self.dirty = true;
                            }
                        } else if self
                            .hits
                            .right_list_rect
                            .is_some_and(|r| r.contains(pos.0, pos.1))
                        {
                            if let Some(ref mut pane) = self.state.current_tab_mut().right {
                                let next = (pane.list_scroll + delta)
                                    .clamp(0.0, self.hits.right_max_scroll);
                                if (next - pane.list_scroll).abs() > f64::EPSILON {
                                    pane.list_scroll = next;
                                    self.dirty = true;
                                }
                            }
                        }
                    }
                }
                PointerEventKind::Release { .. } => {
                    self.drag_press = None;
                }
            }
        }
    }
}

impl ShmHandler for ManagerApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl DataDeviceHandler for ManagerApp {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_device::WlDataDevice,
        x: f64,
        y: f64,
        _: &wl_surface::WlSurface,
    ) {
        self.dnd_selected_action = DndAction::None;
        self.spring_load.reset();
        self.update_dnd_hover(x, y);
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice) {
        self.dnd_selected_action = DndAction::None;
        self.spring_load.reset();
        if self.dnd_target.take().is_some() {
            self.dirty = true;
        }
    }
    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_device::WlDataDevice,
        x: f64,
        y: f64,
    ) {
        self.update_dnd_hover(x, y);
    }
    fn selection(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_device::WlDataDevice,
    ) {
    }
    fn drop_performed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_device::WlDataDevice,
    ) {
        let target = self.dnd_target.take();
        let selected_action = self.dnd_selected_action;
        self.dnd_selected_action = DndAction::None;
        self.spring_load.reset();
        self.dirty = true;

        let Some(offer) = self
            .data_device
            .as_ref()
            .and_then(|dd| dd.data().drag_offer())
        else {
            return;
        };
        let Some(target) = target else {
            offer.destroy();
            return;
        };
        let Ok(mut pipe) = offer.receive("text/uri-list".to_string()) else {
            offer.destroy();
            return;
        };
        let dest = target.dest;
        let ctrl_held = self.modifiers.ctrl;
        let tx = self.worker_tx.clone();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let mut limited = (&mut pipe).take(MAX_CLIPBOARD_BYTES as u64);
            let paths = if limited.read_to_end(&mut buf).is_ok() {
                String::from_utf8(buf)
                    .map(|s| parse_uri_list(&s))
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            offer.finish();
            offer.destroy();
            let copy = if selected_action == DndAction::Copy {
                true
            } else {
                default_drop_is_copy(&paths, &dest, ctrl_held)
            };
            let _ = tx.send(WorkerMsg::DropFiles { paths, dest, copy });
        });
    }
}

impl DataOfferHandler for ManagerApp {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        offer: &mut DragOffer,
        actions: DndAction,
    ) {
        if self.dnd_target.is_some() {
            let preferred = if self.modifiers.ctrl || !actions.contains(DndAction::Move) {
                DndAction::Copy
            } else {
                DndAction::Move
            };
            offer.set_actions(DndAction::Copy | DndAction::Move, preferred);
        }
    }
    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        action: DndAction,
    ) {
        self.dnd_selected_action = action;
    }
}

impl DataSourceHandler for ManagerApp {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
        _: Option<String>,
    ) {
    }
    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
        mime: String,
        mut fd: WritePipe,
    ) {
        let bytes = if self
            .drag_source
            .as_ref()
            .is_some_and(|ds| ds.inner() == source)
        {
            match mime.as_str() {
                "text/uri-list" => encode_uri_list(&self.drag_paths).into_bytes(),
                _ => encode_plain_paths(&self.drag_paths).into_bytes(),
            }
        } else {
            match &self.clipboard_payload {
                ClipboardPayload::Text(s) => s.as_bytes().to_vec(),
                ClipboardPayload::Files { mode, paths } => match mime.as_str() {
                    "x-special/gnome-copied-files" => {
                        encode_gnome_copied_files(*mode, paths).into_bytes()
                    }
                    "text/uri-list" => encode_uri_list(paths).into_bytes(),
                    _ => encode_plain_paths(paths).into_bytes(),
                },
            }
        };
        thread::spawn(move || {
            let _ = fd.write_all(&bytes);
        });
    }
    fn cancelled(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
    ) {
        if self
            .drag_source
            .as_ref()
            .is_some_and(|ds| ds.inner() == source)
        {
            self.drag_source = None;
            self.drag_paths.clear();
        } else if self
            .copy_source
            .as_ref()
            .is_some_and(|cs| cs.inner() == source)
        {
            self.copy_source = None;
        }
    }
    fn dnd_dropped(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
    ) {
    }
    fn dnd_finished(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
    ) {
        if self
            .drag_source
            .as_ref()
            .is_some_and(|ds| ds.inner() == source)
        {
            self.drag_source = None;
            self.drag_paths.clear();
        }
    }
    fn action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
        _: DndAction,
    ) {
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for ManagerApp {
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

delegate_noop!(ManagerApp: ignore WpViewporter);
delegate_noop!(ManagerApp: ignore WpViewport);
delegate_noop!(ManagerApp: ignore WpFractionalScaleManagerV1);
delegate_noop!(ManagerApp: ignore WpCursorShapeManagerV1);
delegate_noop!(ManagerApp: ignore WpCursorShapeDeviceV1);

delegate_dispatch2!(ManagerApp);
delegate_registry!(ManagerApp);

impl ProvidesRegistryState for ManagerApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}
