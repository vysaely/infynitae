//! Stage (OBJ-01, OBJ-02): element identity, anchors, z-order and lifecycle state. The only store
//! and writer of placement and z-order (INV-STAGE-1). Writers are crate-private.

use std::num::NonZeroU64;

use crate::geom::CanvasPoint;
use crate::snapshot::{Extent, SurfaceTree, TreeLayout};

/// Element identity: non-zero, monotonic, never reused within a process (INV-STAGE-3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ElementId(NonZeroU64);

impl ElementId {
    // kept outside tests: tools/verify-architecture's p23 probe needs it to exist and be private
    #[allow(dead_code)]
    pub(crate) const fn new(id: NonZeroU64) -> Self {
        ElementId(id)
    }

    pub fn get(self) -> NonZeroU64 {
        self.0
    }
}

/// Identity of this compositor instance, for external references.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstanceId(pub(crate) u64);

impl InstanceId {
    /// The raw value, as external references carry it.
    pub fn get(self) -> u64 {
        self.0
    }
}

/// An element named from outside the process (IPC): resolves or fails with `StaleElement`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ElementRef {
    pub instance: InstanceId,
    pub element: ElementId,
}

impl ElementRef {
    /// A reference as an external client spelled it. It names nothing until [`Stage::resolve`]
    /// accepts it; `None` for element 0, which no element ever has.
    pub fn from_raw(instance: u64, element: u64) -> Option<ElementRef> {
        Some(ElementRef {
            instance: InstanceId(instance),
            element: ElementId(NonZeroU64::new(element)?),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaleElement;

/// Element lifecycle states (M1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    AwaitingInitialCommit,
    AwaitingFirstBuffer,
    Mapped,
    Unmapped,
}

/// A mapped element as the projection reads it: anchor, snapshot, the snapshot's layout and its
/// Canvas bounding box (`None`: nothing of it can be shown).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Placed<'a> {
    pub(crate) id: ElementId,
    pub(crate) anchor: CanvasPoint,
    pub(crate) tree: &'a SurfaceTree,
    pub(crate) layout: &'a TreeLayout,
    pub(crate) bounds: Option<CanvasBox>,
}

#[derive(Debug)]
struct Record {
    id: ElementId,
    state: Lifecycle,
    anchor: Option<CanvasPoint>,
    tree: Option<SurfaceTree>,
    /// `tree.extent()`, written with the tree in `set_tree` (its only writer).
    extent: Option<Extent>,
    /// The tree's origins and shown flags (F-ORIGIN-1), rewritten in place by `set_tree`. Out of
    /// line: the cull walks every record, and reads a layout only for an element in view.
    layout: Box<TreeLayout>,
    /// The element has been Mapped at least once (written by `set_state`): its placement is
    /// final and a remap keeps it (INV-STAGE-5).
    mapped_once: bool,
    /// The default windowed placement has been resolved for this element (written by
    /// `set_default_placed`): at its first windowed presentation, which is its first map
    /// unless it was in protocol fullscreen then. From then on only a drag or the shell moves it.
    default_placed: bool,
    /// The toplevel's title and app_id as the client last set them (D9): display
    /// metadata for the shell, never authority. Out of line, like `layout`; `None` until set.
    meta: Option<Box<ToplevelMeta>>,
    saved_floating: Option<(CanvasPoint, crate::geom::LocalSize)>,
    /// Kept on top (picture-in-picture, or Super+Shift+K): above every window that is not, in
    /// the z-order and so in the picture and the hit test (owner, 2026-11-07).
    above: bool,
    /// Minimized (its app's minimize button, 2026-11-07): still mapped, but not drawn, not
    /// under the pointer and not focused until it is chosen again.
    minimized: bool,
}

/// What a toplevel calls itself (`xdg_toplevel.set_title` / `set_app_id`): derived protocol
/// metadata the shell reads. Nothing in Core decides anything by it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToplevelMeta {
    pub title: Option<String>,
    pub app_id: Option<String>,
}

/// An element's bounding box in Canvas pixels: `[x0, x1) × [y0, y1)`.
pub(crate) type CanvasBox = (i64, i64, i64, i64);

fn at(anchor: CanvasPoint, e: Extent) -> CanvasBox {
    (
        anchor.x + e.x0,
        anchor.y + e.y0,
        anchor.x + e.x1,
        anchor.y + e.y1,
    )
}

#[derive(Debug)]
pub struct Stage {
    instance: InstanceId,
    last_id: u64,
    records: Vec<Record>,
    /// Bottom to top. Contains every element that has been mapped and not destroyed.
    z: Vec<ElementId>,
    /// Generation counter incremented whenever an element maps, unmaps or is destroyed while mapped.
    map_generation: u64,
    /// Generation counter incremented on any mutation that can change a `ProjectionFrame`.
    render_generation: u64,
    /// Number of existing records with `above == true` (O(1) skip for `kept_on_top`).
    above_count: usize,
}

impl Stage {
    pub(crate) fn new(instance: InstanceId) -> Self {
        Stage {
            instance,
            last_id: 0,
            records: Vec::new(),
            z: Vec::new(),
            map_generation: 0,
            render_generation: 0,
            above_count: 0,
        }
    }

    pub(crate) fn render_generation(&self) -> u64 {
        self.render_generation
    }

    pub fn instance(&self) -> InstanceId {
        self.instance
    }

    // ------------------------------------------------------------ readers

    pub fn state(&self, id: ElementId) -> Option<Lifecycle> {
        self.record(id).map(|r| r.state)
    }

    /// The anchor: the Canvas position of the window-geometry origin (INV-STAGE-2).
    pub fn anchor(&self, id: ElementId) -> Option<CanvasPoint> {
        self.record(id).and_then(|r| r.anchor)
    }

    /// Whether the element has been Mapped before (now or earlier).
    pub fn mapped_before(&self, id: ElementId) -> bool {
        self.record(id).is_some_and(|r| r.mapped_once)
    }

    /// Whether the element's default windowed placement has been resolved.
    pub fn default_placed(&self, id: ElementId) -> bool {
        self.record(id).is_some_and(|r| r.default_placed)
    }

    /// The toplevel's title and app_id; `None` for an unknown element or before the client
    /// set either.
    pub fn meta(&self, id: ElementId) -> Option<&ToplevelMeta> {
        self.record(id).and_then(|r| r.meta.as_deref())
    }

    /// Replaces the title and app_id wholesale (the adapter reads both from the toplevel's state).
    pub(crate) fn set_meta(
        &mut self,
        id: ElementId,
        meta: ToplevelMeta,
    ) -> Result<(), StaleElement> {
        self.record_mut(id).ok_or(StaleElement)?.meta = Some(Box::new(meta));
        Ok(())
    }

    pub(crate) fn set_default_placed(&mut self, id: ElementId) -> Result<(), StaleElement> {
        self.record_mut(id).ok_or(StaleElement)?.default_placed = true;
        Ok(())
    }

    pub fn tree(&self, id: ElementId) -> Option<&SurfaceTree> {
        self.record(id).and_then(|r| r.tree.as_ref())
    }

    /// Z-order, bottom to top.
    pub fn z_order(&self) -> &[ElementId] {
        &self.z
    }

    /// Returns all element IDs currently in the mapped lifecycle state (OBJ-22, M11).
    pub fn mapped_elements(&self) -> Vec<ElementId> {
        self.z
            .iter()
            .copied()
            .filter(|&id| self.state(id) == Some(Lifecycle::Mapped))
            .collect()
    }

    /// A monotonic generation counter incremented whenever the set of mapped elements changes.
    pub fn map_generation(&self) -> u64 {
        self.map_generation
    }

    /// Returns mapped elements in creation order (stable slot ordering for Super+1..9).
    pub fn mapped_in_creation_order(&self) -> Vec<ElementId> {
        self.records
            .iter()
            .filter(|r| r.state == Lifecycle::Mapped)
            .map(|r| r.id)
            .collect()
    }

    /// Finds the mapped element that contains `surface` in its surface tree.
    pub fn element_containing_surface(
        &self,
        surface: crate::snapshot::SurfaceKey,
    ) -> Option<ElementId> {
        self.records.iter().find_map(|r| {
            if r.state == Lifecycle::Mapped
                && r.tree
                    .as_ref()
                    .is_some_and(|t| t.surfaces.iter().any(|s| s.key == surface))
            {
                Some(r.id)
            } else {
                None
            }
        })
    }

    /// Mapped elements front to back (reverse z-order) with anchor and snapshot.
    pub fn front_to_back(&self) -> impl Iterator<Item = (ElementId, CanvasPoint, &SurfaceTree)> {
        self.front_to_back_boxed().map(|(id, a, t, _)| (id, a, t))
    }

    /// One mapped element's anchor, snapshot and Canvas bounding box (`None` box: nothing of it
    /// can be shown).
    pub(crate) fn mapped(
        &self,
        id: ElementId,
    ) -> Option<(CanvasPoint, &SurfaceTree, Option<CanvasBox>)> {
        let r = self.record(id)?;
        if r.minimized {
            return None;
        }
        match (r.state, r.anchor, r.tree.as_ref()) {
            (Lifecycle::Mapped, Some(a), Some(t)) => Some((a, t, r.extent.map(|e| at(a, e)))),
            _ => None,
        }
    }

    /// One mapped element as the projection reads it ([`Placed`]).
    pub(crate) fn placed(&self, id: ElementId) -> Option<Placed<'_>> {
        Self::placed_record(self.record(id)?)
    }

    /// Every mapped element as the projection reads it, ascending id (no z-order meaning).
    pub(crate) fn placed_all(&self) -> impl Iterator<Item = Placed<'_>> {
        self.records.iter().filter_map(Self::placed_record)
    }

    /// Every mapped element as the projection reads it, front to back (INV-RENDER-2).
    pub(crate) fn placed_front_to_back(&self) -> impl Iterator<Item = Placed<'_>> {
        self.z.iter().rev().filter_map(|&id| self.placed(id))
    }

    fn placed_record(r: &Record) -> Option<Placed<'_>> {
        if r.minimized {
            return None;
        }
        match (r.state, r.anchor, r.tree.as_ref()) {
            (Lifecycle::Mapped, Some(anchor), Some(tree)) => Some(Placed {
                id: r.id,
                anchor,
                tree,
                layout: &r.layout,
                bounds: r.extent.map(|e| at(anchor, e)),
            }),
            _ => None,
        }
    }

    /// The z-order walk (INV-RENDER-2): mapped elements front to back, with each element's
    /// Canvas bounding box. The render list is built from this.
    pub(crate) fn front_to_back_boxed(
        &self,
    ) -> impl Iterator<Item = (ElementId, CanvasPoint, &SurfaceTree, Option<CanvasBox>)> {
        self.z.iter().rev().filter_map(|&id| {
            let (a, t, b) = self.mapped(id)?;
            Some((id, a, t, b))
        })
    }

    pub fn resolve(&self, r: ElementRef) -> Result<ElementId, StaleElement> {
        if r.instance == self.instance && self.record(r.element).is_some() {
            Ok(r.element)
        } else {
            Err(StaleElement)
        }
    }

    /// `records` is ascending by id: `create` appends a strictly larger id and `destroy` keeps
    /// the order, so a lookup is a binary search.
    fn index(&self, id: ElementId) -> Option<usize> {
        self.records.binary_search_by_key(&id, |r| r.id).ok()
    }

    fn record(&self, id: ElementId) -> Option<&Record> {
        self.index(id).map(|i| &self.records[i])
    }

    fn record_mut(&mut self, id: ElementId) -> Option<&mut Record> {
        self.index(id).map(|i| &mut self.records[i])
    }

    // ------------------------------------------------------------ writers (crate-private)

    /// Mints a new identity (M1: `new_toplevel`).
    pub(crate) fn create(&mut self) -> ElementId {
        self.last_id += 1;
        let id = ElementId(NonZeroU64::new(self.last_id).expect("ids start at 1 and only grow"));
        self.records.push(Record {
            id,
            state: Lifecycle::AwaitingInitialCommit,
            anchor: None,
            tree: None,
            extent: None,
            layout: Box::default(),
            mapped_once: false,
            default_placed: false,
            meta: None,
            saved_floating: None,
            above: false,
            minimized: false,
        });
        id
    }

    /// Read access to the element's saved floating geometry (if currently maximized/filling viewport).
    pub fn saved_floating(&self, id: ElementId) -> Option<(CanvasPoint, crate::geom::LocalSize)> {
        self.record(id).and_then(|r| r.saved_floating)
    }

    /// Updates or clears the element's saved floating geometry.
    pub(crate) fn set_saved_floating(
        &mut self,
        id: ElementId,
        val: Option<(CanvasPoint, crate::geom::LocalSize)>,
    ) {
        if let Some(r) = self.record_mut(id) {
            r.saved_floating = val;
        }
    }

    /// `stage::place`: the single writer of anchors (INV-STAGE-1). The point is already integral
    /// and within bounds by construction of [`CanvasPoint`].
    pub(crate) fn place(&mut self, id: ElementId, anchor: CanvasPoint) -> Result<(), StaleElement> {
        self.record_mut(id).ok_or(StaleElement)?.anchor = Some(anchor);
        self.render_generation = self.render_generation.wrapping_add(1);
        Ok(())
    }

    pub(crate) fn set_state(
        &mut self,
        id: ElementId,
        state: Lifecycle,
    ) -> Result<(), StaleElement> {
        let r = self.record_mut(id).ok_or(StaleElement)?;
        let changed = (r.state == Lifecycle::Mapped) != (state == Lifecycle::Mapped);
        r.state = state;
        r.mapped_once |= state == Lifecycle::Mapped;
        if changed {
            self.map_generation = self.map_generation.wrapping_add(1);
        }
        self.render_generation = self.render_generation.wrapping_add(1);
        Ok(())
    }

    /// Replaces the snapshot wholesale (OBJ-05), or drops it.
    pub(crate) fn set_tree(
        &mut self,
        id: ElementId,
        tree: Option<SurfaceTree>,
    ) -> Result<(), StaleElement> {
        let r = self.record_mut(id).ok_or(StaleElement)?;
        let layout_unchanged = match (r.tree.as_ref(), tree.as_ref()) {
            (None, None) => true,
            (Some(old), Some(new)) => {
                old.geometry == new.geometry
                    && old.surfaces.len() == new.surfaces.len()
                    && old.surfaces.iter().zip(&new.surfaces).all(|(a, b)| {
                        a.key == b.key
                            && a.role == b.role
                            && a.size == b.size
                            && a.mapped == b.mapped
                            && a.input == b.input
                    })
            }
            _ => false,
        };
        if layout_unchanged {
            r.tree = tree;
            return Ok(());
        }
        r.layout.compute(tree.as_ref());
        r.extent = tree.as_ref().and_then(|t| r.layout.extent(t));
        r.tree = tree;
        self.render_generation = self.render_generation.wrapping_add(1);
        Ok(())
    }

    /// The top-most mapped element. Allocates nothing.
    pub fn top_mapped(&self) -> Option<ElementId> {
        self.z
            .iter()
            .rev()
            .copied()
            .find(|&id| self.state(id) == Some(Lifecycle::Mapped) && !self.is_minimized(id))
    }

    /// Whether the element is minimized (mapped, but hidden until chosen again).
    pub fn is_minimized(&self, id: ElementId) -> bool {
        self.record(id).is_some_and(|r| r.minimized)
    }

    pub(crate) fn set_minimized(&mut self, id: ElementId, on: bool) -> Result<(), StaleElement> {
        let r = self.record_mut(id).ok_or(StaleElement)?;
        let changed = r.minimized != on;
        r.minimized = on;
        if changed {
            self.map_generation = self.map_generation.wrapping_add(1);
            self.render_generation = self.render_generation.wrapping_add(1);
        }
        Ok(())
    }

    /// Puts the element on top of the z-order (map and remap, INV-STAGE-5); one that is not
    /// kept on top goes only as high as just under the lowest one that is.
    pub(crate) fn raise(&mut self, id: ElementId) {
        self.z.retain(|&e| e != id);
        if self.is_above(id) {
            self.z.push(id);
        } else {
            let at = self
                .z
                .iter()
                .position(|&e| self.is_above(e))
                .unwrap_or(self.z.len());
            self.z.insert(at, id);
        }
        self.render_generation = self.render_generation.wrapping_add(1);
    }

    /// Whether the element is kept on top.
    pub fn is_above(&self, id: ElementId) -> bool {
        self.record(id).is_some_and(|r| r.above)
    }

    /// Keeps the element on top, or no longer; an element in the z-order takes its place at once
    /// (on top of everything, or just under what is kept on top).
    pub(crate) fn set_above(&mut self, id: ElementId, on: bool) -> Result<(), StaleElement> {
        let rec = self.record_mut(id).ok_or(StaleElement)?;
        if rec.above != on {
            rec.above = on;
            if on {
                self.above_count += 1;
            } else {
                self.above_count = self.above_count.saturating_sub(1);
            }
        }
        if self.z.contains(&id) {
            self.raise(id);
        }
        Ok(())
    }

    /// The elements kept on top, bottom to top. Allocates only when at least one exists.
    pub(crate) fn kept_on_top(&self) -> Vec<ElementId> {
        if self.above_count == 0 {
            return Vec::new();
        }
        self.z
            .iter()
            .copied()
            .filter(|&e| self.is_above(e))
            .collect()
    }

    /// Destroy purges every reference; idempotent (INV-STAGE-4). Returns whether it existed.
    pub(crate) fn destroy(&mut self, id: ElementId) -> bool {
        self.z.retain(|&e| e != id);
        let was_mapped = self.state(id) == Some(Lifecycle::Mapped);
        let was_above = self.is_above(id);
        let before = self.records.len();
        self.records.retain(|r| r.id != id);
        let removed = before != self.records.len();
        if removed {
            if was_mapped {
                self.map_generation = self.map_generation.wrapping_add(1);
            }
            if was_above {
                self.above_count = self.above_count.saturating_sub(1);
            }
            self.render_generation = self.render_generation.wrapping_add(1);
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_nonzero_monotonic_and_never_reused() {
        let mut s = Stage::new(InstanceId(1));
        let a = s.create();
        let b = s.create();
        assert_eq!(a.get().get(), 1);
        assert!(b > a);
        assert!(s.destroy(a));
        let c = s.create();
        assert!(c > b, "an id was reused after destroy");
    }

    #[test]
    fn destroy_is_idempotent_and_external_refs_go_stale() {
        let mut s = Stage::new(InstanceId(7));
        let a = s.create();
        let r = ElementRef {
            instance: InstanceId(7),
            element: a,
        };
        assert_eq!(s.resolve(r), Ok(a));
        assert_eq!(
            s.resolve(ElementRef {
                instance: InstanceId(8),
                element: a
            }),
            Err(StaleElement),
            "a reference from another instance must not alias"
        );
        assert!(s.destroy(a));
        assert!(!s.destroy(a));
        assert_eq!(s.resolve(r), Err(StaleElement));
        assert_eq!(s.place(a, CanvasPoint { x: 0, y: 0 }), Err(StaleElement));
    }

    /// The lookup is a binary search over `records`; it must agree with a linear scan through
    /// creates and destroys in any order.
    #[test]
    fn lookup_agrees_with_a_linear_scan_under_churn() {
        let mut s = Stage::new(InstanceId(1));
        let mut live: Vec<ElementId> = Vec::new();
        let mut dead: Vec<ElementId> = Vec::new();
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..2000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            if live.is_empty() || !x.is_multiple_of(3) {
                live.push(s.create());
            } else {
                let id = live.remove((x >> 8) as usize % live.len());
                assert!(s.destroy(id));
                dead.push(id);
            }
            assert!(s.records.windows(2).all(|w| w[0].id < w[1].id));
            for &id in &live {
                let linear = s.records.iter().position(|r| r.id == id);
                assert!(linear.is_some());
                assert_eq!(s.index(id), linear);
            }
            for &id in &dead {
                assert_eq!(s.index(id), None);
                assert_eq!(s.state(id), None);
            }
        }
    }

    #[test]
    fn a_window_kept_on_top_stays_above_a_raised_one() {
        let mut s = Stage::new(InstanceId(1));
        let a = s.create();
        let b = s.create();
        let c = s.create();
        s.raise(a);
        s.raise(b);
        s.set_above(a, true).unwrap();
        assert_eq!(s.z_order(), &[b, a]);
        s.raise(b);
        s.raise(c);
        assert_eq!(
            s.z_order(),
            &[b, c, a],
            "a raise went over the window kept on top"
        );
        s.set_above(a, false).unwrap();
        assert_eq!(s.z_order(), &[b, c, a], "letting go moves nothing down");
        s.raise(b);
        assert_eq!(s.z_order(), &[c, a, b]);
    }

    #[test]
    fn raise_puts_on_top_once() {
        let mut s = Stage::new(InstanceId(1));
        let (a, b) = (s.create(), s.create());
        s.raise(a);
        s.raise(b);
        s.raise(a);
        assert_eq!(s.z_order(), &[b, a]);
    }

    #[test]
    fn map_generation_increments_on_mapping_changes() {
        let mut s = Stage::new(InstanceId(1));
        assert_eq!(s.map_generation(), 0);

        let a = s.create();
        assert_eq!(s.map_generation(), 0);

        s.set_state(a, Lifecycle::AwaitingFirstBuffer).unwrap();
        assert_eq!(s.map_generation(), 0);

        s.set_state(a, Lifecycle::Mapped).unwrap();
        assert_eq!(s.map_generation(), 1);

        s.set_state(a, Lifecycle::Mapped).unwrap();
        assert_eq!(s.map_generation(), 1);

        s.set_minimized(a, true).unwrap();
        assert_eq!(s.map_generation(), 2);

        s.set_minimized(a, false).unwrap();
        assert_eq!(s.map_generation(), 3);

        s.set_state(a, Lifecycle::Unmapped).unwrap();
        assert_eq!(s.map_generation(), 4);

        s.destroy(a);
        assert_eq!(s.map_generation(), 4);

        let b = s.create();
        s.set_state(b, Lifecycle::Mapped).unwrap();
        assert_eq!(s.map_generation(), 5);

        s.destroy(b);
        assert_eq!(s.map_generation(), 6);
    }
}
