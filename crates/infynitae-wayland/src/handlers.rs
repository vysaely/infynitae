//! Smithay handler implementations: protocol events become Core calls, Core's effects become
//! protocol actions. Handlers never decide placement, order or camera state.

use crate::log_line;
use infynitae_core::protocol::ToplevelRequest;
use smithay::backend::renderer::utils::{RendererSurfaceStateUserData, on_commit_buffer_handler};
use smithay::desktop::{
    PopupKeyboardGrab, PopupKind, PopupManager, PopupUngrabStrategy, Window,
    find_popup_root_surface,
};
use smithay::input::Seat;
use smithay::input::{SeatHandler, SeatState};
use smithay::reexports::wayland_protocols::wp::pointer_constraints::zv1::server::zwp_pointer_constraints_v1::Lifetime;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::{Client, WEnum};
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::{wl_buffer, wl_seat, wl_surface::WlSurface};
use smithay::utils::{SERIAL_COUNTER, Serial};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, add_destruction_hook, get_parent,
    is_sync_subsurface, with_states,
};
use smithay::wayland::dmabuf::{DmabufHandler, DmabufState};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::pointer_constraints::{PointerConstraintsHandler, with_pointer_constraint};
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::selection::data_device::{
    ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
    set_data_device_focus,
};
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
    XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use smithay::{
    delegate_compositor, delegate_data_device, delegate_dmabuf, delegate_fractional_scale,
    delegate_output, delegate_pointer_constraints, delegate_presentation,
    delegate_primary_selection, delegate_relative_pointer, delegate_seat, delegate_shm,
    delegate_viewporter, delegate_xdg_activation, delegate_xdg_decoration, delegate_xdg_shell,
};

use crate::{ClientState, ElementHandle, WaylandState, convert, snapshot};

impl WaylandState {
    /// Hands a client's xdg_toplevel request to Core and applies what Core decided. A request on
    /// a toplevel that is not an element is dropped.
    pub(crate) fn toplevel_request(&mut self, surface: &ToplevelSurface, request: ToplevelRequest) {
        let Some(i) = self.element_index_by_root(surface.wl_surface()) else {
            return;
        };
        if let Ok((_, effects)) = self.core.toplevel_request(self.elements[i].id, request) {
            self.apply(&effects);
        }
    }

    pub(crate) fn element_index_by_root(&self, root: &WlSurface) -> Option<usize> {
        self.elements
            .iter()
            .position(|e| e.window.toplevel().is_some_and(|t| t.wl_surface() == root))
    }

    /// The toplevel root surface of any surface in an element's trees.
    pub(crate) fn toplevel_root(&self, surface: &WlSurface) -> Option<WlSurface> {
        let mut root = surface.clone();
        while let Some(p) = get_parent(&root) {
            root = p;
        }
        match self.popups.find_popup(&root) {
            Some(popup) => find_popup_root_surface(&popup).ok(),
            None => Some(root),
        }
    }

    /// A surface that joins an element's tree after the hint was last sent — a new subsurface
    /// or a new popup — is told the element's current hint, with the subsurfaces already below
    /// it. Later changes reach it with the rest of the tree (`Effect::PreferredScale`). The
    /// value is Core's (OBJ-16); only the routing is decided here.
    pub(crate) fn send_current_preferred_scale(&self, surface: &WlSurface) {
        let root = self.toplevel_root(surface);
        let hint = match root.as_ref().and_then(|r| self.layer_index_by_root(r)) {
            Some(i) => self.core.layer_preferred_scale(self.layers[i].id),
            None => root
                .and_then(|root| self.element_index_by_root(&root))
                .and_then(|i| self.core.preferred_scale_of(self.elements[i].id)),
        };
        if let Some(hint) = hint {
            let (scale_120, integer_scale) = self.routed_scale_hint(surface, hint);
            convert::send_preferred_scale_to_tree(surface, scale_120, integer_scale);
        }
    }

    /// The scale hint as `surface`'s client is told it. xwayland-satellite resizes an X11
    /// window by the hint (X11 apps cannot draw at another scale), so a zoom would shrink Steam
    /// as you zoom in and grow it as you zoom out: its windows are told the screens' own scale,
    /// whatever the zoom. Every other client gets Core's hint (OBJ-16) as it is.
    pub(crate) fn routed_scale_hint(&self, surface: &WlSurface, hint: (u32, u32)) -> (u32, u32) {
        use smithay::reexports::wayland_server::Resource;
        let x11 = surface.client().is_some_and(|c| {
            if let Some(data) = c.get_data::<ClientState>() {
                *data.x11.get_or_init(|| {
                    c.get_credentials(&self.dh)
                        .ok()
                        .is_some_and(|cred| crate::ownership::is_xwayland_satellite(cred.pid))
                })
            } else {
                c.get_credentials(&self.dh)
                    .ok()
                    .is_some_and(|cred| crate::ownership::is_xwayland_satellite(cred.pid))
            }
        });
        if !x11 {
            return hint;
        }
        let screens = self
            .core
            .outputs()
            .iter()
            .map(|o| o.scale)
            .fold(1.0, f64::max);
        (
            infynitae_core::scale::preferred_scale_120(screens),
            (screens - 1e-9).ceil().max(1.0) as u32,
        )
    }

    /// Input consequence of a popup's death (A1, INV-INPUT-8/10). The popup lifetime is owned by
    /// the client (Smithay's chain is its record); ActiveElementFocus by Core; this keeps the
    /// Smithay keyboard route consistent with both, explicitly — never through Smithay's lazy
    /// refocus inside key delivery, which announces the key being pressed in `enter` and then
    /// sends it again (`pressed` for a key already logically down).
    /// - A grabbing popup is still live: keyboard focus moves to the topmost live one now.
    /// - None is live (the chain ended), exactly once: release the popup keyboard grab and the
    ///   popup pointer grab by their install serials (INV-INPUT-10 steps 2-3; step 1 is moot, the
    ///   popups are dead), then route the keyboard to Core's ActiveElementFocus root, or to
    ///   nothing when Core is unfocused (step 4).
    fn reconcile_popup_chain(&mut self) {
        let Some(g) = self.popup_grab.clone() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        let kb = self.keyboard_handle();
        if !g.has_ended() {
            let top = g.current_grab();
            if top.is_some() && kb.current_focus() != top && !self.is_locked() {
                kb.set_focus(self, top, serial);
            }
            return;
        }
        self.popup_grab = None;
        if let Some(ks) = self.popup_keyboard_grab_serial
            && kb.has_grab(ks)
        {
            self.keyboard_unset_grab();
        }
        self.popup_keyboard_grab_serial = None;
        if let Some(ps) = self.popup_pointer_grab_serial
            && self.pointer_has_grab(ps)
        {
            self.pointer_unset_grab(serial, 0);
        }
        self.popup_pointer_grab_serial = None;
        // a layer surface holding the keyboard (L5) has it before the focused window
        let target = match self.core.focus().layer() {
            Some(layer) => self.layer_surface(layer),
            None => self
                .core
                .focus()
                .target()
                .and_then(|id| self.window_surface(id)),
        };
        if !self.is_locked() {
            kb.set_focus(self, target, serial);
        }
    }

    fn restore_preempted_constraint(&mut self) {
        let target = self
            .core
            .focus()
            .target()
            .and_then(|id| self.window_surface(id));
        if let Some(target) = &target {
            let target_key = self.registry.key(target);
            if self
                .core
                .constraint()
                .is_some_and(|c| Some(c.surface) == target_key)
            {
                let ptr = self.pointer_handle();
                with_pointer_constraint(target, &ptr, |c| {
                    if let Some(c) = c
                        && !c.is_active()
                    {
                        c.activate();
                    }
                });
            }
        }
    }

    /// The element's ROOT surface committed: re-extracts the snapshot and drives M1 (map, unmap,
    /// initial configure). Only `commit` of the root surface itself may call this.
    fn element_root_committed(&mut self, index: usize) {
        let ElementHandle { id, window } = &self.elements[index];
        let (id, window) = (*id, window.clone());
        window.on_commit();
        let Some(tree) = snapshot::extract(&window, &mut self.registry) else {
            return;
        };
        let was_unmapped = tree.root().is_none() || tree.root().is_some_and(|r| !r.mapped);
        if was_unmapped && let Some(toplevel) = window.toplevel() {
            let root_surface = toplevel.wl_surface();
            let popups: Vec<_> = PopupManager::popups_for_surface(root_surface)
                .map(|(p, _)| p)
                .collect();
            for p in popups {
                let _ = PopupManager::dismiss_popup(root_surface, &p);
            }
        }
        // A refused snapshot or transition changes nothing in Core; the protocol side (for
        // example `ensure_configured` below) reports client errors itself.
        // The state this commit applies is the last one the client acknowledged: Smithay's
        // post-commit hook has made it current before this handler runs (P9b).
        let acked_fullscreen = window.toplevel().is_some_and(|t| {
            t.current_state()
                .states
                .contains(xdg_toplevel::State::Fullscreen)
        });
        // xdg_toplevel.set_parent: a dialog or child window opens over its parent
        let parent = window
            .toplevel()
            .and_then(|t| t.parent())
            .and_then(|p| self.element_index_by_root(&p))
            .map(|i| self.elements[i].id);
        self.core.set_toplevel_parent(id, parent);
        let mapped = tree.root().is_some_and(|r| r.mapped);
        // listed while mapped: not yet, so this commit maps it
        let opens = mapped && !self.foreign_toplevels.contains_key(&id);
        let drawn = tree.geometry.size;
        let _ = self.with_effects(|core, fx| {
            core.toplevel_committed_acked_into(id, tree, acked_fullscreen, fx)
        });
        // the size this frame answers: a window that drew another size than the one it is held
        // to, under a configure that asked for it, has chosen its own (INV-PROTO-1)
        if mapped {
            let acked = window
                .toplevel()
                .and_then(|t| t.current_state().size)
                .map(|s| infynitae_core::geom::LocalSize { w: s.w, h: s.h });
            self.core.toplevel_size_drawn(id, acked, drawn);
        }
        if let Some(toplevel) = window.toplevel() {
            // an acked fullscreen or unfullscreen changes the states the edge reads: told now, not at
            // the next unrelated change (AUDIT_LAYERS finding 3)
            let acked_maximized = toplevel
                .current_state()
                .states
                .contains(xdg_toplevel::State::Maximized);
            self.sync_wlr_toplevel_on_commit(id, acked_fullscreen, acked_maximized);
        }
        self.list_toplevel(id, mapped);
        let maximize_on_map = opens && self.core.take_maximize_on_map(id);
        if opens && !acked_fullscreen {
            self.fit_opening_window(id, &window);
            if !maximize_on_map && let Some(sz) = self.remembered_app_size(id) {
                let geom = window.geometry().size;
                if (geom.w, geom.h) != sz {
                    self.core.toplevel_size_offered(
                        id,
                        infynitae_core::geom::LocalSize { w: sz.0, h: sz.1 },
                    );
                    self.configure_toplevel(id, Some(sz));
                    let _ = self.with_effects(|core, fx| core.place_opening_at_size(id, sz, fx));
                }
            }
        }
        // it asked to be maximized before it was shown: it fills the screen now
        if maximize_on_map {
            let fx = self.core.maximize_opened(id);
            self.apply(&fx);
        }
    }

    /// A window that opens larger than its room (`window_room`, the `configure_bounds` it was
    /// told) is offered that room, once. Chromium and Electron ignore the bounds and reopen at the
    /// size they saved, which outgrows the screen (Discord at 1944x1124 on 1920x1080, a little
    /// more at each start); an X11 window asks for its own size through xwayland-satellite,
    /// which binds no bounds at all (xterm -geometry 400x150: 2404x1954). A size the compositor
    /// chose itself is left as it is, and so is a window exactly as large as a screen: a game
    /// that fills it would no longer fill it at the room's size.
    fn fit_opening_window(&mut self, id: infynitae_core::stage::ElementId, window: &Window) {
        let Some(toplevel) = window.toplevel() else {
            return;
        };
        let chosen = toplevel
            .current_state()
            .size
            .is_some_and(|s| s.w > 0 && s.h > 0);
        let Some((room_w, room_h)) = self.window_room() else {
            return;
        };
        let size = window.geometry().size;
        if chosen || (size.w <= room_w && size.h <= room_h) || self.core.fills_a_screen(id) {
            return;
        }
        let fitted = (size.w.min(room_w), size.h.min(room_h));
        self.configure_toplevel(id, Some(fitted));
        let _ = self.with_effects(|core, fx| core.place_opening_at_size(id, fitted, fx));
    }

    /// The window an `ext_foreign_toplevel_handle_v1` stands for, while it is listed.
    pub(crate) fn listed_toplevel(
        &self,
        handle: &smithay::reexports::wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
    ) -> Option<infynitae_core::stage::ElementId> {
        let h =
            smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle::from_resource(handle)?;
        let identifier = h.identifier();
        self.foreign_toplevels
            .iter()
            .find(|(_, t)| t.identifier() == identifier)
            .map(|(id, _)| *id)
    }

    /// Lists the element in `ext_foreign_toplevel_list_v1` while it is mapped, and closes its
    /// handle when it unmaps.
    fn list_toplevel(&mut self, id: infynitae_core::stage::ElementId, mapped: bool) {
        if mapped == self.foreign_toplevels.contains_key(&id) {
            return;
        }
        if mapped {
            let (title, app_id) = self.toplevel_title_app_id(id);
            let handle = self
                .foreign_toplevel_list
                .new_toplevel::<Self>(title, app_id);
            self.foreign_toplevels.insert(id, handle);
        } else if let Some(handle) = self.foreign_toplevels.remove(&id) {
            self.foreign_toplevel_list.remove_toplevel(&handle);
        }
        self.wlr_toplevels.dirty = true;
        self.sync_wlr_toplevels();
    }

    /// The title and app id of the element's toplevel, empty when unset.
    pub(crate) fn toplevel_title_app_id(
        &self,
        id: infynitae_core::stage::ElementId,
    ) -> (String, String) {
        let Some(surface) = self.window_surface(id) else {
            return Default::default();
        };
        with_states(&surface, |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .map(|d| {
                    let d = crate::lock_unpoisoned(d);
                    (
                        d.title.clone().unwrap_or_default(),
                        d.app_id.clone().unwrap_or_default(),
                    )
                })
                .unwrap_or_default()
        })
    }

    /// The element's surface tree changed without a commit of its root (a child surface
    /// committed, or a popup died): re-extracts the snapshot for hit-testing and rendering only.
    /// Never a lifecycle transition, never a configure (B1).
    fn element_tree_changed(&mut self, index: usize) {
        let ElementHandle { id, window } = &self.elements[index];
        let (id, window) = (*id, window.clone());
        window.on_commit();
        let Some(tree) = snapshot::extract(&window, &mut self.registry) else {
            return;
        };
        if let Ok(effects) = self.core.toplevel_tree_changed(id, tree) {
            self.apply(&effects);
        }
    }

    /// M3: popup position = `get_unconstrained_geometry(target)` against the anchor output's
    /// viewport (R8) — for a popup of a layer surface, against its whole output — or the
    /// positioner's own geometry when Core has no target.
    pub(crate) fn place_popup(
        &self,
        surface: &PopupSurface,
        positioner: PositionerState,
        serial: Option<Serial>,
    ) {
        let causing_output = serial
            .and_then(|s| self.serial_output(s))
            .or_else(|| self.core.pointer_output());
        // The positioner works in its parent's window geometry. For a popup of a popup (OB-1)
        // Core's target, which is relative to the toplevel, is moved by the positions of the
        // popups in between, each relative to its own parent.
        let mut parent = surface.get_parent_surface();
        let mut offset = (0, 0);
        while let Some(PopupKind::Xdg(p)) = parent.as_ref().and_then(|s| self.popups.find_popup(s))
        {
            let loc = p.with_pending_state(|s| (s.geometry.loc.x, s.geometry.loc.y));
            offset = (offset.0 + loc.0, offset.1 + loc.1);
            parent = p.get_parent_surface();
        }
        let target = match parent.as_ref().and_then(|r| self.layer_index_by_root(r)) {
            Some(i) => self.core.layer_popup_constraint_target(self.layers[i].id),
            None => parent
                .and_then(|root| self.element_index_by_root(&root))
                .and_then(|i| {
                    self.core
                        .popup_constraint_target(self.elements[i].id, causing_output)
                }),
        }
        .map(|mut t| {
            t.loc.x -= offset.0;
            t.loc.y -= offset.1;
            t
        });
        let geometry = match target {
            Some(t) => positioner.get_unconstrained_geometry(convert::parent_geometry_rect(t)),
            None => positioner.get_geometry(),
        };
        surface.with_pending_state(|s| {
            s.geometry = geometry;
            s.positioner = positioner;
        });
    }
}

impl CompositorHandler for WaylandState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("clients are inserted with ClientState")
            .compositor
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        // xwayland-satellite's connection, for XWAYLAND_KEYS (asked once per client)
        use smithay::reexports::wayland_server::Resource;
        if let Some(client) = surface.client()
            && let Some(data) = client.get_data::<crate::ClientState>()
            && *data.x11.get_or_init(|| {
                client
                    .get_credentials(&self.dh)
                    .is_ok_and(|c| crate::ownership::is_xwayland_satellite(c.pid))
            })
        {
            self.note_x11_client(&client);
        }
        smithay::wayland::compositor::add_pre_commit_hook::<Self, _>(surface, wait_for_frame);
        smithay::wayland::compositor::add_pre_commit_hook::<Self, _>(
            surface,
            crate::commit_timing::hold_timed_commit,
        );
        add_destruction_hook(surface, |state: &mut Self, s| {
            if let Some(key) = state.registry.key(s) {
                let fx = state.core.destroy_pointer_constraint(key);
                state.apply(&fx);
            }
            state.registry.remove(s);
            state.tearing_surface_destroyed(s);
        });
    }

    fn new_subsurface(&mut self, surface: &WlSurface, _parent: &WlSurface) {
        self.send_current_preferred_scale(surface);
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        if let Some(icon) = self.drag_icon.as_mut().filter(|i| &i.surface == surface) {
            let delta = with_states(surface, |states| {
                states
                    .cached_state
                    .get::<smithay::wayland::compositor::SurfaceAttributes>()
                    .current()
                    .buffer_delta
                    .take()
            });
            if let Some(d) = delta {
                icon.offset = (icon.offset.0 + d.x, icon.offset.1 + d.y);
            }
        }
        self.popups.commit(surface);
        self.tearing_commit(surface);

        let has_buffer = with_states(surface, |states| {
            states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .is_some_and(|d| {
                    d.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .buffer()
                        .is_some()
                })
        });
        self.new_buffer |= has_buffer;
        // W-SM-6 / OB-18: a buffer on a popup that has not acknowledged a configure is a protocol
        // error, and that includes a buffer in its very first commit, before any configure was
        // sent. Checked first, so that an offending initial commit is not answered with a
        // configure as if it were a valid one. M3: a valid initial commit gets its configure.
        if let Some(PopupKind::Xdg(p)) = self.popups.find_popup(surface) {
            if has_buffer && !p.ensure_configured() {
                return;
            }
            if !p.is_initial_configure_sent() {
                let _ = p.send_configure();
            }
        }
        // W-SM-6: a buffer on a toplevel that has not acked a configure is a protocol error
        let root_elem = self.element_index_by_root(surface);
        if let Some(t) = root_elem.and_then(|i| self.elements[i].window.toplevel())
            && has_buffer
            && !t.ensure_configured()
        {
            return;
        }
        // Only the root surface's own commit drives M1; fast-path normal toplevel root commits
        // without scanning subsurfaces, layers, or `self.elements` a second time.
        if let Some(i) = root_elem {
            self.element_root_committed(i);
            return;
        }
        // a synchronised subsurface's state applies with its parent's commit
        if is_sync_subsurface(surface) {
            return;
        }
        // a layer surface (L1), or a surface of its tree
        if let Some(i) = self.layer_index_by_root(surface).or_else(|| {
            self.toplevel_root(surface)
                .and_then(|root| self.layer_index_by_root(&root))
        }) {
            self.layer_committed(i);
            return;
        }
        // A child commit (popup, desynchronised subsurface) only changes the element's surface tree.
        if let Some(i) = self
            .toplevel_root(surface)
            .and_then(|root| self.element_index_by_root(&root))
        {
            self.element_tree_changed(i);
        }
    }
}

impl BufferHandler for WaylandState {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

/// A client's frame the GPU may still be drawing, and the flag that releases its commit.
#[derive(Debug)]
pub struct FrameWait {
    done: FrameDone,
    ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
    client: smithay::reexports::wayland_server::Client,
}

/// What says that the GPU finished a client's frame.
#[derive(Debug)]
pub enum FrameDone {
    /// The fences in the buffer itself (implicit sync).
    Buffer(smithay::backend::allocator::dmabuf::Dmabuf),
    /// The acquire point the client gave with the frame (explicit sync, `syncobj`).
    Acquire(smithay::wayland::drm_syncobj::DrmSyncPoint),
}

impl FrameWait {
    /// What to watch, the flag to set when it is finished, and whose it is.
    pub fn into_parts(
        self,
    ) -> (
        FrameDone,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        smithay::reexports::wayland_server::Client,
    ) {
        (self.done, self.ready, self.client)
    }
}

/// Holds a commit back until the flag is set.
struct FrameBlocker(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl smithay::wayland::compositor::Blocker for FrameBlocker {
    fn state(&self) -> smithay::wayland::compositor::BlockerState {
        use smithay::wayland::compositor::BlockerState;
        if self.0.load(std::sync::atomic::Ordering::Acquire) {
            BlockerState::Released
        } else {
            BlockerState::Pending
        }
    }
}

/// A client hands over a frame as it submits it, while the GPU may still be drawing it (owner,
/// Per-client and total caps on in-flight explicit-sync / dmabuf `FrameWait` blockers so a
/// broken client committing unsignaled fences cannot accumulate unbounded calloop sources or FDs.
pub(crate) const MAX_FRAME_WAITS_PER_CLIENT: usize = 32;
pub(crate) const MAX_FRAME_WAITS_TOTAL: usize = 256;

pub(crate) struct FrameWaitBudget<K> {
    per_client: std::collections::HashMap<K, usize>,
    total: usize,
}

impl<K> Default for FrameWaitBudget<K> {
    fn default() -> Self {
        Self {
            per_client: std::collections::HashMap::new(),
            total: 0,
        }
    }
}

impl<K: Eq + std::hash::Hash> FrameWaitBudget<K> {
    pub(crate) fn try_reserve(&mut self, client: K) -> bool {
        if self.total >= MAX_FRAME_WAITS_TOTAL {
            return false;
        }
        let count = self.per_client.entry(client).or_insert(0);
        if *count >= MAX_FRAME_WAITS_PER_CLIENT {
            return false;
        }
        *count += 1;
        self.total += 1;
        true
    }

    pub(crate) fn release(&mut self, client: &K) {
        if let Some(count) = self.per_client.get_mut(client) {
            if *count <= 1 {
                self.per_client.remove(client);
            } else {
                *count -= 1;
            }
            self.total = self.total.saturating_sub(1);
        }
    }
}

/// 2026-11-01: games lost frames at full FPS). Drawing with it would stall on the GPU and miss the
/// refresh, so the commit waits for it and the window shows its previous frame meanwhile. A frame
/// with an acquire point (explicit sync) waits for that point: its buffer may carry no fence.
fn wait_for_frame(
    state: &mut WaylandState,
    _: &smithay::reexports::wayland_server::DisplayHandle,
    surface: &WlSurface,
) {
    use smithay::reexports::wayland_server::Resource;
    use smithay::wayland::compositor::{BufferAssignment, SurfaceAttributes};
    use smithay::wayland::drm_syncobj::DrmSyncobjCachedState;
    if state.frame_waits.is_none() {
        return;
    }
    let done = with_states(surface, |states| {
        let mut attributes = states.cached_state.get::<SurfaceAttributes>();
        let dmabuf = match attributes.pending().buffer.as_ref() {
            Some(BufferAssignment::NewBuffer(buffer)) => {
                smithay::wayland::dmabuf::get_dmabuf(buffer).ok().cloned()
            }
            _ => None,
        }?;
        let point = states
            .cached_state
            .has::<DrmSyncobjCachedState>()
            .then(|| {
                states
                    .cached_state
                    .get::<DrmSyncobjCachedState>()
                    .pending()
                    .acquire_point
                    .clone()
            })
            .flatten();
        Some(match point {
            Some(point) => FrameDone::Acquire(point),
            None => FrameDone::Buffer(dmabuf),
        })
    });
    let (Some(done), Some(client)) = (done, surface.client()) else {
        return;
    };
    if !state.frame_wait_budget.try_reserve(client.id()) {
        return;
    }
    let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    smithay::wayland::compositor::add_blocker(surface, FrameBlocker(ready.clone()));
    if let Some(waits) = state.frame_waits.as_mut() {
        waits.push(FrameWait {
            done,
            ready,
            client,
        });
    }
}

impl DmabufHandler for WaylandState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf
    }

    fn dmabuf_imported(
        &mut self,
        _global: &smithay::wayland::dmabuf::DmabufGlobal,
        dmabuf: smithay::backend::allocator::dmabuf::Dmabuf,
        notifier: smithay::wayland::dmabuf::ImportNotifier,
    ) {
        if let Some(mark) = &self.dmabuf_mark {
            mark(&dmabuf);
        }
        let _ = notifier.successful::<WaylandState>();
    }
}

delegate_dmabuf!(WaylandState);

impl ShmHandler for WaylandState {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

impl WaylandState {
    /// Super+Shift+Delete: the window's client is ended — its process pinned, its connection cut,
    /// then SIGKILL (`ownership::pin_client_process`, `kill_pinned`). An X11 window (whose client is
    /// xwayland-satellite, shared by every X11 window) is asked to close instead.
    pub(crate) fn force_close(&mut self, element: infynitae_core::stage::ElementId) {
        use smithay::reexports::wayland_server::Resource;
        use smithay::reexports::wayland_server::backend::DisconnectReason;
        let Some(toplevel) = self.window(element).and_then(|w| w.toplevel()).cloned() else {
            return;
        };
        let Some(client) = toplevel.wl_surface().client() else {
            return;
        };
        let creds = client.get_credentials(&self.dh).ok();
        if creds.is_some_and(|c| crate::ownership::is_xwayland_satellite(c.pid)) {
            // every X11 window comes through the satellite's one connection: the app's own
            // process is found from its X11 window (launch.sh force-close-x11, which says so when
            // none is found), and the window is asked to close in case none matches
            toplevel.send_close();
            let meta = self.core.stage().meta(element);
            let app_id = meta.and_then(|m| m.app_id.clone()).unwrap_or_default();
            let title = meta.and_then(|m| m.title.clone()).unwrap_or_default();
            self.spawn_action_args("force-close-x11", &[&app_id, &title]);
            return;
        }
        // pinned while connected, then disconnected (nothing more is read from it), then killed
        let pinned = creds.and_then(|c| crate::ownership::pin_client_process(c.pid, c.uid));
        self.dh
            .backend_handle()
            .kill_client(client.id(), DisconnectReason::ConnectionClosed);
        if let Some(fd) = pinned {
            crate::ownership::kill_pinned(&fd);
        }
    }

    /// `xdg_toplevel.set_title` / `set_app_id`: Core keeps both as the shell's display
    /// metadata. Both are read from the toplevel's role state, which Smithay has just updated.
    fn toplevel_metadata_changed(&mut self, surface: &ToplevelSurface) {
        let Some(id) = self
            .elements
            .iter()
            .find(|e| e.window.toplevel() == Some(surface))
            .map(|e| e.id)
        else {
            return;
        };
        let (title, app_id) = with_states(surface.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .map(|d| {
                    let d = crate::lock_unpoisoned(d);
                    (d.title.clone(), d.app_id.clone())
                })
                .unwrap_or_default()
        });
        // a window that turned out to be a notification moves to its corner
        if let Ok(fx) = self
            .core
            .toplevel_metadata(id, title.as_deref(), app_id.as_deref())
        {
            self.apply(&fx);
        }
        if let Some(handle) = self.foreign_toplevels.get(&id) {
            handle.send_title(title.as_deref().unwrap_or_default());
            handle.send_app_id(app_id.as_deref().unwrap_or_default());
            handle.send_done();
        }
        self.wlr_toplevels.dirty = true;
        self.sync_wlr_toplevels();
    }
}

impl XdgShellHandler for WaylandState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell
    }

    fn client_pong(&mut self, client: smithay::wayland::shell::xdg::ShellClient) {
        self.not_responding.answered(&client);
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let id = self.core.toplevel_created();
        self.elements.push(ElementHandle {
            id,
            window: Window::new_wayland_window(surface),
        });
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        self.toplevel_metadata_changed(&surface);
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.toplevel_metadata_changed(&surface);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let root_surface = surface.wl_surface();
        let popups: Vec<_> = PopupManager::popups_for_surface(root_surface)
            .map(|(p, _)| p)
            .collect();
        for p in popups {
            let _ = PopupManager::dismiss_popup(root_surface, &p);
        }
        let gone: Vec<_> = self
            .elements
            .iter()
            .filter(|e| e.window.toplevel() == Some(&surface))
            .map(|e| e.id)
            .collect();
        for &id in &gone {
            self.record_app_size(id);
            self.note_focused_closing(id);
        }
        self.elements
            .retain(|e| e.window.toplevel() != Some(&surface));
        for id in gone {
            self.border_state.remove(&id);
            self.list_toplevel(id, false);
            let effects = self.core.toplevel_destroyed(id);
            self.apply(&effects);
        }
    }

    // M2 (INV-PROTO-1, INV-PRES-1): every xdg_toplevel request is Core's to decide. Each handler
    // below overrides Smithay's default, two of which answer by themselves (W-SM-13: the default
    // maximize and fullscreen handlers send a configure, even before the initial one).

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(i) = self.element_index_by_root(surface.wl_surface()) {
            let fx = self.core.client_maximize(self.elements[i].id, true);
            self.apply(&fx);
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        if let Some(i) = self.element_index_by_root(surface.wl_surface()) {
            let fx = self.core.client_maximize(self.elements[i].id, false);
            self.apply(&fx);
        }
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        // the output the client named, if it is one of Core's; which output is used is Core's
        // choice (C5.2)
        let output = output.and_then(|o| self.output_id_of(&o));
        self.toplevel_request(&surface, ToplevelRequest::SetFullscreen { output });
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.toplevel_request(&surface, ToplevelRequest::UnsetFullscreen);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(i) = self.element_index_by_root(surface.wl_surface()) {
            let fx = self.core.client_minimize(self.elements[i].id);
            self.apply(&fx);
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, _seat: wl_seat::WlSeat, _serial: Serial) {
        if let Some(i) = self.element_index_by_root(surface.wl_surface()) {
            self.core.client_drag(self.elements[i].id, None);
        }
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        _serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        use xdg_toplevel::ResizeEdge as E;
        let on = |list: &[E]| list.contains(&edges);
        let edges = infynitae_core::input::interaction::ResizeEdges {
            left: on(&[E::Left, E::TopLeft, E::BottomLeft]),
            right: on(&[E::Right, E::TopRight, E::BottomRight]),
            top: on(&[E::Top, E::TopLeft, E::TopRight]),
            bottom: on(&[E::Bottom, E::BottomLeft, E::BottomRight]),
        };
        if let Some(i) = self.element_index_by_root(surface.wl_surface()) {
            self.core.client_drag(self.elements[i].id, Some(edges));
        }
    }

    fn show_window_menu(
        &mut self,
        surface: ToplevelSurface,
        _seat: wl_seat::WlSeat,
        serial: Serial,
        location: convert::WindowMenuLocation,
    ) {
        self.toplevel_request(&surface, ToplevelRequest::ShowWindowMenu);
        let Some(i) = self.element_index_by_root(surface.wl_surface()) else {
            return;
        };
        let id = self.elements[i].id;
        self.core
            .show_window_menu(id, convert::local_point(location));
        if self.core.window_menu().is_none() {
            return;
        }
        // One right-click often asks for both the window menu and the app's own menu (Firefox's
        // tab bar, owner 2026-11-24): the app's grab would keep every click and hover from the
        // window menu. The window menu wins for that press: a grab already made with it ends,
        // and one asked after it is refused.
        use smithay::reexports::wayland_server::Resource;
        let client = surface.wl_surface().client().map(|c| c.id());
        self.window_menu_press = client.map(|c| (c, serial));
        if self
            .popup_grab
            .as_ref()
            .is_some_and(|g| !g.has_ended() && g.serial() == serial)
        {
            let fx = self.core.end_popup_grab_for_window_menu(id);
            self.apply(&fx);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        self.popups_created += 1;
        snapshot::set_popup_created(surface.wl_surface(), self.popups_created);
        self.place_popup(&surface, positioner, None);
        let wl_surface = surface.wl_surface().clone();
        let _ = self.popups.track_popup(PopupKind::Xdg(surface));
        // before the popup's initial configure, which waits for its initial commit
        self.send_current_preferred_scale(&wl_surface);
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        self.place_popup(&surface, positioner, None);
        surface.send_repositioned(token);
    }

    /// Popup grabs (M3, INV-INPUT-10).
    /// Precondition W-SM-7: root surface must exist and be an element or layer-surface root, else
    /// grab_popup asserts.
    /// Focus precondition: an element root must match the element with ActiveElementFocus; a
    /// layer-surface root (a panel's menu) must be what the user is using — the pointer is on its
    /// tree or it holds the keyboard.
    fn grab(&mut self, surface: PopupSurface, _seat: wl_seat::WlSeat, serial: Serial) {
        if self.is_locked() {
            // no grab may route keys past the lock surface
            surface.send_popup_done();
            return;
        }
        use smithay::reexports::wayland_server::Resource;
        let client = surface.wl_surface().client().map(|c| c.id());
        if client.is_some_and(|c| self.window_menu_press == Some((c, serial))) {
            // the window menu opened for this press (`show_window_menu`)
            surface.send_popup_done();
            return;
        }
        let kind = PopupKind::Xdg(surface.clone());
        let Ok(root) = find_popup_root_surface(&kind) else {
            surface.send_popup_done();
            return;
        };
        let allowed = match self.layer_index_by_root(&root) {
            Some(i) => self.layer_in_use(self.layers[i].id, &root),
            None => self
                .element_index_by_root(&root)
                .is_some_and(|i| self.core.focus().target() == Some(self.elements[i].id)),
        };
        if !allowed {
            surface.send_popup_done();
            return;
        }
        let seat = self.seat.clone();
        if let Ok(mut grab) = self.popups.grab_popup(root, kind, &seat, serial) {
            let Some(kb) = seat.get_keyboard() else {
                grab.ungrab(PopupUngrabStrategy::All);
                surface.send_popup_done();
                return;
            };
            if kb.is_grabbed()
                && !(kb.has_grab(serial) || kb.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                surface.send_popup_done();
                return;
            }
            let pos = surface.with_pending_state(|s| s.positioner);
            self.place_popup(&surface, pos, Some(serial));
            if surface.is_initial_configure_sent() {
                let _ = surface.send_configure();
            }
            kb.set_focus(self, grab.current_grab(), serial);
            self.set_keyboard_grab(&kb, PopupKeyboardGrab::new(&grab), serial);
            let nested = grab.previous_serial().is_some();
            let ptr_grabbed = self.is_pointer_grabbed();
            if nested && self.nested_grab_keep_pointer && ptr_grabbed {
                // W-SM-14: Keep existing pointer grab for nested popup
            } else if !(ptr_grabbed
                && !(self.pointer_has_grab(serial)
                    || self.pointer_has_grab(grab.previous_serial().unwrap_or(serial))))
            {
                self.set_popup_pointer_grab(&grab, serial);
                self.popup_pointer_grab_serial = Some(serial);
            }
            self.popup_grab = Some(grab);
        }
    }

    /// A popup's lifetime ended (client `xdg_popup.destroy`; Smithay has already marked it dead).
    /// Three separate consequences, none of which is a commit of the parent (B1):
    /// 1. lifetime: Smithay's grab chain forgets the dead popup (`cleanup`);
    /// 2. input: the popup grab chain is reconciled (A1, `reconcile_popup_chain`);
    /// 3. scene: the element's surface tree changes, so the dead surface stops being hit-testable
    ///    (R2-01) — through the tree-change path, never the root-commit (M1) path.
    fn popup_destroyed(&mut self, surface: PopupSurface) {
        let kind = PopupKind::Xdg(surface.clone());
        let root = find_popup_root_surface(&kind)
            .ok()
            .or_else(|| self.toplevel_root(surface.wl_surface()));
        self.popups.cleanup();
        self.reconcile_popup_chain();
        self.restore_preempted_constraint();
        if let Some(i) = root.as_ref().and_then(|r| self.layer_index_by_root(r)) {
            self.layer_committed(i);
            return;
        }
        match root.and_then(|root| self.element_index_by_root(&root)) {
            Some(i) => self.element_tree_changed(i),
            // the root could not be resolved (already gone): refresh every mapped tree; the
            // tree-change path cannot advance any element's lifecycle
            None => {
                for i in 0..self.elements.len() {
                    self.element_tree_changed(i);
                }
                for i in 0..self.layers.len() {
                    self.layer_committed(i);
                }
            }
        }
    }
}

impl SeatHandler for WaylandState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }

    /// A client set the cursor (`wl_pointer.set_cursor`), or Smithay reset it to the default
    /// when the pointer left its surfaces: kept for a backend that draws it (`cursor`).
    fn cursor_image(
        &mut self,
        _seat: &Seat<Self>,
        image: smithay::input::pointer::CursorImageStatus,
    ) {
        self.set_cursor_status(image);
    }

    /// The keyboard focus moved (it follows Core's ActiveElementFocus, INV-INPUT-8): only the
    /// focused client is offered the clipboard and the primary selection, and only it may set
    /// them (Smithay refuses `set_selection` from a client without keyboard focus). No focus, no
    /// offers: an unfocused client never sees the contents.
    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        use smithay::reexports::wayland_server::Resource;
        let client = focused.and_then(|surface| surface.client());
        set_data_device_focus(&self.dh, seat, client.clone());
        set_primary_focus(&self.dh, seat, client);
        self.update_shortcuts_inhibit(focused);
        self.update_tablet_pad_focus(focused);
    }
}

impl SelectionHandler for WaylandState {
    /// The compositor's own clipboard offer: its copy of what an app copied (`clipboard`).
    type SelectionUserData = crate::clipboard::Contents;

    /// A client set (or cleared) a selection: Smithay accepted it only from the client with the
    /// keyboard focus, so that client owns it.
    fn new_selection(
        &mut self,
        ty: smithay::wayland::selection::SelectionTarget,
        source: Option<smithay::wayland::selection::SelectionSource>,
        _seat: Seat<Self>,
    ) {
        use smithay::reexports::wayland_server::Resource;
        let slot = match ty {
            smithay::wayland::selection::SelectionTarget::Clipboard => 0,
            smithay::wayland::selection::SelectionTarget::Primary => 1,
        };
        let from_data_control = self.data_control_owner.is_some();
        let offered = source.as_ref().map(|s| s.mime_types());
        let (owner, source_obj) =
            if let Some((target, owner, source_obj)) = self.data_control_owner.take() {
                if target == ty {
                    (owner, source_obj)
                } else {
                    (None, None)
                }
            } else {
                let owner = source.and_then(|_| {
                    self.keyboard_handle()
                        .current_focus()
                        .and_then(|surface| surface.client())
                        .map(|client| client.id())
                });
                (owner, None)
            };
        self.selection_owners[slot] = owner;
        self.selection_sources[slot] = source_obj;
        if slot == 0 {
            // a window's copy is private when the window is; a clipboard tool's (wl-copy) has no
            // window, and only the password hint keeps it out
            let private = !from_data_control
                && self
                    .core
                    .focus()
                    .target()
                    .is_some_and(|e| self.is_element_private(e));
            self.clipboard_new_selection(offered, private);
        }
    }

    /// An app pastes the compositor's own clipboard offer.
    fn send_selection(
        &mut self,
        ty: smithay::wayland::selection::SelectionTarget,
        mime_type: String,
        fd: std::os::fd::OwnedFd,
        _seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        if ty == smithay::wayland::selection::SelectionTarget::Clipboard {
            self.clipboard_send(user_data, &mime_type, fd);
        }
    }
}

impl WaylandState {
    /// Clears a selection whose owner disconnected, telling the focused client (`selection` with
    /// no offer); the clipboard's copy is offered instead when the compositor keeps it
    /// (`clipboard`). Called after each client dispatch.
    pub fn clear_orphaned_selections(&mut self) {
        self.prune_disabled_outputs();
        self.clipboard_turn();
        let gone = |state: &Self, slot: usize| {
            if let Some(ref source_id) = state.selection_sources[slot]
                && state
                    .dh
                    .backend_handle()
                    .get_object_data_any(source_id.clone())
                    .is_err()
            {
                return true;
            }
            state.selection_owners[slot].as_ref().is_some_and(|id| {
                state
                    .dh
                    .backend_handle()
                    .get_client_data(id.clone())
                    .is_err()
            })
        };
        if gone(self, 0) {
            self.selection_owners[0] = None;
            self.selection_sources[0] = None;
            self.clipboard_orphaned();
        }
        if gone(self, 1) {
            self.selection_owners[1] = None;
            self.selection_sources[1] = None;
            smithay::wayland::selection::primary_selection::clear_primary_selection(
                &self.dh, &self.seat,
            );
        }
    }
}

impl DataDeviceHandler for WaylandState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device
    }
}

/// Drag-and-drop (owner, 2026-11-23: Discord's server list could not be reordered). Smithay accepts
/// `start_drag` only on the implicit grab of a press the client holds, so no app drags on its own;
/// during the drag each motion goes where Core routes it (the window under the pointer), as data
/// device events, and the release drops there.
impl ClientDndGrabHandler for WaylandState {
    fn started(
        &mut self,
        _source: Option<smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource>,
        icon: Option<WlSurface>,
        _seat: Seat<Self>,
    ) {
        self.drag_icon = icon.map(|surface| crate::pointer::DragIcon {
            surface,
            offset: (0, 0),
        });
        self.new_buffer = true;
    }

    fn dropped(&mut self, _target: Option<WlSurface>, _validated: bool, _seat: Seat<Self>) {
        self.drag_icon = None;
        self.new_buffer = true;
    }
}
impl ServerDndGrabHandler for WaylandState {}

impl PrimarySelectionHandler for WaylandState {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection
    }
}

impl smithay::wayland::selection::wlr_data_control::DataControlHandler for WaylandState {
    fn data_control_state(
        &self,
    ) -> &smithay::wayland::selection::wlr_data_control::DataControlState {
        &self.wlr_data_control
    }
}

impl smithay::wayland::selection::ext_data_control::DataControlHandler for WaylandState {
    fn data_control_state(
        &self,
    ) -> &smithay::wayland::selection::ext_data_control::DataControlState {
        &self.ext_data_control
    }
}

smithay::reexports::wayland_server::delegate_global_dispatch!(WaylandState: [
    smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1: smithay::wayland::selection::wlr_data_control::DataControlManagerGlobalData
] => smithay::wayland::selection::wlr_data_control::DataControlState);
/// A data-control device reads every clipboard and primary selection from then on, focused or not:
/// its creation goes in the journal (a read itself is answered inside Smithay, unseen here).
impl
    smithay::reexports::wayland_server::Dispatch<
        smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
        smithay::wayland::selection::wlr_data_control::DataControlManagerUserData,
        WaylandState,
    > for WaylandState
{
    fn request(
        state: &mut Self,
        client: &smithay::reexports::wayland_server::Client,
        resource: &smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
        request: smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_manager_v1::Request,
        data: &smithay::wayland::selection::wlr_data_control::DataControlManagerUserData,
        dh: &smithay::reexports::wayland_server::DisplayHandle,
        data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
    ) {
        use smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_manager_v1::Request;
        if let Request::GetDataDevice { .. } = &request {
            state.journal_client(
                "clipboard-reader",
                client,
                "wlr-data-control device: reads the clipboard without focus".into(),
                "allowed",
            );
        }
        <smithay::wayland::selection::wlr_data_control::DataControlState as smithay::reexports::wayland_server::Dispatch<
            smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
            smithay::wayland::selection::wlr_data_control::DataControlManagerUserData,
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);
    }
}
smithay::reexports::wayland_server::delegate_dispatch!(WaylandState: [
    smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_source_v1::ZwlrDataControlSourceV1: smithay::wayland::selection::wlr_data_control::DataControlSourceUserData
] => smithay::wayland::selection::wlr_data_control::DataControlState);

impl
    smithay::reexports::wayland_server::Dispatch<
        smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        smithay::wayland::selection::wlr_data_control::DataControlDeviceUserData,
        WaylandState,
    > for WaylandState
{
    fn request(
        state: &mut Self,
        client: &smithay::reexports::wayland_server::Client,
        resource: &smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        request: smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_device_v1::Request,
        data: &smithay::wayland::selection::wlr_data_control::DataControlDeviceUserData,
        dh: &smithay::reexports::wayland_server::DisplayHandle,
        data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
    ) {
        use smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_device_v1::Request;
        use smithay::reexports::wayland_server::Resource;
        match &request {
            Request::SetSelection { source } => {
                let owner = source.as_ref().and_then(|s| s.client().map(|c| c.id()));
                let source_obj = source.as_ref().map(|s| s.id());
                state.data_control_owner = Some((
                    smithay::wayland::selection::SelectionTarget::Clipboard,
                    owner,
                    source_obj,
                ));
            }
            Request::SetPrimarySelection { source } => {
                let owner = source.as_ref().and_then(|s| s.client().map(|c| c.id()));
                let source_obj = source.as_ref().map(|s| s.id());
                state.data_control_owner = Some((
                    smithay::wayland::selection::SelectionTarget::Primary,
                    owner,
                    source_obj,
                ));
            }
            _ => {}
        }
        <smithay::wayland::selection::wlr_data_control::DataControlState as smithay::reexports::wayland_server::Dispatch<
            smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
            smithay::wayland::selection::wlr_data_control::DataControlDeviceUserData,
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);
        // consumed by new_selection; one Smithay refused must not be credited to the next copy
        state.data_control_owner = None;
    }
}

smithay::reexports::wayland_server::delegate_global_dispatch!(WaylandState: [
    smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_manager_v1::ExtDataControlManagerV1: smithay::wayland::selection::ext_data_control::ExtDataControlManagerGlobalData
] => smithay::wayland::selection::ext_data_control::DataControlState);
impl
    smithay::reexports::wayland_server::Dispatch<
        smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_manager_v1::ExtDataControlManagerV1,
        smithay::wayland::selection::ext_data_control::ExtDataControlManagerUserData,
        WaylandState,
    > for WaylandState
{
    fn request(
        state: &mut Self,
        client: &smithay::reexports::wayland_server::Client,
        resource: &smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_manager_v1::ExtDataControlManagerV1,
        request: smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_manager_v1::Request,
        data: &smithay::wayland::selection::ext_data_control::ExtDataControlManagerUserData,
        dh: &smithay::reexports::wayland_server::DisplayHandle,
        data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
    ) {
        use smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_manager_v1::Request;
        if let Request::GetDataDevice { .. } = &request {
            state.journal_client(
                "clipboard-reader",
                client,
                "ext-data-control device: reads the clipboard without focus".into(),
                "allowed",
            );
        }
        <smithay::wayland::selection::ext_data_control::DataControlState as smithay::reexports::wayland_server::Dispatch<
            smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_manager_v1::ExtDataControlManagerV1,
            smithay::wayland::selection::ext_data_control::ExtDataControlManagerUserData,
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);
    }
}
smithay::reexports::wayland_server::delegate_dispatch!(WaylandState: [
    smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_source_v1::ExtDataControlSourceV1: smithay::wayland::selection::ext_data_control::ExtDataControlSourceUserData
] => smithay::wayland::selection::ext_data_control::DataControlState);

impl
    smithay::reexports::wayland_server::Dispatch<
        smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_device_v1::ExtDataControlDeviceV1,
        smithay::wayland::selection::ext_data_control::ExtDataControlDeviceUserData,
        WaylandState,
    > for WaylandState
{
    fn request(
        state: &mut Self,
        client: &smithay::reexports::wayland_server::Client,
        resource: &smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_device_v1::ExtDataControlDeviceV1,
        request: smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_device_v1::Request,
        data: &smithay::wayland::selection::ext_data_control::ExtDataControlDeviceUserData,
        dh: &smithay::reexports::wayland_server::DisplayHandle,
        data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
    ) {
        use smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_device_v1::Request;
        use smithay::reexports::wayland_server::Resource;
        match &request {
            Request::SetSelection { source } => {
                let owner = source.as_ref().and_then(|s| s.client().map(|c| c.id()));
                let source_obj = source.as_ref().map(|s| s.id());
                state.data_control_owner = Some((
                    smithay::wayland::selection::SelectionTarget::Clipboard,
                    owner,
                    source_obj,
                ));
            }
            Request::SetPrimarySelection { source } => {
                let owner = source.as_ref().and_then(|s| s.client().map(|c| c.id()));
                let source_obj = source.as_ref().map(|s| s.id());
                state.data_control_owner = Some((
                    smithay::wayland::selection::SelectionTarget::Primary,
                    owner,
                    source_obj,
                ));
            }
            _ => {}
        }
        <smithay::wayland::selection::ext_data_control::DataControlState as smithay::reexports::wayland_server::Dispatch<
            smithay::reexports::wayland_protocols::ext::data_control::v1::server::ext_data_control_device_v1::ExtDataControlDeviceV1,
            smithay::wayland::selection::ext_data_control::ExtDataControlDeviceUserData,
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);
        // consumed by new_selection; one Smithay refused must not be credited to the next copy
        state.data_control_owner = None;
    }
}
delegate_data_device!(WaylandState);
delegate_primary_selection!(WaylandState);

/// Smithay sends the current state and enters for already-entered surfaces on bind.
impl OutputHandler for WaylandState {}

impl smithay::wayland::shell::xdg::decoration::XdgDecorationHandler for WaylandState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }

    fn request_mode(
        &mut self,
        toplevel: ToplevelSurface,
        mode: smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode,
    ) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(mode);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            toplevel.send_configure();
        }
    }
}

delegate_compositor!(WaylandState);
delegate_fractional_scale!(WaylandState);
delegate_output!(WaylandState);
delegate_pointer_constraints!(WaylandState);
smithay::delegate_pointer_gestures!(WaylandState);
delegate_presentation!(WaylandState);
delegate_relative_pointer!(WaylandState);
delegate_seat!(WaylandState);
delegate_shm!(WaylandState);
delegate_viewporter!(WaylandState);
smithay::delegate_cursor_shape!(WaylandState);
smithay::delegate_xdg_foreign!(WaylandState);
smithay::delegate_single_pixel_buffer!(WaylandState);
smithay::delegate_foreign_toplevel_list!(WaylandState);

impl smithay::wayland::foreign_toplevel_list::ForeignToplevelListHandler for WaylandState {
    fn foreign_toplevel_list_state(
        &mut self,
    ) -> &mut smithay::wayland::foreign_toplevel_list::ForeignToplevelListState {
        &mut self.foreign_toplevel_list
    }
}
smithay::delegate_content_type!(WaylandState);
smithay::delegate_alpha_modifier!(WaylandState);
smithay::delegate_xdg_system_bell!(WaylandState);

/// The bell is accepted and ignored: no sound or flash is configured yet.
impl smithay::wayland::xdg_system_bell::XdgSystemBellHandler for WaylandState {
    fn ring(&mut self, _surface: Option<WlSurface>) {}
}

impl WaylandState {
    /// What an element's window says it shows (`wp_content_type_v1`): none, photo, video or
    /// game. Read by nothing yet; a backend may use it (VRR, scanout).
    pub fn content_type(
        &self,
        element: infynitae_core::stage::ElementId,
    ) -> smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1::Type
    {
        use smithay::reexports::wayland_protocols::wp::content_type::v1::server::wp_content_type_v1::Type;
        self.window_surface(element)
            .map(|s| {
                with_states(&s, |states| {
                    *states
                        .cached_state
                        .get::<smithay::wayland::content_type::ContentTypeSurfaceCachedState>()
                        .current()
                        .content_type()
                })
            })
            .unwrap_or(Type::None)
    }
}

/// An imported parent is the toplevel's parent like `set_parent`: the commit path reads it
/// (`toplevel_committed`), so a portal dialog opens over the app that asked for it.
impl smithay::wayland::xdg_foreign::XdgForeignHandler for WaylandState {
    fn xdg_foreign_state(&mut self) -> &mut smithay::wayland::xdg_foreign::XdgForeignState {
        &mut self.xdg_foreign
    }
}

impl smithay::wayland::tablet_manager::TabletSeatHandler for WaylandState {
    fn tablet_tool_image(
        &mut self,
        _tool: &smithay::backend::input::TabletToolDescriptor,
        image: smithay::input::pointer::CursorImageStatus,
    ) {
        self.set_tablet_tool_cursor(image);
    }
}

smithay::reexports::wayland_server::delegate_global_dispatch!(WaylandState: [
    smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_manager_v2::ZwpTabletManagerV2: ()
] => smithay::wayland::tablet_manager::TabletManagerState);
smithay::reexports::wayland_server::delegate_dispatch!(WaylandState: [
    smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_tool_v2::ZwpTabletToolV2: smithay::wayland::tablet_manager::TabletToolUserData
] => smithay::wayland::tablet_manager::TabletManagerState);
smithay::reexports::wayland_server::delegate_dispatch!(WaylandState: [
    smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_v2::ZwpTabletV2: smithay::wayland::tablet_manager::TabletUserData
] => smithay::wayland::tablet_manager::TabletManagerState);

impl
    smithay::reexports::wayland_server::Dispatch<
        smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_manager_v2::ZwpTabletManagerV2,
        (),
        WaylandState,
    > for WaylandState
{
    fn request(
        state: &mut Self,
        client: &smithay::reexports::wayland_server::Client,
        resource: &smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_manager_v2::ZwpTabletManagerV2,
        request: smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_manager_v2::Request,
        data: &(),
        dh: &smithay::reexports::wayland_server::DisplayHandle,
        data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
    ) {
        use smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_manager_v2::Request;
        let request = match request {
            Request::GetTabletSeat { tablet_seat, seat } => {
                let ours = smithay::input::Seat::<WaylandState>::from_resource(&seat)
                    .is_some_and(|s| s == state.seat);
                let seat_obj = data_init.init(tablet_seat, ());
                if !ours {
                    return;
                }
                let tablet_seat = smithay::reexports::wayland_server::New::wrap(seat_obj.clone());
                <smithay::wayland::tablet_manager::TabletManagerState as smithay::reexports::wayland_server::Dispatch<
                    smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_manager_v2::ZwpTabletManagerV2,
                    (),
                    Self,
                >>::request(
                    state,
                    client,
                    resource,
                    Request::GetTabletSeat { tablet_seat, seat },
                    data,
                    dh,
                    data_init,
                );
                state.tablet_seat_bound(client, &seat_obj);
                return;
            }
            other => other,
        };
        <smithay::wayland::tablet_manager::TabletManagerState as smithay::reexports::wayland_server::Dispatch<
            smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_manager_v2::ZwpTabletManagerV2,
            (),
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);
    }
}

// Needed to satisfy `DataInit::init(tablet_seat, ())` before delegating to `TabletManagerState`,
// which immediately replaces the object's data with `TabletSeatUserData`.
impl
    smithay::reexports::wayland_server::Dispatch<
        smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_seat_v2::ZwpTabletSeatV2,
        (),
        WaylandState,
    > for WaylandState
{
    fn request(
        _state: &mut Self,
        _client: &smithay::reexports::wayland_server::Client,
        _resource: &smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_seat_v2::ZwpTabletSeatV2,
        _request: smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_seat_v2::Request,
        _data: &(),
        _dh: &smithay::reexports::wayland_server::DisplayHandle,
        _data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
    ) {
    }
}

impl
    smithay::reexports::wayland_server::Dispatch<
        smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_seat_v2::ZwpTabletSeatV2,
        smithay::wayland::tablet_manager::TabletSeatUserData,
        WaylandState,
    > for WaylandState
{
    fn request(
        state: &mut Self,
        client: &smithay::reexports::wayland_server::Client,
        resource: &smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_seat_v2::ZwpTabletSeatV2,
        request: smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_seat_v2::Request,
        data: &smithay::wayland::tablet_manager::TabletSeatUserData,
        dh: &smithay::reexports::wayland_server::DisplayHandle,
        data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
    ) {
        <smithay::wayland::tablet_manager::TabletManagerState as smithay::reexports::wayland_server::Dispatch<
            smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_seat_v2::ZwpTabletSeatV2,
            smithay::wayland::tablet_manager::TabletSeatUserData,
            Self,
        >>::request(state, client, resource, request, data, dh, data_init);
    }

    fn destroyed(
        state: &mut Self,
        client: smithay::reexports::wayland_server::backend::ClientId,
        resource: &smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_seat_v2::ZwpTabletSeatV2,
        data: &smithay::wayland::tablet_manager::TabletSeatUserData,
    ) {
        use smithay::reexports::wayland_server::Resource;
        state.tablet_seat_destroyed(&resource.id());
        <smithay::wayland::tablet_manager::TabletManagerState as smithay::reexports::wayland_server::Dispatch<
            smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_seat_v2::ZwpTabletSeatV2,
            smithay::wayland::tablet_manager::TabletSeatUserData,
            Self,
        >>::destroyed(state, client, resource, data);
    }
}

impl
    smithay::reexports::wayland_server::Dispatch<
        smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_pad_v2::ZwpTabletPadV2,
        (),
        WaylandState,
    > for WaylandState
{
    fn request(
        _state: &mut Self,
        _client: &smithay::reexports::wayland_server::Client,
        _resource: &smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_pad_v2::ZwpTabletPadV2,
        _request: smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_pad_v2::Request,
        _data: &(),
        _dh: &smithay::reexports::wayland_server::DisplayHandle,
        _data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
    ) {
    }
}

impl
    smithay::reexports::wayland_server::Dispatch<
        smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_pad_group_v2::ZwpTabletPadGroupV2,
        (),
        WaylandState,
    > for WaylandState
{
    fn request(
        _state: &mut Self,
        _client: &smithay::reexports::wayland_server::Client,
        _resource: &smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_pad_group_v2::ZwpTabletPadGroupV2,
        _request: smithay::reexports::wayland_protocols::wp::tablet::zv2::server::zwp_tablet_pad_group_v2::Request,
        _data: &(),
        _dh: &smithay::reexports::wayland_server::DisplayHandle,
        _data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
    ) {
    }
}
delegate_xdg_shell!(WaylandState);
delegate_xdg_activation!(WaylandState);
delegate_xdg_decoration!(WaylandState);

/// W-SM-8: whether an activation token passed the provenance check when it was created.
struct TokenProvenance {
    validated: bool,
    /// The process of the client that asked for the token.
    creator_pid: Option<u32>,
}

impl WaylandState {
    fn token_validated(&self, data: &XdgActivationTokenData) -> bool {
        use smithay::reexports::wayland_server::Resource;
        let Some((serial, seat)) = &data.serial else {
            return false;
        };
        let ours = smithay::input::Seat::<WaylandState>::from_resource(seat)
            .is_some_and(|s| s == self.seat);
        let keyboard = self.keyboard_handle();
        let fresh = keyboard
            .last_enter()
            .is_some_and(|last| serial.is_no_older_than(&last));
        let focused_client = keyboard
            .current_focus()
            .and_then(|surface| surface.client())
            .map(|client| client.id());
        ours && fresh && focused_client.is_some() && focused_client == data.client_id
    }
}

/// How long an activation token validates a request after it was created (B10.7).
const ACTIVATION_TOKEN_LIFETIME: std::time::Duration = std::time::Duration::from_secs(10);
/// How long an unused token is kept: a request with an expired token still asks for attention,
/// so tokens outlive their validity; but not for ever.
const ACTIVATION_TOKEN_RETENTION: std::time::Duration = std::time::Duration::from_secs(300);
/// At most this many unused tokens are kept (the oldest go first): a client may create tokens
/// without end, and Smithay removes one only when it is used.
pub const ACTIVATION_TOKENS_KEPT: usize = 256;

impl WaylandState {
    /// Unused activation tokens kept (for tests).
    pub fn activation_tokens_kept(&mut self) -> usize {
        let mut n = 0;
        self.activation.retain_tokens(|_, _| {
            n += 1;
            true
        });
        n
    }

    /// Bounds the tokens kept: older than the retention period, or beyond the newest
    /// `ACTIVATION_TOKENS_KEPT - 1` (room for the one being created), they are dropped.
    fn prune_activation_tokens(&mut self) {
        let mut stamps = Vec::new();
        self.activation.retain_tokens(|_, d| {
            let keep = d.timestamp.elapsed() <= ACTIVATION_TOKEN_RETENTION;
            if keep {
                stamps.push(d.timestamp);
            }
            keep
        });
        if stamps.len() >= ACTIVATION_TOKENS_KEPT {
            stamps.sort_unstable();
            let cutoff = stamps[stamps.len() - (ACTIVATION_TOKENS_KEPT - 1)];
            self.activation.retain_tokens(|_, d| d.timestamp >= cutoff);
        }
    }
}

impl XdgActivationHandler for WaylandState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.activation
    }

    /// W-SM-8 (INV-INPUT-9): Smithay accepts every token by default. Here every token is kept
    /// (an unvalidated request still asks for attention, `ActivationPolicy`), and its provenance
    /// is recorded when it is created: it is **validated** only if the client that created it
    /// holds the keyboard focus, and its serial is one of this seat's, no older than the
    /// keyboard's last focus `enter`. A client the user merely points at receives fresh pointer
    /// serials, but not the focus: its tokens are not validated (focus-stealing prevention).
    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        self.prune_activation_tokens();
        let validated = self.token_validated(&data);
        let creator_pid = data
            .client_id
            .clone()
            .and_then(|c| self.dh.backend_handle().get_client_credentials(c).ok())
            .and_then(|c| u32::try_from(c.pid).ok());
        data.user_data.insert_if_missing(|| TokenProvenance {
            validated,
            creator_pid,
        });
        true
    }

    /// B10.7: a validated, unexpired token activates the element whose toplevel `surface` is;
    /// Core decides between focus and attention (INV-INPUT-9). A token is used once.
    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        self.activation.remove_token(&token);
        let Some(i) = self.element_index_by_root(&surface) else {
            return;
        };
        let id = self.elements[i].id;
        // an expired token validates nothing: the request only asks for attention
        let provenance = token_data.user_data.get::<TokenProvenance>();
        let mut validated = token_data.timestamp.elapsed() <= ACTIVATION_TOKEN_LIFETIME
            && provenance.is_some_and(|p| p.validated);
        // FOCUS_ON_ACTIVATE=user: one app handing the focus to another (a link from Discord
        // opening in the browser) only asks for attention; a token from the user's launcher or
        // shortcuts, or the app's own, may focus
        if validated && self.activate_user_only {
            let creator = provenance.and_then(|p| p.creator_pid);
            let target = self.client_pid(id);
            validated = creator.is_some_and(|c| Some(c) == target || self.is_launch_process(c));
        }
        if let Ok(effects) = self.core.activation_request(id, validated) {
            self.apply(&effects);
        }
    }
}

/// Nothing to do at bind time: every surface of an element's tree already holds the element's
/// hint (it was told when it joined, and with every change since), and Smithay sends the held
/// value to a `wp_fractional_scale_v1` when it is created.
impl smithay::wayland::fractional_scale::FractionalScaleHandler for WaylandState {}

impl PointerConstraintsHandler for WaylandState {
    fn new_constraint(
        &mut self,
        surface: &WlSurface,
        pointer: &smithay::input::pointer::PointerHandle<Self>,
    ) {
        let key = self.registry.key_for(surface);
        let info = with_pointer_constraint(surface, pointer, |c| {
            c.map(|c| {
                // Smithay ends and destroys a constraint on deactivation only when it is
                // `Oneshot`, so anything else (an unknown value too) is persistent for Core.
                let lifetime = if c.lifetime() == WEnum::Value(Lifetime::Oneshot) {
                    infynitae_core::pointer::ConstraintLifetime::Oneshot
                } else {
                    infynitae_core::pointer::ConstraintLifetime::Persistent
                };
                let region = c.region().and_then(convert::convert_region);
                match &*c {
                    smithay::wayland::pointer_constraints::PointerConstraint::Locked(locked) => {
                        let hint = locked.cursor_position_hint().map(|p| {
                            infynitae_core::geom::LocalPoint {
                                x: p.x as i32,
                                y: p.y as i32,
                            }
                        });
                        (
                            infynitae_core::pointer::ConstraintKind::Lock,
                            lifetime,
                            region,
                            hint,
                        )
                    }
                    smithay::wayland::pointer_constraints::PointerConstraint::Confined(_) => (
                        infynitae_core::pointer::ConstraintKind::Confine,
                        lifetime,
                        region,
                        None,
                    ),
                }
            })
        });

        if let Some((kind, lifetime, region, hint)) = info {
            let fx = self
                .core
                .request_pointer_constraint(key, kind, lifetime, region, hint);
            // when a game's view spins, this says whether it had the lock it asked for. Only a
            // change: a game that warps the pointer through the X11 bridge asks about 1,000 times a
            // second, and every line was written from this loop (2026-11-04: 430,000 lines in a session)
            let granted = self
                .core
                .constraint()
                .is_some_and(|c| c.surface == key && c.kind == kind);
            let slot = matches!(kind, infynitae_core::pointer::ConstraintKind::Lock);
            let logged = &mut self.constraint_logged[usize::from(slot)];
            if *logged != Some(granted) {
                *logged = Some(granted);
                log_line!(
                    "[infynitae] Pointer {kind:?} asked: {}",
                    if granted {
                        "granted"
                    } else {
                        "not granted yet"
                    }
                );
            }
            self.apply(&fx);
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        _pointer: &smithay::input::pointer::PointerHandle<Self>,
        location: convert::GlobalPoint,
    ) {
        if let Some(key) = self.registry.key(surface) {
            let hint = convert::hint_to_local_point(location);
            self.core.set_cursor_position_hint(key, hint);
            let fx = self.core.reconcile_constraints();
            self.apply(&fx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::wayland_server::Display;
    use smithay::wayland::selection::SelectionTarget;

    #[test]
    fn data_control_selection_owner_and_cleanup() {
        let (core, _input, _shell, _token) =
            infynitae_core::Core::new(infynitae_core::navigation::PersistedCameras::default());
        let mut display: Display<WaylandState> = Display::new().unwrap();
        let mut state = WaylandState::new(&display.handle(), core);

        // When data_control sets selection, state records data_control_owner
        let (server_sock, client_sock) = std::os::unix::net::UnixStream::pair().unwrap();
        let client = display
            .handle()
            .insert_client(
                server_sock,
                std::sync::Arc::new(crate::ClientState::default()),
            )
            .unwrap();
        let client_id = client.id();

        state.data_control_owner =
            Some((SelectionTarget::Clipboard, Some(client_id.clone()), None));
        state.new_selection(SelectionTarget::Clipboard, None, state.seat.clone());

        assert_eq!(state.selection_owners[0], Some(client_id.clone()));

        // Focus client dying doesn't clear data-control selection because owner is client_id
        state.clear_orphaned_selections();
        assert_eq!(state.selection_owners[0], Some(client_id.clone()));

        // When data-control client disconnects, clear_orphaned_selections clears it
        drop(client_sock);
        display.handle().backend_handle().kill_client(
            client.id(),
            smithay::reexports::wayland_server::backend::DisconnectReason::ConnectionClosed,
        );
        // kill_client only marks the client; it leaves the client list in the backend's cleanup,
        // which dispatch_clients runs only when the socket has an event. The hang-up from
        // drop(client_sock) is missed while a process another test thread is starting still holds
        // a copy of that socket (between its fork and exec). Dispatching this client always runs
        // the cleanup.
        let _ = display
            .backend()
            .dispatch_single_client(&mut state, client.id());
        state.clear_orphaned_selections();
        assert_eq!(state.selection_owners[0], None);

        // When a data-control source object is destroyed / invalid, it is also cleared
        state.selection_owners[0] = Some(client.id());
        state.selection_sources[0] =
            Some(smithay::reexports::wayland_server::backend::ObjectId::null());
        state.clear_orphaned_selections();
        assert_eq!(state.selection_owners[0], None);
        assert_eq!(state.selection_sources[0], None);
    }

    #[test]
    fn frame_wait_budget_enforces_per_client_and_total_caps() {
        let mut budget = FrameWaitBudget::<u64>::default();
        for _ in 0..MAX_FRAME_WAITS_PER_CLIENT {
            assert!(budget.try_reserve(1));
        }
        // 33rd wait for the same client is rejected.
        assert!(!budget.try_reserve(1));
        // Another client can still reserve.
        assert!(budget.try_reserve(2));

        // Releasing frees a slot for client 1 and cleans up empty entries.
        budget.release(&1);
        assert!(budget.try_reserve(1));
        budget.release(&2);
        assert!(!budget.per_client.contains_key(&2));

        // Total cap across clients.
        let mut total_budget = FrameWaitBudget::<u64>::default();
        let mut reserved = 0usize;
        for client in 0..((MAX_FRAME_WAITS_TOTAL / MAX_FRAME_WAITS_PER_CLIENT) + 2) as u64 {
            for _ in 0..MAX_FRAME_WAITS_PER_CLIENT {
                if total_budget.try_reserve(client) {
                    reserved += 1;
                }
            }
        }
        assert_eq!(reserved, MAX_FRAME_WAITS_TOTAL);
        assert!(!total_budget.try_reserve(9999));
    }
}
