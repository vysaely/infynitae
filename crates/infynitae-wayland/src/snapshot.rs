//! Surface-tree snapshot extraction (OBJ-05, CP2-2) through Smithay 0.7.0 public API only.
//!
//! Order is front to back: each popup tree, newest popup first, then the root tree, each
//! traversed by `with_surface_tree_downward` (nearest first), as Smithay's own `Window` render
//! path does (C3.3, X-15). The popups are ordered by creation, newest in front: xdg-shell stacks
//! "a newly created xdg_popup on top of all previously created xdg_popup surfaces associated
//! with the same xdg_toplevel". Smithay 0.7.0's popup tree lists the children of a popup oldest
//! first, so between siblings and between popups of different branches its order differs
//! (W-SM-20; X-15 as amended by C12.F8). A child is always created after its parent, so
//! it stays in front of it.
//!
//! Dispatch safety: per-surface data is read only from the `SurfaceData` handed to the traversal
//! callbacks; no `with_states` call is made for a surface inside its own traversal.

use std::sync::{Arc, Mutex};

use infynitae_core::geom::{LocalPoint, LocalRect, LocalSize};
use infynitae_core::snapshot::{InputRegion, RegionOp, SnapshotSurface, SurfaceRole, SurfaceTree};
use smithay::backend::renderer::utils::RendererSurfaceStateUserData;
use smithay::desktop::{PopupManager, Window};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{
    RectangleKind, SurfaceAttributes, TraversalAction, with_states, with_surface_tree_downward,
};

use crate::convert;
use crate::registry::SurfaceRegistry;

/// Per-surface cached `InputRegion::Ops` so steady-state commits with an unchanged input region
/// reuse the existing `Arc<[RegionOp]>` via `Arc::clone` instead of allocating every frame.
struct CachedInputRegion(Mutex<Option<Arc<[RegionOp]>>>);

/// What the traversal records before keys and parent indices are resolved.
struct Raw {
    surface: WlSurface,
    parent: Option<WlSurface>,
    popup: Option<(LocalPoint, LocalPoint)>,
    offset: LocalPoint,
    size: LocalSize,
    mapped: bool,
    input: InputRegion,
    frame_requested: bool,
}

fn tree(root: &WlSurface, popup: Option<(LocalPoint, LocalPoint)>, out: &mut Vec<Raw>) {
    with_surface_tree_downward(
        root,
        None::<WlSurface>,
        |s, _, _| TraversalAction::DoChildren(Some(s.clone())),
        |s, states, parent| {
            let state = states.data_map.get::<RendererSurfaceStateUserData>();
            let (view, mapped) = state
                .map(|d| {
                    let d = d.lock().unwrap_or_else(|e| e.into_inner());
                    (d.view(), d.buffer().is_some())
                })
                .unwrap_or((None, false));
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let attributes = attributes.current();
            // committed callbacks accumulate in current state until completed; a FIFO barrier
            // is lifted where they complete, so one waiting is a requested frame too (`fifo`)
            let frame_requested =
                !attributes.frame_callbacks.is_empty() || crate::fifo::barrier_waiting(states);
            let input = match attributes.input_region.as_ref() {
                None => InputRegion::Infinite,
                Some(r) => {
                    let cached = match states.data_map.get::<CachedInputRegion>() {
                        Some(c) => c,
                        None => {
                            states.data_map.insert_if_missing_threadsafe(|| {
                                CachedInputRegion(Mutex::new(None))
                            });
                            states.data_map.get::<CachedInputRegion>().unwrap()
                        }
                    };
                    let mut guard = cached.0.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(ops) = guard.as_ref()
                        && ops.len() == r.rects.len()
                        && ops.iter().zip(r.rects.iter()).all(|(op, (kind, rect))| {
                            op.add == matches!(kind, RectangleKind::Add)
                                && op.rect == convert::local_rect(*rect)
                        })
                    {
                        InputRegion::Ops(Arc::clone(ops))
                    } else {
                        let ops: Arc<[RegionOp]> = r
                            .rects
                            .iter()
                            .map(|(kind, rect)| RegionOp {
                                add: matches!(kind, RectangleKind::Add),
                                rect: convert::local_rect(*rect),
                            })
                            .collect();
                        *guard = Some(Arc::clone(&ops));
                        InputRegion::Ops(ops)
                    }
                }
            };
            let is_root = s == root;
            out.push(Raw {
                surface: s.clone(),
                parent: if is_root { None } else { parent.clone() },
                popup: if is_root { popup } else { None },
                offset: view
                    .map(|v| convert::local_point(v.offset))
                    .unwrap_or_default(),
                size: view.map(|v| convert::local_size(v.dst)).unwrap_or_default(),
                mapped,
                input,
                frame_requested,
            });
        },
        |_, _, _| true,
    );
}

/// The creation number of an xdg popup, for its place in the snapshot.
struct PopupCreated(u64);

/// Records that the popup with `surface` was the `n`-th created (the adapter's `new_popup`).
pub(crate) fn set_popup_created(surface: &WlSurface, n: u64) {
    with_states(surface, |states| {
        states.data_map.insert_if_missing(|| PopupCreated(n));
    });
}

/// A popup's creation number; 0 for one not created through `new_popup`, which then keeps
/// Smithay's order relative to the others (the sort below is stable).
fn popup_created(surface: &WlSurface) -> u64 {
    with_states(surface, |states| {
        states.data_map.get::<PopupCreated>().map_or(0, |c| c.0)
    })
}

/// The trees of `root`'s popups, newest first, each with its position relative to `root`'s
/// window-geometry origin.
fn popup_trees(root: &WlSurface, raw: &mut Vec<Raw>) {
    let mut iter = PopupManager::popups_for_surface(root).peekable();
    if iter.peek().is_none() {
        return;
    }
    let mut popups: Vec<_> = iter
        .map(|(popup, position)| (popup_created(popup.wl_surface()), popup, position))
        .collect();
    if popups.len() > 1 {
        popups.sort_by_key(|(created, _, _)| std::cmp::Reverse(*created));
    }
    for (_, popup, position) in popups {
        let geometry_loc = popup.geometry().loc;
        tree(
            popup.wl_surface(),
            Some((
                convert::local_point(position),
                convert::local_point(geometry_loc),
            )),
            raw,
        );
    }
}

thread_local! {
    /// Reused scratch buffer for surface-tree traversal so steady-state commits don't allocate a
    /// fresh `Vec<Raw>` every frame.
    static RAW_SCRATCH: std::cell::RefCell<Vec<Raw>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The snapshot of a toplevel's whole surface tree, with every surface registered.
pub(crate) fn extract(window: &Window, registry: &mut SurfaceRegistry) -> Option<SurfaceTree> {
    struct ClearOnDrop<'a>(&'a mut Vec<Raw>);
    impl Drop for ClearOnDrop<'_> {
        fn drop(&mut self) {
            self.0.clear();
        }
    }
    let root = window.toplevel()?.wl_surface().clone();
    let geometry = window.geometry();
    RAW_SCRATCH.with(|cell| {
        let mut raw = cell.borrow_mut();
        raw.clear();
        let guard = ClearOnDrop(&mut raw);
        popup_trees(&root, guard.0);
        tree(&root, None, guard.0);
        build(
            guard.0,
            LocalRect {
                loc: convert::local_point(geometry.loc),
                size: convert::local_size(geometry.size),
            },
            registry,
        )
    })
}

/// The snapshot of a layer surface's tree (its root, subsurfaces and popups; L1): the window
/// geometry is the root surface's own extent, at its origin, which is also where its popups'
/// positions are measured from.
pub(crate) fn extract_layer(
    root: &WlSurface,
    registry: &mut SurfaceRegistry,
) -> Option<SurfaceTree> {
    let mut raw = Vec::new();
    popup_trees(root, &mut raw);
    let first = raw.len();
    tree(root, None, &mut raw);
    let size = raw.get(first).map(|r| r.size).unwrap_or_default();
    build(
        &mut raw,
        LocalRect {
            loc: LocalPoint::default(),
            size,
        },
        registry,
    )
}

fn build(
    raw: &mut [Raw],
    geometry: LocalRect,
    registry: &mut SurfaceRegistry,
) -> Option<SurfaceTree> {
    let mut surfaces = Vec::with_capacity(raw.len());
    for i in 0..raw.len() {
        let role = match (&raw[i].parent, raw[i].popup) {
            (_, Some((position, geometry_loc))) => SurfaceRole::Popup {
                position,
                geometry_loc,
            },
            (None, None) => SurfaceRole::Root,
            (Some(p), None) => SurfaceRole::Subsurface {
                parent: raw.iter().position(|other| &other.surface == p)?,
                offset: raw[i].offset,
            },
        };
        let input = std::mem::replace(&mut raw[i].input, InputRegion::Infinite);
        let r = &raw[i];
        surfaces.push(SnapshotSurface {
            key: registry.key_for(&r.surface),
            role,
            size: r.size,
            mapped: r.mapped,
            input,
            frame_requested: r.frame_requested,
        });
    }
    Some(SurfaceTree { geometry, surfaces })
}
