//! `zwlr_foreign_toplevel_manager_v1`: the window list task bars use (waybar's taskbar, rofi's
//! window mode), with the requests to activate, close, maximize and fullscreen a window.
//!
//! A window is listed while it is mapped (the same set as `ext_foreign_toplevel_list_v1`). Its
//! title, app id and state are compared with what each handle was last told whenever Core's
//! effects are applied, and only a change is sent.
//!
//! Activating goes through the same path as `xdg_activation` (`Core::activation_request`): it
//! focuses the window and moves the camera only when the request is the user's, that is when the
//! bar asking holds the pointer or the keyboard focus (the user just clicked it); otherwise the
//! window only asks for attention. A program in the background cannot move the focus.

use std::collections::HashMap;

use infynitae_core::output::OutputId;
use infynitae_core::protocol::ToplevelRequest;
use infynitae_core::stage::ElementId;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;
use wayland_protocols_wlr::foreign_toplevel::v1::server::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

use crate::WaylandState;

/// What a handle was last told about its window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Told {
    title: String,
    app_id: String,
    states: Vec<u32>,
    /// The screens it is on: those it fills (its fullscreen in front, or fitted), else every screen.
    outputs: Vec<OutputId>,
}

/// The managers bound by clients and the handles of every listed window.
pub struct WlrToplevelsState {
    #[expect(
        dead_code,
        reason = "owns the zwlr_foreign_toplevel_manager_v1 global for the state's lifetime"
    )]
    global: GlobalId,
    managers: Vec<ZwlrForeignToplevelManagerV1>,
    handles: HashMap<ElementId, (Vec<ZwlrForeignToplevelHandleV1>, Told)>,
    pub(crate) dirty: bool,
    last_focus: Option<ElementId>,
    last_stage_generation: u64,
    last_output_count: usize,
    /// What each screen shows in front (a fullscreen window not stepped aside), as last told:
    /// a step aside or back changes what is reported without changing focus or the stage.
    last_presenting: Vec<Option<ElementId>>,
    sync_count: u64,
}

impl WlrToplevelsState {
    pub fn new(dh: &DisplayHandle, gate: crate::trust::Gate) -> Self {
        Self {
            global: dh
                .create_global::<WaylandState, ZwlrForeignToplevelManagerV1, crate::trust::Gate>(
                    3, gate,
                ),
            managers: Vec::new(),
            handles: HashMap::new(),
            dirty: true,
            last_focus: None,
            last_stage_generation: u64::MAX,
            last_output_count: usize::MAX,
            last_presenting: Vec::new(),
            sync_count: 0,
        }
    }
}

impl WaylandState {
    /// The window's title, app id and protocol states now.
    fn wlr_toplevel_now(&self, id: ElementId) -> Told {
        let mut told = Told::default();
        let Some(toplevel) = self.window(id).and_then(|w| w.toplevel()) else {
            return told;
        };
        smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
            if let Some(d) = states.data_map.get::<XdgToplevelSurfaceData>() {
                let d = crate::lock_unpoisoned(d);
                told.title = d.title.clone().unwrap_or_default();
                told.app_id = d.app_id.clone().unwrap_or_default();
            }
        });
        let current = toplevel.current_state().states;
        use zwlr_foreign_toplevel_handle_v1::State;
        // a window as large as the view counts: to the bar and the edge it is the same (Core::fills_view)
        if current.contains(xdg_toplevel::State::Maximized) || self.core.fills_view(id) {
            told.states.push(State::Maximized as u32);
        }
        if self.core.focus().target() == Some(id) {
            told.states.push(State::Activated as u32);
        }
        // a window that fills a screen and counts as fullscreen there (`FIT_IS_FULLSCREEN`, fitted.rs) is told
        // as one too: taskbars and the edge treat it the same (the edge unmaps its closed panels over it)
        // a fullscreen window the user stepped aside from covers nothing: told as fullscreen, the
        // edge kept its panels unmapped over the desktop (AUDIT_LAYERS finding 4, owner 2026-11-15:
        // panels lagged and dead after leaving fullscreen)
        if (current.contains(xdg_toplevel::State::Fullscreen) && self.presents_in_front(id))
            || self.fitted_windows.values().any(|&w| w == id)
        {
            told.states.push(State::Fullscreen as u32);
        }
        if self.core.stage().is_minimized(id) {
            told.states.push(State::Minimized as u32);
        }
        told.outputs = self.wlr_toplevel_outputs(id);
        told
    }

    /// The screens `id` is on for a bar: the ones it fills, else every screen (a canvas window
    /// is on no screen in particular). A fullscreen window on one screen is not on the others,
    /// or the edge unmapped its panels on every screen (AUDIT_LAYERS 4b, AUDIT_PRESENTATION B7).
    fn wlr_toplevel_outputs(&self, id: ElementId) -> Vec<OutputId> {
        let filled: Vec<OutputId> = self
            .outputs
            .iter()
            .map(|h| h.id)
            .filter(|&o| {
                (self.core.presentation(o) == Some(id) && !self.core.is_presentation_suppressed(o))
                    || self.fitted_windows.get(&o) == Some(&id)
            })
            .collect();
        if filled.is_empty() {
            self.outputs.iter().map(|h| h.id).collect()
        } else {
            filled
        }
    }

    /// Sends `output_enter` or `output_leave` (`enter`) on `handle` for screen `id`. Sent as an
    /// `Event`: the name `output_enter` is kept for Smithay's `Window::output_enter`, which the
    /// architecture rejects (OB-26).
    fn wlr_toplevel_output_event(
        &self,
        handle: &ZwlrForeignToplevelHandleV1,
        id: OutputId,
        enter: bool,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Event;
        let (Some(client), Some(h)) = (handle.client(), self.outputs.iter().find(|h| h.id == id))
        else {
            return;
        };
        for output in h.output.client_outputs(&client) {
            let event = if enter {
                Event::OutputEnter { output }
            } else {
                Event::OutputLeave { output }
            };
            handle.send_event(event).ok();
        }
    }

    /// Whether `id` is in front of some screen as its fullscreen window (not stepped aside).
    fn presents_in_front(&self, id: ElementId) -> bool {
        self.core.outputs().iter().any(|o| {
            self.core.presentation(o.id) == Some(id) && !self.core.is_presentation_suppressed(o.id)
        })
    }

    /// What each screen shows in front now (see `last_presenting`).
    fn presenting_now(&self) -> Vec<Option<ElementId>> {
        self.core
            .outputs()
            .iter()
            .map(|o| {
                self.core
                    .presentation(o.id)
                    .filter(|_| !self.core.is_presentation_suppressed(o.id))
            })
            .collect()
    }

    /// Creates the handle of `id` for one manager and tells it everything.
    fn wlr_toplevel_announce(
        &self,
        manager: &ZwlrForeignToplevelManagerV1,
        id: ElementId,
        now: &Told,
    ) -> Option<ZwlrForeignToplevelHandleV1> {
        let client = manager.client()?;
        let handle = client
            .create_resource::<ZwlrForeignToplevelHandleV1, ElementId, WaylandState>(
                &self.dh,
                manager.version(),
                id,
            )
            .ok()?;
        manager.toplevel(&handle);
        handle.title(now.title.clone());
        handle.app_id(now.app_id.clone());
        for &o in &now.outputs {
            self.wlr_toplevel_output_event(&handle, o, true);
        }
        handle.state(states_bytes(&now.states));
        handle.done();
        Some(handle)
    }

    /// Fast check on toplevel surface commit: only marks `wlr_toplevels` dirty and syncs when
    /// this window's maximized/fullscreen state actually changed (or the handle is not yet known),
    /// avoiding an O(N) full rebuild on every 60–240 Hz frame commit.
    pub(crate) fn sync_wlr_toplevel_on_commit(
        &mut self,
        id: ElementId,
        acked_fullscreen: bool,
        acked_maximized: bool,
    ) {
        if self.wlr_toplevels.managers.is_empty() && self.wlr_toplevels.handles.is_empty() {
            return;
        }
        let needs_sync = match self.wlr_toplevels.handles.get(&id) {
            None => true,
            Some((_, told)) => {
                use zwlr_foreign_toplevel_handle_v1::State;
                let want_max = acked_maximized || self.core.fills_view(id);
                let want_fs = (acked_fullscreen && self.presents_in_front(id))
                    || self.fitted_windows.values().any(|&w| w == id);
                let had_max = told.states.contains(&(State::Maximized as u32));
                let had_fs = told.states.contains(&(State::Fullscreen as u32));
                want_max != had_max || want_fs != had_fs
            }
        };
        if needs_sync {
            self.wlr_toplevels.dirty = true;
            self.sync_wlr_toplevels();
        }
    }

    /// Brings every handle up to date: new windows announced, closed ones closed, changes sent.
    pub(crate) fn sync_wlr_toplevels(&mut self) {
        if self.wlr_toplevels.managers.is_empty() && self.wlr_toplevels.handles.is_empty() {
            return;
        }
        let current_focus = self.core.focus().target();
        let stage_gen = self.core.stage().map_generation();
        let output_count = self.outputs.len();
        let core_outputs = self.core.outputs();
        let presenting_same = self.wlr_toplevels.last_presenting.len() == core_outputs.len()
            && core_outputs
                .iter()
                .zip(&self.wlr_toplevels.last_presenting)
                .all(|(o, p)| {
                    self.core
                        .presentation(o.id)
                        .filter(|_| !self.core.is_presentation_suppressed(o.id))
                        == *p
                });
        if !self.wlr_toplevels.dirty
            && presenting_same
            && self.wlr_toplevels.last_focus == current_focus
            && self.wlr_toplevels.last_stage_generation == stage_gen
            && self.wlr_toplevels.last_output_count == output_count
        {
            return;
        }
        let presenting = self.presenting_now();
        self.wlr_toplevels.dirty = false;
        self.wlr_toplevels.last_focus = current_focus;
        self.wlr_toplevels.last_stage_generation = stage_gen;
        self.wlr_toplevels.last_output_count = output_count;
        self.wlr_toplevels.last_presenting = presenting;
        self.wlr_toplevels.sync_count = self.wlr_toplevels.sync_count.wrapping_add(1);

        // in the order the windows were opened (ids only grow): the bar lists them so
        let mut listed: Vec<ElementId> = self.foreign_toplevels.keys().copied().collect();
        listed.sort();
        let gone: Vec<ElementId> = self
            .wlr_toplevels
            .handles
            .keys()
            .filter(|id| !self.foreign_toplevels.contains_key(id))
            .copied()
            .collect();
        for id in gone {
            if let Some((handles, _)) = self.wlr_toplevels.handles.remove(&id) {
                for h in handles {
                    h.closed();
                }
            }
        }
        for id in listed {
            let now = self.wlr_toplevel_now(id);
            match self.wlr_toplevels.handles.get_mut(&id) {
                Some((handles, told)) => {
                    if *told == now {
                        continue;
                    }
                    handles.retain(|h| h.is_alive());
                    let handles = handles.clone();
                    let told = std::mem::replace(told, now.clone());
                    for h in handles.iter() {
                        for &o in told.outputs.iter().filter(|o| !now.outputs.contains(o)) {
                            self.wlr_toplevel_output_event(h, o, false);
                        }
                        for &o in now.outputs.iter().filter(|o| !told.outputs.contains(o)) {
                            self.wlr_toplevel_output_event(h, o, true);
                        }
                        if told.title != now.title {
                            h.title(now.title.clone());
                        }
                        if told.app_id != now.app_id {
                            h.app_id(now.app_id.clone());
                        }
                        if told.states != now.states {
                            h.state(states_bytes(&now.states));
                        }
                        h.done();
                    }
                }
                None => {
                    let managers = self.wlr_toplevels.managers.clone();
                    let handles = managers
                        .iter()
                        .filter_map(|m| self.wlr_toplevel_announce(m, id, &now))
                        .collect();
                    self.wlr_toplevels.handles.insert(id, (handles, now));
                }
            }
        }
    }

    /// `activate`: the user's when the asking client holds the pointer or the keyboard focus.
    /// Whether `client` holds the pointer or the keyboard: a request from it is the user's.
    fn wlr_client_in_use(&self, client: &Client) -> bool {
        let holds =
            |s: Option<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>| {
                s.and_then(|s| s.client())
                    .is_some_and(|c| c.id() == client.id())
            };
        let pointer = self.pointer_handle().current_focus();
        let keyboard = self.seat.get_keyboard().and_then(|k| k.current_focus());
        holds(pointer) || holds(keyboard)
    }

    fn wlr_toplevel_activate(&mut self, client: &Client, id: ElementId) {
        if self.wlr_client_in_use(client) {
            self.virtual_input
                .queue
                .push(crate::virtual_input::VirtualInput::JumpToWindow(id));
        } else if let Ok(effects) = self.core.activation_request(id, false) {
            self.apply(&effects);
        }
    }

    fn wlr_toplevel_request(&mut self, id: ElementId, request: ToplevelRequest) {
        if let Some(t) = self.window(id).and_then(|w| w.toplevel()).cloned() {
            self.toplevel_request(&t, request);
        }
    }

    /// Number of times the wlr-toplevels window list was synced.
    pub fn wlr_toplevel_sync_count(&self) -> u64 {
        self.wlr_toplevels.sync_count
    }
}

/// The `state` array: each state a native-endian u32.
fn states_bytes(states: &[u32]) -> Vec<u8> {
    states.iter().flat_map(|s| s.to_ne_bytes()).collect()
}

impl GlobalDispatch<ZwlrForeignToplevelManagerV1, crate::trust::Gate> for WaylandState {
    fn can_view(client: Client, gate: &crate::trust::Gate) -> bool {
        gate.allows(&client)
    }
    fn bind(
        state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _global_data: &crate::trust::Gate,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let mut ids: Vec<ElementId> = state
            .core
            .mapped_in_slot_order()
            .into_iter()
            .filter(|id| state.wlr_toplevels.handles.contains_key(id))
            .collect();
        let mut extra: Vec<ElementId> = state
            .wlr_toplevels
            .handles
            .keys()
            .copied()
            .filter(|id| !ids.contains(id))
            .collect();
        extra.sort();
        ids.extend(extra);
        for id in ids {
            let now = state.wlr_toplevel_now(id);
            if let Some(h) = state.wlr_toplevel_announce(&manager, id, &now)
                && let Some((handles, _)) = state.wlr_toplevels.handles.get_mut(&id)
            {
                handles.push(h);
            }
        }
        state.wlr_toplevels.managers.push(manager);
        state.wlr_toplevels.dirty = true;
        state.sync_wlr_toplevels();
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for WaylandState {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            state.wlr_toplevels.managers.retain(|m| m != manager);
            manager.finished();
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        manager: &ZwlrForeignToplevelManagerV1,
        _data: &(),
    ) {
        state.wlr_toplevels.managers.retain(|m| m != manager);
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ElementId> for WaylandState {
    fn request(
        state: &mut Self,
        client: &Client,
        _handle: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        id: &ElementId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Request;
        let id = *id;
        // a handle outlives its window until the client destroys it: requests then do nothing
        if !state.foreign_toplevels.contains_key(&id) {
            return;
        }
        match request {
            Request::Activate { .. } => state.wlr_toplevel_activate(client, id),
            Request::Close => state.request_close(id),
            Request::SetMaximized => {
                let fx = state.core.client_maximize(id, true);
                state.apply(&fx);
            }
            Request::UnsetMaximized => {
                let fx = state.core.client_maximize(id, false);
                state.apply(&fx);
            }
            Request::SetFullscreen { output } => {
                let output = output.and_then(|o| state.output_id_from_wl(&o));
                state.wlr_toplevel_request(id, ToplevelRequest::SetFullscreen { output });
            }
            Request::UnsetFullscreen => {
                state.wlr_toplevel_request(id, ToplevelRequest::UnsetFullscreen)
            }
            // a taskbar's minimize, as the app's own button (the focused window only)
            Request::SetMinimized => {
                let fx = state.core.client_minimize(id);
                state.apply(&fx);
            }
            // from a bar the user is using, as activate (B8): any other client only asks
            Request::UnsetMinimized => {
                let validated = state.wlr_client_in_use(client);
                if let Ok(fx) = state.core.activation_request(id, validated) {
                    state.apply(&fx);
                }
            }
            // set_rectangle is a hint for minimize animations
            _ => {}
        }
        state.wlr_toplevels.dirty = true;
        state.sync_wlr_toplevels();
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        handle: &ZwlrForeignToplevelHandleV1,
        id: &ElementId,
    ) {
        if let Some((handles, _)) = state.wlr_toplevels.handles.get_mut(id) {
            handles.retain(|h| h != handle);
        }
    }
}
