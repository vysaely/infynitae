//! Native Wayland window (`xdg_toplevel`, app id `infynitae-calc`) on SCTK 0.21 + calloop:
//! HiDPI SHM Cairo rendering via `infynitae_ui::surface`, live theme reload via `LookWatcher`,
//! native Wayland clipboard copy/paste off the UI thread, and debounced auto-save.

use crate::state::{Effect, Hit, State, TOAST_TTL};
use crate::store;
use crate::ui::{self, Layout, MIN_H, MIN_W, ROW_H};
use infynitae_ui::clipboard;
use infynitae_ui::look::{look_path, Look, LookWatcher};
use infynitae_ui::surface;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::channel::{self, Event as ChanEvent, Sender};
use smithay_client_toolkit::reexports::calloop::generic::Generic;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{
    EventLoop, Interest, LoopHandle, Mode, PostAction,
};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::pointer::{
    PointerEvent, PointerEventKind, PointerHandler, BTN_LEFT,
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
use std::path::PathBuf;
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

pub const APP_ID: &str = "infynitae-calc";
const DEFAULT_W: u32 = 760;
const DEFAULT_H: u32 = 520;
const SAVE_DEBOUNCE: Duration = Duration::from_millis(400);
const DOUBLE_CLICK: Duration = Duration::from_millis(380);
const MAX_PASTE_BYTES: usize = 256 * 1024;

enum BgMsg {
    Pasted(Result<String, String>),
}

pub fn run() -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("Wayland connect: {e}"))?;
    let (globals, event_queue) =
        registry_queue_init::<App>(&conn).map_err(|e| format!("Wayland registry: {e}"))?;
    let qh = event_queue.handle();

    let registry_state = RegistryState::new(&globals);
    let compositor =
        CompositorState::bind(&globals, &qh).map_err(|e| format!("compositor: {e}"))?;
    let xdg_shell = XdgShell::bind(&globals, &qh).map_err(|e| format!("xdg_shell: {e}"))?;
    let shm = Shm::bind(&globals, &qh).map_err(|e| format!("wl_shm: {e}"))?;
    let output_state = OutputState::new(&globals, &qh);
    let seat_state = SeatState::new(&globals, &qh);

    let viewporter = globals.bind::<WpViewporter, _, _>(&qh, 1..=1, ()).ok();
    let frac_mgr = globals
        .bind::<WpFractionalScaleManagerV1, _, _>(&qh, 1..=1, ())
        .ok();
    let cursor_shape_mgr = globals
        .bind::<WpCursorShapeManagerV1, _, _>(&qh, 1..=1, ())
        .ok();

    let wl_surface = compositor.create_surface(&qh);
    let viewport = viewporter
        .as_ref()
        .map(|vp| vp.get_viewport(&wl_surface, &qh, ()));
    let fractional_scale = frac_mgr
        .as_ref()
        .map(|m| m.get_fractional_scale(&wl_surface, &qh, ()));

    let window = xdg_shell.create_window(wl_surface, WindowDecorations::ServerDefault, &qh);
    window.set_title("Calculator");
    window.set_app_id(APP_ID);
    window.set_min_size(Some((MIN_W, MIN_H)));
    window.commit();

    let pool = SlotPool::new((DEFAULT_W * DEFAULT_H * 4) as usize, &shm)
        .map_err(|e| format!("shm pool: {e}"))?;

    let mut event_loop: EventLoop<App> =
        EventLoop::try_new().map_err(|e| format!("event loop: {e}"))?;
    let loop_handle = event_loop.handle();

    let (bg_tx, bg_rx) = channel::channel::<BgMsg>();
    loop_handle
        .insert_source(bg_rx, |ev, _, app| {
            if let ChanEvent::Msg(BgMsg::Pasted(Ok(text))) = ev {
                let now = Instant::now();
                if app.state.renaming.is_some() {
                    app.state.rename_insert(&text);
                } else {
                    app.state.insert_text(&text, now);
                    app.keep_cursor_visible();
                }
                app.dirty = true;
                app.schedule_save();
            }
        })
        .map_err(|e| format!("channel source: {e}"))?;

    WaylandSource::new(conn, event_queue)
        .insert(loop_handle.clone())
        .map_err(|e| format!("wayland source: {e}"))?;

    let look = Look::load();

    if let Some(watcher) = look_path().and_then(LookWatcher::watch) {
        let _ = loop_handle.insert_source(
            Generic::new(watcher, Interest::READ, Mode::Level),
            |_, watcher, app| {
                if let Some(next_look) = watcher.poll_changed() {
                    app.look = next_look;
                    app.dirty = true;
                }
                Ok(PostAction::Continue)
            },
        );
    }

    let store_dir = store::default_dir();
    let nb = store_dir.as_deref().map(store::load).unwrap_or_default();

    let mut app = App {
        registry_state,
        output_state,
        seat_state,
        shm,
        window,
        pool,
        viewport,
        fractional_scale,
        cursor_shape_mgr,
        cursor_device: None,
        keyboard: None,
        pointer: None,
        loop_handle,
        bg_tx,
        store_dir,
        look,
        state: State::new(nb),
        layout: Layout::default(),
        width: DEFAULT_W,
        height: DEFAULT_H,
        scale_120: 120,
        configured: false,
        focused: true,
        dirty: false,
        quit: false,
        modifiers: Modifiers::default(),
        hover: None,
        hover_hit: None,
        pointer_serial: None,
        last_cursor: None,
        dragging: false,
        last_click: None,
        save_timer_armed: false,
        toast_timer_armed: false,
    };

    while !app.quit {
        if app.configured && app.dirty {
            app.draw(&qh);
        }
        event_loop
            .dispatch(None, &mut app)
            .map_err(|e| format!("dispatch: {e}"))?;
    }

    app.flush_save();
    Ok(())
}

struct App {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    window: Window,
    pool: SlotPool,
    viewport: Option<WpViewport>,
    fractional_scale: Option<WpFractionalScaleV1>,
    cursor_shape_mgr: Option<WpCursorShapeManagerV1>,
    cursor_device: Option<WpCursorShapeDeviceV1>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    loop_handle: LoopHandle<'static, App>,
    bg_tx: Sender<BgMsg>,
    store_dir: Option<PathBuf>,
    look: Look,
    state: State,
    layout: Layout,
    width: u32,
    height: u32,
    scale_120: u32,
    configured: bool,
    focused: bool,
    dirty: bool,
    quit: bool,
    modifiers: Modifiers,
    hover: Option<(f64, f64)>,
    hover_hit: Option<Hit>,
    pointer_serial: Option<u32>,
    last_cursor: Option<Shape>,
    dragging: bool,
    last_click: Option<(Instant, Hit, (f64, f64))>,
    save_timer_armed: bool,
    toast_timer_armed: bool,
}

impl App {
    fn draw(&mut self, _qh: &QueueHandle<Self>) {
        self.dirty = false;
        let wl_surf = self.window.wl_surface().clone();
        let look = &self.look;
        let state = &self.state;
        let hover_hit = self.hover_hit;
        let focused = self.focused;
        if let Ok(layout) = surface::draw_shm_frame::<_, App, _>(
            &mut self.pool,
            &wl_surf,
            self.viewport.as_ref(),
            None,
            self.width,
            self.height,
            self.scale_120,
            |cr, lw, lh| ui::render(cr, look, state, lw, lh, hover_hit, focused),
        ) {
            self.layout = layout;
            self.state.scroll = self.state.scroll.clamp(0.0, self.layout.max_scroll);
            self.state.sidebar_scroll = self
                .state
                .sidebar_scroll
                .clamp(0.0, self.layout.sidebar_max_scroll);
            if let Some((px, py)) = self.hover {
                self.hover_hit = self.layout.at(px, py);
                self.update_cursor();
            }
        }
    }

    fn keep_cursor_visible(&mut self) {
        let view_h = self.layout.editor_rect.3.max(ROW_H);
        self.state.ensure_cursor_visible(ROW_H, view_h);
    }

    fn flush_save(&mut self) {
        if !self.state.needs_save {
            return;
        }
        self.state.needs_save = false;
        if let Some(ref dir) = self.store_dir {
            if let Err(e) = store::save(dir, &self.state.nb) {
                eprintln!("infynitae-calc: save: {e}");
            }
        }
    }

    fn schedule_save(&mut self) {
        if self.save_timer_armed || !self.state.needs_save {
            return;
        }
        self.save_timer_armed = true;
        let _ = self
            .loop_handle
            .insert_source(Timer::from_duration(SAVE_DEBOUNCE), |_, _, app| {
                app.save_timer_armed = false;
                if let Some(last) = app.state.last_edit {
                    let elapsed = last.elapsed();
                    if elapsed < SAVE_DEBOUNCE {
                        app.save_timer_armed = true;
                        return TimeoutAction::ToDuration(SAVE_DEBOUNCE - elapsed);
                    }
                }
                app.flush_save();
                TimeoutAction::Drop
            });
    }

    fn schedule_toast_clear(&mut self) {
        if self.toast_timer_armed || self.state.toast.is_none() {
            return;
        }
        self.toast_timer_armed = true;
        let _ = self
            .loop_handle
            .insert_source(Timer::from_duration(TOAST_TTL), |_, _, app| {
                app.toast_timer_armed = false;
                let now = Instant::now();
                if let Some((_, at)) = app.state.toast {
                    let elapsed = now.duration_since(at);
                    if elapsed < TOAST_TTL {
                        app.toast_timer_armed = true;
                        return TimeoutAction::ToDuration(TOAST_TTL - elapsed);
                    }
                }
                if app.state.expire_toast(now) {
                    app.dirty = true;
                }
                TimeoutAction::Drop
            });
    }

    fn run_effect(&mut self, effect: Option<Effect>) {
        let Some(eff) = effect else { return };
        match eff {
            Effect::Copy(text) => {
                std::thread::spawn(move || {
                    let _ = clipboard::copy_text(&text);
                });
                self.schedule_toast_clear();
            }
            Effect::Paste => {
                let tx = self.bg_tx.clone();
                std::thread::spawn(move || {
                    let res = clipboard::paste_text(MAX_PASTE_BYTES);
                    let _ = tx.send(BgMsg::Pasted(res));
                });
            }
            Effect::Quit => {
                self.quit = true;
            }
        }
    }

    fn update_cursor(&mut self) {
        let shape = match self.hover_hit {
            Some(Hit::Editor | Hit::RenameField) => Shape::Text,
            Some(
                Hit::Answer(_)
                | Hit::Page(_)
                | Hit::DeletePage(_)
                | Hit::NewPage
                | Hit::ToggleSidebar,
            ) => Shape::Pointer,
            None => Shape::Default,
        };
        if self.last_cursor == Some(shape) {
            return;
        }
        if let (Some(dev), Some(serial)) = (&self.cursor_device, self.pointer_serial) {
            dev.set_shape(serial, shape);
            self.last_cursor = Some(shape);
        }
    }

    fn handle_key(&mut self, ev: KeyEvent) {
        let now = Instant::now();
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        let alt = self.modifiers.alt;

        // Inline page rename mode takes keyboard focus cleanly.
        if self.state.renaming.is_some() {
            match ev.keysym {
                Keysym::Return | Keysym::KP_Enter => {
                    self.state.commit_rename();
                    self.flush_save();
                }
                Keysym::Escape => {
                    self.state.cancel_rename();
                }
                Keysym::BackSpace => {
                    self.state.rename_backspace();
                }
                Keysym::v | Keysym::V if ctrl => {
                    self.run_effect(Some(Effect::Paste));
                }
                _ => {
                    if !ctrl && !alt {
                        if let Some(ref utf8) = ev.utf8 {
                            self.state.rename_insert(utf8);
                        }
                    }
                }
            }
            self.dirty = true;
            return;
        }

        // Global shortcuts (with Cyrillic layout fallback for Ctrl shortcuts).
        let latin_ctrl = if ctrl {
            ev.keysym
                .key_char()
                .and_then(infynitae_ui::search::shortcut_latin)
        } else {
            None
        };

        if ctrl {
            match latin_ctrl {
                Some('q') => {
                    self.run_effect(Some(Effect::Quit));
                    return;
                }
                Some('n') => {
                    self.state.new_page(now);
                    self.flush_save();
                    self.dirty = true;
                    return;
                }
                Some('w') => {
                    let active = self.state.nb.active;
                    self.state.delete_page(active, now);
                    self.flush_save();
                    self.dirty = true;
                    return;
                }
                Some('b') => {
                    self.state.sidebar_open = !self.state.sidebar_open;
                    self.dirty = true;
                    return;
                }
                Some('a') => {
                    self.state.select_all();
                    self.dirty = true;
                    return;
                }
                Some('c') => {
                    let eff = self.state.copy(now);
                    self.run_effect(eff);
                    self.dirty = true;
                    return;
                }
                Some('x') => {
                    let eff = self.state.cut(now);
                    self.run_effect(eff);
                    self.schedule_save();
                    self.dirty = true;
                    return;
                }
                Some('v') => {
                    self.run_effect(Some(Effect::Paste));
                    return;
                }
                Some('z') => {
                    if shift {
                        self.state.redo(now);
                    } else {
                        self.state.undo(now);
                    }
                    self.keep_cursor_visible();
                    self.schedule_save();
                    self.dirty = true;
                    return;
                }
                Some('y') => {
                    self.state.redo(now);
                    self.keep_cursor_visible();
                    self.schedule_save();
                    self.dirty = true;
                    return;
                }
                Some(d @ '1'..='9') => {
                    let idx = (d as u8 - b'1') as usize;
                    self.flush_save();
                    self.state.select_page(idx);
                    self.flush_save();
                    self.dirty = true;
                    return;
                }
                _ => {}
            }
            if matches!(ev.keysym, Keysym::Tab | Keysym::ISO_Left_Tab) {
                self.flush_save();
                self.state.cycle_page(if shift { -1 } else { 1 });
                self.flush_save();
                self.dirty = true;
                return;
            }
        }

        match ev.keysym {
            Keysym::F2 => {
                let active = self.state.nb.active;
                self.state.sidebar_open = true;
                self.state.start_rename(active);
            }
            Keysym::Escape => {
                self.state.anchor = None;
            }
            Keysym::Return | Keysym::KP_Enter => {
                self.state.insert_text("\n", now);
                self.keep_cursor_visible();
                self.schedule_save();
            }
            Keysym::BackSpace => {
                self.state.backspace(ctrl, now);
                self.keep_cursor_visible();
                self.schedule_save();
            }
            Keysym::Delete => {
                self.state.delete(ctrl, now);
                self.keep_cursor_visible();
                self.schedule_save();
            }
            Keysym::Left => {
                self.state.move_left(ctrl, shift);
                self.keep_cursor_visible();
            }
            Keysym::Right => {
                self.state.move_right(ctrl, shift);
                self.keep_cursor_visible();
            }
            Keysym::Up => {
                self.state.move_vertical(-1, shift);
                self.keep_cursor_visible();
            }
            Keysym::Down => {
                self.state.move_vertical(1, shift);
                self.keep_cursor_visible();
            }
            Keysym::Home => {
                self.state.move_home(ctrl, shift);
                self.keep_cursor_visible();
            }
            Keysym::End => {
                self.state.move_end(ctrl, shift);
                self.keep_cursor_visible();
            }
            Keysym::Page_Up => {
                let rows = ((self.layout.editor_rect.3 / ROW_H).floor() as isize).max(1);
                self.state.move_vertical(-rows, shift);
                self.keep_cursor_visible();
            }
            Keysym::Page_Down => {
                let rows = ((self.layout.editor_rect.3 / ROW_H).floor() as isize).max(1);
                self.state.move_vertical(rows, shift);
                self.keep_cursor_visible();
            }
            _ => {
                if !ctrl && !alt {
                    if let Some(ref utf8) = ev.utf8 {
                        let printable: String = utf8.chars().filter(|c| !c.is_control()).collect();
                        if !printable.is_empty() {
                            self.state.insert_text(&printable, now);
                            self.keep_cursor_visible();
                            self.schedule_save();
                        }
                    }
                }
            }
        }
        self.dirty = true;
    }

    fn handle_press(&mut self, pos: (f64, f64)) {
        let now = Instant::now();
        let hit = self.layout.at(pos.0, pos.1);
        let is_double = self.last_click.is_some_and(|(at, prev_hit, prev_pos)| {
            now.duration_since(at) <= DOUBLE_CLICK
                && Some(prev_hit) == hit
                && (pos.0 - prev_pos.0).abs() < 6.0
                && (pos.1 - prev_pos.1).abs() < 6.0
        });
        if let Some(h) = hit {
            self.last_click = Some((now, h, pos));
        }

        if self.state.renaming.is_some() && hit != Some(Hit::RenameField) {
            self.state.commit_rename();
            self.flush_save();
        }

        match hit {
            Some(Hit::ToggleSidebar) => {
                self.state.sidebar_open = !self.state.sidebar_open;
            }
            Some(Hit::NewPage) => {
                self.flush_save();
                self.state.new_page(now);
                self.flush_save();
            }
            Some(Hit::Page(idx)) => {
                if is_double {
                    self.state.start_rename(idx);
                } else {
                    self.flush_save();
                    self.state.select_page(idx);
                    self.flush_save();
                }
            }
            Some(Hit::DeletePage(idx)) => {
                self.state.delete_page(idx, now);
                self.flush_save();
            }
            Some(Hit::Answer(line)) => {
                let eff = self.state.copy_answer(line, now);
                self.run_effect(eff);
            }
            Some(Hit::Editor) => {
                let byte_pos =
                    ui::hit_test_editor(&self.look, &self.state, &self.layout, pos.0, pos.1);
                if is_double {
                    self.state.select_word_at(byte_pos);
                } else {
                    self.state.set_cursor_at(byte_pos, self.modifiers.shift);
                    self.dragging = true;
                }
            }
            Some(Hit::RenameField) | None => {}
        }
        self.dirty = true;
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
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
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
            if let Ok(kbd) = self.seat_state.get_keyboard_with_repeat(
                qh,
                &seat,
                None,
                self.loop_handle.clone(),
                Box::new(|app, _kbd, ev| app.handle_key(ev)),
            ) {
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
        self.focused = true;
        self.dirty = true;
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.focused = false;
        self.dirty = true;
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.handle_key(event);
    }
    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.handle_key(event);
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
                    self.hover_hit = self.layout.at(ev.position.0, ev.position.1);
                    self.update_cursor();
                    self.dirty = true;
                }
                PointerEventKind::Leave { .. } => {
                    self.hover = None;
                    self.hover_hit = None;
                    self.dragging = false;
                    self.dirty = true;
                }
                PointerEventKind::Motion { .. } => {
                    self.hover = Some(ev.position);
                    let next_hit = self.layout.at(ev.position.0, ev.position.1);
                    if self.dragging {
                        let byte_pos = ui::hit_test_editor(
                            &self.look,
                            &self.state,
                            &self.layout,
                            ev.position.0,
                            ev.position.1,
                        );
                        self.state.set_cursor_at(byte_pos, true);
                        self.dirty = true;
                    } else if next_hit != self.hover_hit {
                        self.hover_hit = next_hit;
                        self.dirty = true;
                    }
                    self.update_cursor();
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    self.handle_press(ev.position);
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                    self.dragging = false;
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let dy = if vertical.discrete != 0 {
                        vertical.discrete as f64 * ROW_H * 1.5
                    } else {
                        vertical.absolute
                    };
                    if dy.abs() > 0.01 {
                        let in_sidebar =
                            self.layout.sidebar_rect.is_some_and(|(sx, sy, sw, sh)| {
                                ev.position.0 >= sx
                                    && ev.position.0 <= sx + sw
                                    && ev.position.1 >= sy
                                    && ev.position.1 <= sy + sh
                            });
                        if in_sidebar {
                            let next = (self.state.sidebar_scroll + dy)
                                .clamp(0.0, self.layout.sidebar_max_scroll);
                            if (next - self.state.sidebar_scroll).abs() > 0.01 {
                                self.state.sidebar_scroll = next;
                                self.dirty = true;
                            }
                        } else {
                            let next = (self.state.scroll + dy).clamp(0.0, self.layout.max_scroll);
                            if (next - self.state.scroll).abs() > 0.01 {
                                self.state.scroll = next;
                                self.dirty = true;
                            }
                        }
                    }
                }
                _ => {}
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
