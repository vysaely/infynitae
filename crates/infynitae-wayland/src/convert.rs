//! Conversions between Infynitae values and Smithay geometry types, render elements, and output
//! models (C3.6, INV-COORD-4).

use infynitae_core::geom::PhysicalRect;
use infynitae_core::geom::{
    CanvasPoint, CanvasPos, LocalPoint, LocalRect, LocalSize, Q16_ONE, RenderLocation,
};
use infynitae_core::output::{OutputId, OutputModel, Transform};
use infynitae_core::pointer::PointerState;
use infynitae_core::projection::View;
use infynitae_core::render::FrameEntry;
use smithay::backend::renderer::Color32F;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::utils::{
    CommitCounter, DamageSet, OpaqueRegions, RendererSurfaceStateUserData,
};
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer};
use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size};
use smithay::wayland::compositor::with_states;

use crate::WaylandState;
use crate::registry::SurfaceRegistry;

pub(crate) fn local_point(p: Point<i32, Logical>) -> LocalPoint {
    LocalPoint { x: p.x, y: p.y }
}

pub(crate) fn local_size(s: Size<i32, Logical>) -> LocalSize {
    LocalSize { w: s.w, h: s.h }
}

pub(crate) fn local_rect(r: Rectangle<i32, Logical>) -> LocalRect {
    LocalRect {
        loc: local_point(r.loc),
        size: local_size(r.size),
    }
}

/// Popup constraint target, already relative to the parent's window geometry (C3.6).
pub(crate) fn parent_geometry_rect(r: LocalRect) -> Rectangle<i32, Logical> {
    Rectangle::new((r.loc.x, r.loc.y).into(), (r.size.w, r.size.h).into())
}

/// A point in Smithay's global pointer space, which is Canvas (D-B2-PTR-SPACE, INV-COORD-5).
pub type GlobalPoint = Point<f64, Logical>;

/// Where a client asks for its window menu (`xdg_toplevel.show_window_menu`), in the toplevel's
/// window geometry. Named here so that no handler names a Smithay geometry type (INV-COORD-4);
/// the request is ignored and the value never read.
pub type WindowMenuLocation = Point<i32, Logical>;

/// The geometry Smithay asks for an input method popup's parent (`input_method`); unused there,
/// the popup is placed when it is drawn ([`input_method_popups`]).
pub type InputPopupParentGeometry = Rectangle<i32, Logical>;

/// Core's toplevel capabilities as the `xdg_toplevel.wm_capabilities` set Smithay announces.
pub fn wm_capabilities(
    c: infynitae_core::protocol::ToplevelCapabilities,
) -> Vec<smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::WmCapabilities> {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::WmCapabilities as W;
    [
        (c.window_menu, W::WindowMenu),
        (c.maximize, W::Maximize),
        (c.fullscreen, W::Fullscreen),
        (c.minimize, W::Minimize),
    ]
    .into_iter()
    .filter_map(|(on, cap)| on.then_some(cap))
    .collect()
}

/// Canvas Q16 → Smithay global (B2.7 `canvas_to_smithay_global`): exact, |x| ≤ 2⁵² units.
pub fn canvas_to_global(q: CanvasPos) -> GlobalPoint {
    let px = |v: i64| v as f64 / Q16_ONE as f64;
    Point::from((px(q.x), px(q.y)))
}

/// An integral Canvas point (a surface origin) → Smithay global.
pub fn canvas_point_to_global(p: CanvasPoint) -> GlobalPoint {
    canvas_to_global(CanvasPos::from_point(p))
}

/// A physical device delta, unchanged (R6: no rounding), as Smithay's relative-motion type.
pub(crate) fn global_delta(d: (f64, f64)) -> GlobalPoint {
    Point::from(d)
}

pub fn modifiers_from_smithay(
    mods: &smithay::input::keyboard::ModifiersState,
) -> infynitae_core::input::bindings::Modifiers {
    infynitae_core::input::bindings::Modifiers {
        logo: mods.logo,
        ctrl: mods.ctrl,
        alt: mods.alt,
        shift: mods.shift,
    }
}

/// F-RENDER-1: the f64 render location, unchanged.
pub fn projected_to_smithay_physical(l: RenderLocation) -> Point<f64, Physical> {
    Point::from((l.x, l.y))
}

/// The crop box of C12.F15.5: a canonical rect is cropped in i64 to `[−2³⁰, 2³⁰]` per axis before
/// Smithay's i32 geometry. Every view lies inside it (`view_O` ≤ 2¹⁵), so no visible pixel is cut.
pub const RENDER_LIMIT: i64 = 1 << 30;

/// INV-RENDER-1, F-RENDER-1 as amended by C12.F15: a surface's render element whose
/// geometry is the surface's canonical rect — Core's F-LATTICE-1 rect, the one membership and hit
/// testing use — and whose `draw` hands the destination `OutputDamageTracker::render_output` gives
/// it (that rect) to the wrapped element unchanged, so the surface is placed **and** drawn there.
///
/// When the rect differs from the wrapped element's own geometry at the frame's k, or was cropped,
/// the element is *remapped*: its damage since any older commit is the whole rect, it claims no
/// opaque region and offers no underlying storage (no direct scanout); otherwise all three pass
/// through. Stored by value; nothing here allocates (INV-ALLOC-1).
#[derive(Debug)]
pub struct CanonicalRect<E> {
    inner: E,
    rect: Rectangle<i32, Physical>,
    src: Rectangle<f64, Buffer>,
    remapped: bool,
    /// A cut alone (the canonical rect is the element's own geometry, cropped): where the element's
    /// origin lies from the cut rect's, so its damage and opaque regions map exactly instead of
    /// conservatively.
    cut: Option<Point<i32, Physical>>,
    force_transparent: bool,
}

impl<E: Element> CanonicalRect<E> {
    /// Wraps `inner` at the canonical rect `rect` (view-space physical px, i64) for a frame at `k`,
    /// cropped to [`RENDER_LIMIT`].
    pub fn new(inner: E, rect: PhysicalRect, k: f64) -> Self {
        Self::with_crop_box_transparent(inner, rect, k, RENDER_LIMIT, false)
    }

    /// Wraps `inner` with optional forced transparency blending (Wine / layered windows).
    pub fn new_opt(inner: E, rect: PhysicalRect, k: f64, force_transparent: bool) -> Self {
        Self::with_crop_box_transparent(inner, rect, k, RENDER_LIMIT, force_transparent)
    }

    /// [`CanonicalRect::new`] with the crop box `[−limit, limit]` per axis. Production uses
    /// [`RENDER_LIMIT`]; a smaller box lets tests draw a cropped surface with a software renderer.
    #[doc(hidden)]
    pub fn with_crop_box(inner: E, rect: PhysicalRect, k: f64, limit: i64) -> Self {
        Self::with_crop_box_transparent(inner, rect, k, limit, false)
    }

    /// [`CanonicalRect::new`] with crop box and forced transparency option.
    #[doc(hidden)]
    pub fn with_crop_box_transparent(
        inner: E,
        rect: PhysicalRect,
        k: f64,
        limit: i64,
        force_transparent: bool,
    ) -> Self {
        Self::clipped(inner, rect, k, None, limit, force_transparent)
    }

    /// [`CanonicalRect::new_opt`] cut to `clip` (view-space physical px): the part of the surface
    /// outside it is not drawn (a window's surfaces cut to its window geometry, CLIP_TO_GEOMETRY).
    pub fn new_clipped(
        inner: E,
        rect: PhysicalRect,
        k: f64,
        clip: Option<PhysicalRect>,
        force_transparent: bool,
    ) -> Self {
        Self::clipped(inner, rect, k, clip, RENDER_LIMIT, force_transparent)
    }

    fn clipped(
        inner: E,
        rect: PhysicalRect,
        k: f64,
        clip: Option<PhysicalRect>,
        limit: i64,
        force_transparent: bool,
    ) -> Self {
        let r = rect;
        let b = clip.unwrap_or(PhysicalRect {
            x0: -limit,
            y0: -limit,
            x1: limit,
            y1: limit,
        });
        let (bx0, by0, bx1, by1) = (
            b.x0.clamp(-limit, limit),
            b.y0.clamp(-limit, limit),
            b.x1.clamp(-limit, limit),
            b.y1.clamp(-limit, limit),
        );
        // a surface wholly outside the clip keeps a 0-sized rect at its clamped corner
        let c = (
            r.x0.clamp(bx0, bx1),
            r.y0.clamp(by0, by1),
            r.x1.clamp(bx0, bx1).max(r.x0.clamp(bx0, bx1)),
            r.y1.clamp(by0, by1).max(r.y0.clamp(by0, by1)),
        );
        // a rect over the whole box is 2·limit wide; Smithay's i32 size holds at most 2³¹ − 1, so
        // its far edge stays one pixel inside the box (at ±2³⁰, outside every view)
        let c = (
            c.0,
            c.1,
            c.2.min(c.0 + i32::MAX as i64),
            c.3.min(c.1 + i32::MAX as i64),
        );
        let cropped = c != (r.x0, r.y0, r.x1, r.y1);
        let (w, h) = ((c.2 - c.0).max(0), (c.3 - c.1).max(0));
        let src = if cropped && w > 0 && h > 0 {
            crop_src(
                inner.src(),
                inner.transform(),
                ((r.x1 - r.x0) as f64, (r.y1 - r.y0) as f64),
                ((c.0 - r.x0) as f64, (c.1 - r.y0) as f64, w as f64, h as f64),
            )
        } else {
            inner.src()
        };
        // every coordinate is within ±limit ≤ 2³⁰ here: the conversions are exact
        let rect = Rectangle::new((c.0 as i32, c.1 as i32).into(), (w as i32, h as i32).into());
        let own = inner.geometry(Scale::from(k));
        let remapped = cropped || own != rect;
        let whole = (r.x1 - r.x0, r.y1 - r.y0);
        let exact = i64::from(own.loc.x) == r.x0
            && i64::from(own.loc.y) == r.y0
            && i64::from(own.size.w) == whole.0
            && i64::from(own.size.h) == whole.1;
        let cut = (cropped && exact).then(|| own.loc - rect.loc);
        CanonicalRect {
            inner,
            rect,
            src,
            remapped,
            cut,
            force_transparent,
        }
    }

    pub fn inner(&self) -> &E {
        &self.inner
    }

    /// Rects relative to the element's origin, moved to the cut rect's origin and trimmed to it;
    /// empty ones left out (`drop_empty`).
    fn cut_rects(
        &self,
        rects: impl Iterator<Item = Rectangle<i32, Physical>>,
        shift: Point<i32, Physical>,
    ) -> impl Iterator<Item = Rectangle<i32, Physical>> {
        let bounds = Rectangle::from_size(self.rect.size);
        rects.filter_map(move |r| {
            Rectangle::new(r.loc + shift, r.size)
                .intersection(bounds)
                .filter(|r| !r.is_empty())
        })
    }

    /// Whether the canonical rect differs from the wrapped element's own geometry (or was cropped):
    /// damage and opaque regions are then remapped conservatively.
    pub fn is_remapped(&self) -> bool {
        self.remapped
    }
}

/// The `src` of the visible part `visible` (x, y, w, h, relative to the uncropped rect's origin) of
/// an element of `size` (the uncropped canonical rect's size) whose whole `src` is `src`, drawn with
/// the buffer transform `transform`: the part of `src` the renderer samples for those destination
/// pixels, in proportion (C12.F15.5), evaluated in f64 on the uncropped i64 rect.
///
/// Not Smithay's `CropRenderElement::from_element` formula, which C12.F15.5 names: that maps the
/// visible part through `Rectangle::to_buffer(.., transform, ..)`, the inverse of the rotation the
/// renderers apply, and so selects the wrong part of a buffer under the four rotating transforms
/// (90°, 270°, flipped 90°, flipped 270°; shown in Pixman pixels by `t1_canonical_rect`).
fn crop_src(
    src: Rectangle<f64, Buffer>,
    transform: smithay::utils::Transform,
    size: (f64, f64),
    visible: (f64, f64, f64, f64),
) -> Rectangle<f64, Buffer> {
    // the visible interval on each destination axis, as distances from its start
    let dx = (visible.0, visible.0 + visible.2, size.0);
    let dy = (visible.1, visible.1 + visible.3, size.1);
    let (bx, by) = sampled_axes(transform);
    // a buffer axis takes one destination axis, read forwards or backwards; each edge is
    // `distance · extent / size`, one rounding, so a cut on a whole buffer pixel stays whole
    let axis = |(d, forward): (bool, bool), loc: f64, extent: f64| {
        let (lo, hi, n) = if d { dy } else { dx };
        let (a, b) = if forward { (lo, hi) } else { (n - hi, n - lo) };
        (loc + a * extent / n, (b - a) * extent / n)
    };
    let (x, w) = axis(bx, src.loc.x, src.size.w);
    let (y, h) = axis(by, src.loc.y, src.size.h);
    Rectangle::new((x, y).into(), (w, h).into())
}

/// Which destination axis a renderer samples along each buffer axis under the buffer transform
/// `t`, and in which direction: `((x reads y?, forwards?), (y reads y?, forwards?))`. The mapping
/// of Smithay 0.7.0's GLES texture matrix (`gles/mod.rs` `build_texture_mat`: `Transform::matrix()`
/// then its translation) and of its Pixman renderer (`render_texture_from_to`, which inverts the
/// transform): under 90° the buffer's x follows the destination's y forwards and its y the
/// destination's x backwards.
fn sampled_axes(t: smithay::utils::Transform) -> ((bool, bool), (bool, bool)) {
    use smithay::utils::Transform as T;
    match t {
        T::Normal => ((false, true), (true, true)),
        T::_90 => ((true, true), (false, false)),
        T::_180 => ((false, false), (true, false)),
        T::_270 => ((true, false), (false, true)),
        T::Flipped => ((false, false), (true, true)),
        T::Flipped90 => ((true, true), (false, true)),
        T::Flipped180 => ((false, true), (true, false)),
        T::Flipped270 => ((true, false), (false, false)),
    }
}

impl<E: Element> Element for CanonicalRect<E> {
    fn id(&self) -> &Id {
        self.inner.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        self.src
    }

    fn transform(&self) -> smithay::utils::Transform {
        self.inner.transform()
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.rect
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        let mut damage = self.inner.damage_since(scale, commit);
        if damage.iter().any(|d| d.is_empty()) {
            // an empty rectangle would reach the kernel as a damage clip it refuses (`drop_empty`)
            damage = damage.into_iter().filter(|d| !d.is_empty()).collect();
        }
        if !self.remapped || damage.is_empty() {
            damage
        } else if let Some(shift) = self.cut {
            self.cut_rects(damage.into_iter(), shift).collect()
        } else {
            DamageSet::from_slice(&[Rectangle::from_size(self.rect.size)])
        }
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.force_transparent {
            OpaqueRegions::default()
        } else if let Some(shift) = self.cut {
            self.cut_rects(self.inner.opaque_regions(scale).into_iter(), shift)
                .collect()
        } else if self.remapped {
            OpaqueRegions::default()
        } else {
            // a client's opaque region reaching past the surface is clipped to a 0-wide or
            // 0-high rectangle at its edge; the damage tracker turns one into an empty damage
            // clip when the region changes (`drop_empty`)
            let opaque = self.inner.opaque_regions(scale);
            if opaque.iter().any(|o| o.is_empty()) {
                opaque.into_iter().filter(|o| !o.is_empty()).collect()
            } else {
                opaque
            }
        }
    }

    fn alpha(&self) -> f32 {
        if self.force_transparent && self.inner.alpha() >= 1.0 {
            0.9999
        } else {
            self.inner.alpha()
        }
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<R: Renderer, E: RenderElement<R>> RenderElement<R> for CanonicalRect<E> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        self.inner.draw(frame, src, dst, damage, opaque_regions)
    }

    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        if self.remapped || self.force_transparent {
            None
        } else {
            self.inner.underlying_storage(renderer)
        }
    }
}

/// A surface's render element as presented: [`CanonicalRect`] around Smithay's surface element.
pub type SurfaceElement<R> = CanonicalRect<WaylandSurfaceRenderElement<R>>;

/// Render elements for a frame at `k` (the frame's `View::k`), front to back, one per entry, each
/// at its canonical rect ([`CanonicalRect`]). An entry whose surface is no longer registered or
/// has no renderable state is skipped.
pub fn render_elements<R>(
    renderer: &mut R,
    registry: &SurfaceRegistry,
    entries: &[FrameEntry],
    k: f64,
) -> Result<Vec<(FrameEntry, SurfaceElement<R>)>, R::Error>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    render_elements_opt(renderer, registry, entries, k, |_| false, |_| None, None)
}

/// The surface whose element took longest to make in a timed frame, and how long: making it
/// uploads or imports the surface's new buffer, the work inside a slow "layers above" or "windows".
pub type SlowestSurface = Option<(infynitae_core::snapshot::SurfaceKey, std::time::Duration)>;

impl WaylandState {
    /// Keeps the slower of `slowest` and the one noted earlier this turn (another screen's frame).
    pub(crate) fn note_slowest_surface(&mut self, slowest: SlowestSurface) {
        if let Some((_, took)) = slowest
            && self.slowest_surface.is_none_or(|(_, t)| took > t)
        {
            self.slowest_surface = slowest;
        }
    }

    /// The surface slowest to make into an element since the last call, when it took 1 ms or
    /// more: its program, its buffer's kind and size, and the time, for a slow turn's log line.
    pub fn take_slowest_surface(&mut self) -> Option<String> {
        let (key, took) = self.slowest_surface.take()?;
        if took < std::time::Duration::from_millis(1) {
            return None;
        }
        let ms = took.as_secs_f64() * 1000.0;
        let Some(surface) = self.registry.surface(key) else {
            return Some(format!("a surface closed since, {ms:.1} ms"));
        };
        let program = surface
            .client()
            .and_then(|c| {
                c.get_data::<crate::ClientState>()
                    .and_then(|s| s.identity().map(|i| i.app_name()))
            })
            .unwrap_or_else(|| "an app".to_string());
        let buffer = with_states(surface, |states| {
            let data = states.data_map.get::<RendererSurfaceStateUserData>()?;
            let data = data.lock().unwrap_or_else(|e| e.into_inner());
            let buffer = data.buffer()?;
            let kind = match smithay::backend::renderer::buffer_type(buffer) {
                Some(smithay::backend::renderer::BufferType::Shm) => "shm",
                Some(smithay::backend::renderer::BufferType::Dma) => "dmabuf",
                _ => "other",
            };
            let size = smithay::backend::renderer::buffer_dimensions(buffer)?;
            Some(format!("{kind} {}x{}", size.w, size.h))
        });
        Some(match buffer {
            Some(b) => format!("{program}, {b} buffer, {ms:.1} ms"),
            None => format!("{program}, no buffer now, {ms:.1} ms"),
        })
    }
}

/// `make` for `surface`'s element, timed into `slowest` when it is given.
fn timed<T>(
    slowest: &mut Option<&mut SlowestSurface>,
    surface: infynitae_core::snapshot::SurfaceKey,
    make: impl FnOnce() -> T,
) -> T {
    let Some(slot) = slowest.as_mut() else {
        return make();
    };
    let start = std::time::Instant::now();
    let out = make();
    let took = start.elapsed();
    if slot.is_none_or(|(_, t)| took > t) {
        **slot = Some((surface, took));
    }
    out
}

/// Render elements with optional forced transparency predicate per element.
pub fn render_elements_opt<R, F, C>(
    renderer: &mut R,
    registry: &SurfaceRegistry,
    entries: &[FrameEntry],
    k: f64,
    force_transparent: F,
    clip: C,
    mut slowest: Option<&mut SlowestSurface>,
) -> Result<Vec<(FrameEntry, SurfaceElement<R>)>, R::Error>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
    F: Fn(infynitae_core::stage::ElementId) -> bool,
    C: Fn(&FrameEntry) -> Option<PhysicalRect>,
{
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        if let Some(el) = timed(&mut slowest, e.surface, || {
            surface_element(renderer, registry, e)
        })? {
            let ft = force_transparent(e.element);
            out.push((
                e.clone(),
                CanonicalRect::new_clipped(el, e.rect, k, clip(e), ft),
            ));
        }
    }
    Ok(out)
}

/// Physical geometry rectangle for one window's root entry given its `SurfaceTree`.
fn geometry_rect_for_root(
    tree: &infynitae_core::snapshot::SurfaceTree,
    e: &FrameEntry,
) -> Option<PhysicalRect> {
    if e.size.w <= 0 || e.size.h <= 0 {
        return None;
    }
    let g = tree.geometry;
    if g.size.w <= 0 || g.size.h <= 0 {
        return None;
    }
    // physical px per surface px on each axis, as the rect draws it
    let kx = (e.rect.x1 - e.rect.x0) as f64 / f64::from(e.size.w);
    let ky = (e.rect.y1 - e.rect.y0) as f64 / f64::from(e.size.h);
    let x = |v: i32| e.rect.x0 + (f64::from(v) * kx).round() as i64;
    let y = |v: i32| e.rect.y0 + (f64::from(v) * ky).round() as i64;
    Some(PhysicalRect {
        x0: x(g.loc.x),
        y0: y(g.loc.y),
        x1: x(g.loc.x + g.size.w),
        y1: y(g.loc.y + g.size.h),
    })
}

/// Each window's geometry in view-space physical px, from its root surface's rect in the frame:
/// the window's own edges, inside the margins apps leave around them for shadows and resize
/// handles (Chromium: 16 px left and right, 10 above, 32 below). `None` for a window whose root
/// is not in the frame.
pub fn window_geometry_rects(
    stage: &infynitae_core::stage::Stage,
    entries: &[FrameEntry],
) -> std::collections::HashMap<infynitae_core::stage::ElementId, PhysicalRect> {
    use infynitae_core::snapshot::SurfaceRole;
    let mut out = std::collections::HashMap::new();
    for e in entries {
        if out.contains_key(&e.element) {
            continue;
        }
        let Some(tree) = stage.tree(e.element) else {
            continue;
        };
        let is_root = tree
            .surfaces
            .iter()
            .any(|s| s.key == e.surface && matches!(s.role, SurfaceRole::Root));
        if !is_root {
            continue;
        }
        if let Some(rect) = geometry_rect_for_root(tree, e) {
            out.insert(e.element, rect);
        }
    }
    out
}

/// Whether `surface` in `tree` is cut to the window's geometry: its root and subsurfaces, not
/// its popups (menus open past the window's edges).
fn clipped_surface_in_tree(
    tree: &infynitae_core::snapshot::SurfaceTree,
    surface: infynitae_core::snapshot::SurfaceKey,
) -> bool {
    use infynitae_core::snapshot::SurfaceRole;
    // a subsurface of a popup belongs to the popup
    let mut i = tree.surfaces.iter().position(|s| s.key == surface);
    while let Some(idx) = i {
        match tree.surfaces[idx].role {
            SurfaceRole::Root => return true,
            SurfaceRole::Popup { .. } => return false,
            SurfaceRole::Subsurface { parent, .. } => i = Some(parent),
        }
    }
    false
}

/// Render elements for layer-surface entries (L2), front to back, each at its physical rect in the
/// output (a layer surface is never zoomed: its rect is its logical rect at the output scale). `k`
/// is the frame's, as for the Canvas entries: the damage tracker draws the whole frame at it.
fn push_layer_render_elements<R>(
    renderer: &mut R,
    registry: &SurfaceRegistry,
    entries: &[infynitae_core::layer::LayerEntry],
    k: f64,
    mut slowest: Option<&mut SlowestSurface>,
    out: &mut Vec<OutputElement<R>>,
) -> Result<(), R::Error>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    for e in entries {
        let Some(surface) = registry.surface(e.surface) else {
            continue;
        };
        let el = timed(&mut slowest, e.surface, || {
            with_states(surface, |states| {
                WaylandSurfaceRenderElement::from_surface(
                    renderer,
                    surface,
                    states,
                    projected_to_smithay_physical(e.location),
                    1.0,
                    Kind::Unspecified,
                )
            })
        })?;
        if let Some(el) = el {
            out.push(OutputElement::Surface(CanonicalRect::new(el, e.rect, k)));
        }
    }
    Ok(())
}

pub fn layer_render_elements<R>(
    renderer: &mut R,
    registry: &SurfaceRegistry,
    entries: &[infynitae_core::layer::LayerEntry],
    k: f64,
    mut slowest: Option<&mut SlowestSurface>,
) -> Result<Vec<SurfaceElement<R>>, R::Error>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        let Some(surface) = registry.surface(e.surface) else {
            continue;
        };
        let el = timed(&mut slowest, e.surface, || {
            with_states(surface, |states| {
                WaylandSurfaceRenderElement::from_surface(
                    renderer,
                    surface,
                    states,
                    projected_to_smithay_physical(e.location),
                    1.0,
                    Kind::Unspecified,
                )
            })
        })?;
        if let Some(el) = el {
            out.push(CanonicalRect::new(el, e.rect, k));
        }
    }
    Ok(out)
}

/// Smithay's element for one entry's surface at the F-RENDER-1 location, before it is wrapped;
/// `None` when the surface is no longer registered or has no renderable state.
pub fn surface_element<R>(
    renderer: &mut R,
    registry: &SurfaceRegistry,
    e: &FrameEntry,
) -> Result<Option<WaylandSurfaceRenderElement<R>>, R::Error>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let Some(surface) = registry.surface(e.surface) else {
        return Ok(None);
    };
    with_states(surface, |states| {
        WaylandSurfaceRenderElement::from_surface(
            renderer,
            surface,
            states,
            projected_to_smithay_physical(e.location),
            1.0,
            Kind::Unspecified,
        )
    })
}

// ------------------------------------------------------------------ outputs

/// `wl_output.geometry` physical size: not a hardware fact Core carries; reported as unknown.
pub(crate) fn unknown_physical_size() -> Size<i32, smithay::utils::Raw> {
    (0, 0).into()
}

/// `wl_output.mode` from the physical mode `phys_O` (before the transform) and refresh (mHz).
pub(crate) fn output_mode(model: &OutputModel) -> smithay::output::Mode {
    smithay::output::Mode {
        size: (model.phys.0 as i32, model.phys.1 as i32).into(),
        refresh: model.refresh_mhz as i32,
    }
}

/// A capture of a rotated screen is in the panel's own orientation (its buffer), as wlroots gives
/// it: tools rotate it with the screen's `wl_output.transform` (grim, xdg-desktop-portal-wlr).
/// The size of that buffer for a capture of `view` px (what the screen shows): width and height
/// swap under 90° and 270°.
pub fn capture_buffer_size(view: (i32, i32), transform: Transform) -> (i32, i32) {
    if transform.swaps() {
        (view.1, view.0)
    } else {
        view
    }
}

/// Where a capture region `(x, y, w, h)` of the view (`view` px, what the screen shows) lies in
/// the screen's buffer (the panel's orientation): the part of a whole-screen capture to cut.
pub fn capture_region_in_buffer(
    region: (i32, i32, i32, i32),
    view: (i32, i32),
    transform: Transform,
) -> (i32, i32, i32, i32) {
    let r: Rectangle<i32, Physical> =
        Rectangle::new((region.0, region.1).into(), (region.2, region.3).into());
    let b = output_transform(transform)
        .invert()
        .transform_rect_in(r, &Size::from(view));
    (b.loc.x, b.loc.y, b.size.w, b.size.h)
}

/// A point on the panel (`phys` px in its own orientation: where a touchscreen or a pen reports
/// it) as a point of what the screen shows through `transform`.
pub fn panel_point_to_view(p: (f64, f64), phys: (i32, i32), transform: Transform) -> (f64, f64) {
    let size: Size<f64, Physical> = Size::from((f64::from(phys.0), f64::from(phys.1)));
    let v = output_transform(transform).transform_point_in(Point::<f64, Physical>::from(p), &size);
    (v.x, v.y)
}

/// Core's output transform as the protocols name it (`wl_output.transform`).
pub(crate) fn wl_transform(
    t: Transform,
) -> smithay::reexports::wayland_server::protocol::wl_output::Transform {
    use smithay::reexports::wayland_server::protocol::wl_output::Transform as W;
    match t {
        Transform::Normal => W::Normal,
        Transform::R90 => W::_90,
        Transform::R180 => W::_180,
        Transform::R270 => W::_270,
        Transform::Flipped => W::Flipped,
        Transform::Flipped90 => W::Flipped90,
        Transform::Flipped180 => W::Flipped180,
        Transform::Flipped270 => W::Flipped270,
    }
}

/// Core's output transform as the renderer's (the backends draw and capture through it).
pub fn output_transform(t: Transform) -> smithay::utils::Transform {
    use smithay::utils::Transform as S;
    match t {
        Transform::Normal => S::Normal,
        Transform::R90 => S::_90,
        Transform::R180 => S::_180,
        Transform::R270 => S::_270,
        Transform::Flipped => S::Flipped,
        Transform::Flipped90 => S::Flipped90,
        Transform::Flipped180 => S::Flipped180,
        Transform::Flipped270 => S::Flipped270,
    }
}

/// The output scale (fractional; `wl_output.scale` is its ceiling, sent by Smithay).
pub(crate) fn output_scale(model: &OutputModel) -> smithay::output::Scale {
    smithay::output::Scale::Fractional(model.scale)
}

/// xdg_output logical position: the output's Arrangement origin.
pub(crate) fn output_location(model: &OutputModel) -> Point<i32, Logical> {
    (
        model.arrangement.0.round() as i32,
        model.arrangement.1.round() as i32,
    )
        .into()
}

/// The opaque colour of the empty Canvas in a host window (matches `CANVAS_COLOR` default `#0b0f14`).
pub const CANVAS_CLEAR: Color32F = Color32F::new(11.0 / 255.0, 15.0 / 255.0, 20.0 / 255.0, 1.0);

/// What a backend's framebuffer is: whether its rows run bottom-up (GL) and what the empty
/// Canvas is cleared to.
#[derive(Clone, Copy, Debug)]
pub struct RenderTarget {
    pub flip_y: bool,
    pub clear: Color32F,
    /// The compositor draws the pointer (`cursor`): a backend that owns the display.
    pub draw_cursor: bool,
}

impl Default for RenderTarget {
    fn default() -> Self {
        RenderTarget {
            flip_y: false,
            clear: Color32F::TRANSPARENT,
            draw_cursor: false,
        }
    }
}

/// F-RENDER-1: `OutputDamageTracker::new(phys_O, Scale(k_O), transform_O)`, the **untransformed**
/// physical mode; Smithay derives the element space `transform_size(phys_O) = view_O` itself.
/// `OutputDamageTracker::from_output` is not used because it ignores zoom.
pub fn damage_tracker(
    model: &OutputModel,
    view: &View,
    target: RenderTarget,
) -> OutputDamageTracker {
    let transform = match (target.flip_y, output_transform(model.transform)) {
        // a vertical flip of the framebuffer; the nested output is never rotated, so only the
        // normal transform needs composing
        (true, smithay::utils::Transform::Normal) => smithay::utils::Transform::Flipped180,
        (_, t) => t,
    };
    OutputDamageTracker::new(
        (model.phys.0 as i32, model.phys.1 as i32),
        Scale::from(view.k),
        transform,
    )
}

smithay::backend::renderer::element::render_elements! {
    /// What an output's frame is made of: surfaces at their canonical rects, the solid rects
    /// of the built-in arrow, and theme-rendered cursors (`cursor`).
    pub OutputElement<R> where R: ImportAll + ImportMem, R::TextureId: Send;
    Surface=SurfaceElement<R>,
    Solid=SolidColorRenderElement,
    NamedCursor=CanonicalRect<MemoryRenderBufferRenderElement<R>>,
}

/// An output's frame elements and the frame's `k`.
pub type OutputFrame<R> = (Vec<OutputElement<R>>, f64);

#[inline]
fn mark_phase(mark: &mut Option<&mut dyn FnMut(&'static str)>, name: &'static str) {
    if let Some(m) = mark.as_mut() {
        m(name);
    }
}

/// What an output's frame is made of, optionally including cursor elements.
pub fn output_elements_opt<R>(
    state: &mut WaylandState,
    renderer: &mut R,
    output: OutputId,
    include_cursor: bool,
) -> Result<OutputFrame<R>, RenderOutputError<R::Error>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    output_elements_marked(state, renderer, output, include_cursor, None)
}

/// Extra capacity for border pieces (up to 4 per distinct window run) so `elements` does not
/// reallocate mid-frame when borders are on.
fn border_element_capacity(border_width: i32, entries: &[FrameEntry]) -> usize {
    if border_width <= 0 || entries.is_empty() {
        return 0;
    }
    let runs = 1 + entries
        .windows(2)
        .filter(|w| w[0].element != w[1].element)
        .count();
    runs * 4
}

/// Same as `output_elements_opt`, calling `mark` at each stage when provided.
pub fn output_elements_marked<R>(
    state: &mut WaylandState,
    renderer: &mut R,
    output: OutputId,
    include_cursor: bool,
    mut mark: Option<&mut dyn FnMut(&'static str)>,
) -> Result<OutputFrame<R>, RenderOutputError<R::Error>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let mut entries = std::mem::take(&mut state.frame_entries);
    entries.clear();
    let result = (|| {
        let view = {
            let frame = state
                .core
                .render_list(output)
                .map_err(|_| RenderOutputError::NoFrame)?;
            entries.extend_from_slice(&frame.entries);
            frame.view
        };
        let fitted = crate::fitted::fills_the_view(&entries, &view)
            .filter(|w| state.fit_counts_as_fullscreen(*w, output));
        state.set_fitted_window(output, fitted);
        if let Some(window) = fitted {
            // nothing behind it can show: the window alone, so the GPU has nothing to draw
            entries.retain(|e| e.element == window);
        }
        let layers = state.core.layer_frame(output);
        let border_cap = border_element_capacity(state.border_width, &entries);
        let mut elements = Vec::with_capacity(
            entries.len() + border_cap + layers.above.len() + layers.below.len() + 4,
        );
        let timing = mark.is_some();
        let mut slowest: SlowestSurface = None;
        mark_phase(&mut mark, "frame list");
        // A fullscreen tearing game with a locked pointer owns raw mouse deltas; leave any stale
        // unhidden cursor off the cursor plane so direct scanout can flip asynchronously.
        let draw_cursor =
            include_cursor && !(state.tears(output) && state.pointer_locked_on(output));
        if draw_cursor {
            cursor_elements(state, renderer, output, view.k, &mut elements)
                .map_err(RenderOutputError::Renderer)?;
        }
        if state.capture_indicator.active(std::time::Instant::now())
            && !state.capture_mark_hidden(output)
        {
            elements.extend(
                capture_mark_rects(view.size, view.scale)
                    .into_iter()
                    .zip(&state.capture_indicator.ids)
                    .map(|((rect, color), id)| {
                        OutputElement::Solid(SolidColorRenderElement::new(
                            id.clone(),
                            rect,
                            CommitCounter::default(),
                            color,
                            Kind::Unspecified,
                        ))
                    }),
            );
        }
        mark_phase(&mut mark, "cursor");
        input_method_popups(state, renderer, &entries, view.k, &mut elements)
            .map_err(RenderOutputError::Renderer)?;
        push_layer_render_elements(
            renderer,
            &state.registry,
            &layers.above,
            view.k,
            timing.then_some(&mut slowest),
            &mut elements,
        )
        .map_err(RenderOutputError::Renderer)?;
        mark_phase(&mut mark, "layers above");
        state.rounding.clear();
        window_elements(
            state,
            renderer,
            &entries,
            view.k,
            view.scale,
            (i64::from(view.size.0), i64::from(view.size.1)),
            &mut elements,
            timing.then_some(&mut slowest),
        )
        .map_err(RenderOutputError::Renderer)?;
        mark_phase(&mut mark, "windows");
        if fitted.is_none() {
            push_layer_render_elements(
                renderer,
                &state.registry,
                &layers.below,
                view.k,
                timing.then_some(&mut slowest),
                &mut elements,
            )
            .map_err(RenderOutputError::Renderer)?;
        }
        drop_empty(&mut elements, &mut state.rounding, view.k);
        mark_phase(&mut mark, "layers below");
        if timing {
            state.note_slowest_surface(slowest);
        }
        Ok((elements, view.k))
    })();
    entries.clear();
    state.frame_entries = entries;
    result
}

/// The windows' elements, front to back: each window's surfaces, cut to its geometry
/// (CLIP_TO_GEOMETRY), with its border right behind them, in front of the windows behind it.
#[allow(clippy::too_many_arguments)]
fn window_elements<R>(
    state: &mut WaylandState,
    renderer: &mut R,
    entries: &[FrameEntry],
    k: f64,
    scale: f64,
    view: (i64, i64),
    elements: &mut Vec<OutputElement<R>>,
    mut slowest: Option<&mut SlowestSurface>,
) -> Result<(), R::Error>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    use infynitae_core::snapshot::SurfaceRole;
    // ProjectionFrame emits each window's surfaces consecutively, front to back (its popups
    // first); processing one contiguous run at a time avoids per-frame HashMap/HashSet
    // allocations and repeated per-window lookups.
    let mut start = 0;
    while start < entries.len() {
        let element = entries[start].element;
        let mut end = start + 1;
        while end < entries.len() && entries[end].element == element {
            end += 1;
        }
        let run = &entries[start..end];
        start = end;

        let full_or_fitted = state.core.fullscreen_of(element).is_some()
            || state.fitted_windows.values().any(|&w| w == element);
        let ft = state.is_element_transparent(element);
        let clip_enabled = state.clip_to_geometry && !full_or_fitted;
        let tree = state.core.stage().tree(element);
        let root_key = tree.and_then(|t| {
            t.surfaces
                .iter()
                .find(|s| matches!(s.role, SurfaceRole::Root))
                .map(|s| s.key)
        });
        let geom = tree.zip(root_key).and_then(|(t, rk)| {
            run.iter()
                .find(|e| e.surface == rk)
                .and_then(|e| geometry_rect_for_root(t, e))
        });
        let round = if state.window_corners > 0.0
            && state.corners_drawn
            && !full_or_fitted
            && let Some(g) = geom
        {
            run.iter().find(|e| e.size.w > 0).and_then(|e| {
                // logical px to output px as this window is drawn (zoom and screen scale together)
                let scale_k = (e.rect.x1 - e.rect.x0) as f64 / f64::from(e.size.w);
                let r = crate::corners::corner_radii(
                    (g.x0, g.y0, g.x1, g.y1),
                    view,
                    (f64::from(state.window_corners) * scale_k) as f32,
                );
                r.iter().any(|v| *v > 0.0).then_some(r)
            })
        } else {
            None
        };
        let round_window = round.and_then(|r| geom.map(|g| (r, physical_rect(&g))));

        let mut emitted_any = false;
        for entry in run {
            let Some(el) = timed(&mut slowest, entry.surface, || {
                surface_element(renderer, &state.registry, entry)
            })?
            else {
                continue;
            };
            let is_clipped = if root_key == Some(entry.surface) {
                true
            } else {
                tree.is_some_and(|t| clipped_surface_in_tree(t, entry.surface))
            };
            // a fullscreen window is shown whole: its surface is the screen, and a cut one could
            // not be scanned out
            let clip_rect = if clip_enabled && is_clipped {
                geom
            } else {
                None
            };
            let e = CanonicalRect::new_clipped(el, entry.rect, k, clip_rect, ft);
            // the window's own surfaces are cut to its rounded corners; its popups and menus are not
            if is_clipped && let Some((r, window)) = round_window {
                state.rounding.push((
                    elements.len(),
                    Rounding {
                        window,
                        radii: r,
                        border: None,
                    },
                ));
            }
            elements.push(OutputElement::Surface(e));
            emitted_any = true;
        }
        // border goes right behind the last of the window's surfaces: behind its own menus, which
        // may open over its edge, and in front of the windows behind it
        if emitted_any && !full_or_fitted {
            border_elements(state, geom, round, element, scale, elements);
        }
    }
    Ok(())
}

/// How a window is rounded this frame: its geometry in output pixels and each corner's radius
/// (top left, top right, bottom right, bottom left; 0 square).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rounding {
    pub window: Rectangle<i32, Physical>,
    pub radii: [f32; 4],
    /// For a border piece: its width and colour (the ring drawn just outside `window`).
    pub border: Option<(f32, smithay::backend::renderer::Color32F)>,
}

impl Rounding {
    pub fn is_round(&self) -> bool {
        self.radii.iter().any(|r| *r > 0.0)
    }
}

fn physical_rect(g: &PhysicalRect) -> Rectangle<i32, Physical> {
    let c = |v: i64| v.clamp(i64::from(i32::MIN / 2), i64::from(i32::MAX / 2)) as i32;
    Rectangle::new(
        (c(g.x0), c(g.y0)).into(),
        (c(g.x1 - g.x0), c(g.y1 - g.y0)).into(),
    )
}

/// A window's border (BORDER_WIDTH, logical px): four rects just outside its geometry, in the
/// active colour on the focused window. None for a window that draws its own decorations while
/// BORDER_IGNORE_CSD is on, or a fullscreen/fitted one (filtered by caller).
fn border_elements<R>(
    state: &mut WaylandState,
    geom: Option<PhysicalRect>,
    round: Option<[f32; 4]>,
    element: infynitae_core::stage::ElementId,
    scale: f64,
    out: &mut Vec<OutputElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    if state.border_width <= 0 || (state.border_ignore_csd && state.is_csd_element(element)) {
        return;
    }
    let Some(g) = geom else {
        return;
    };
    let w = (f64::from(state.border_width) * scale).round().max(1.0) as i64;
    let color = if state.core.focus().target() == Some(element) {
        state.border_active
    } else {
        state.border_inactive
    };
    // a new colour or corner shape is a new commit: without it the damage tracker keeps the old
    // border on screen
    let shape = round.unwrap_or([0.0; 4]);
    let (ids, commit) = match state.border_state.entry(element) {
        std::collections::hash_map::Entry::Occupied(mut o) => {
            let bs = o.get_mut();
            if bs.color != color || bs.shape != shape {
                bs.color = color;
                bs.shape = shape;
                bs.commit.increment();
            }
            (bs.ids.clone(), bs.commit)
        }
        std::collections::hash_map::Entry::Vacant(v) => {
            let bs = v.insert(crate::BorderState {
                ids: std::array::from_fn(|_| Id::new()),
                color,
                shape,
                commit: CommitCounter::default(),
            });
            (bs.ids.clone(), bs.commit)
        }
    };
    // top and bottom span the corners; left and right fit between them. Rounded, the top and
    // bottom also reach in by the radius, so each corner's curve lies inside one piece, which the
    // DRM backend draws as part of the ring (corners.rs)
    let reach = round.map_or(0, |r| r.iter().fold(0.0f32, |a, b| a.max(*b)).ceil() as i64);
    let sides = [
        (g.x0 - w, g.y0 - w, g.x1 + w, g.y0 + reach),
        (g.x0 - w, g.y1 - reach, g.x1 + w, g.y1 + w),
        (g.x0 - w, g.y0 + reach, g.x0, g.y1 - reach),
        (g.x1, g.y0 + reach, g.x1 + w, g.y1 - reach),
    ];
    let window = round.map(|_| physical_rect(&g));
    let limit = i64::from(i32::MAX / 2);
    for ((x0, y0, x1, y1), id) in sides.into_iter().zip(ids) {
        let (x0, y0) = (x0.clamp(-limit, limit), y0.clamp(-limit, limit));
        let (x1, y1) = (x1.clamp(-limit, limit), y1.clamp(-limit, limit));
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        if let (Some(r), Some(win)) = (round, window) {
            state.rounding.push((
                out.len(),
                Rounding {
                    window: win,
                    radii: r,
                    border: Some((w as f32, color)),
                },
            ));
        }
        out.push(OutputElement::Solid(SolidColorRenderElement::new(
            id,
            Rectangle::new(
                (x0 as i32, y0 as i32).into(),
                ((x1 - x0) as i32, (y1 - y0) as i32).into(),
            ),
            commit,
            color,
            Kind::Unspecified,
        )));
    }
}

/// The capture indicator (`capture_indicator`) on a view of `size` physical px at `scale`: a
/// small red dot in the top right corner (6 logical px, 8 px from the edges).
pub fn capture_mark_rects(
    size: (u32, u32),
    scale: f64,
) -> [(Rectangle<i32, Physical>, Color32F); 1] {
    let px = |v: f64| (v * scale).round().max(1.0) as i32;
    let (dot, margin) = (px(6.0), px(8.0));
    [(
        Rectangle::new(
            (size.0 as i32 - margin - dot, margin).into(),
            (dot, dot).into(),
        ),
        Color32F::new(0.9, 0.1, 0.1, 1.0),
    )]
}

/// Leaves out elements that cover no pixel (a 1-pixel subsurface zoomed out rounds to 0 wide).
/// They draw nothing, but the damage tracker counts a 0-wide rectangle as on screen, and its
/// damage became a 0-wide damage clip for which the kernel refused the page flip (owner,
/// 2026-10-25: "invalid damage clip 1126 720 1126 747", the screen frozen while Discord's
/// updater showed).
fn drop_empty<R>(
    elements: &mut Vec<OutputElement<R>>,
    rounding: &mut Vec<(usize, Rounding)>,
    k: f64,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let scale = Scale::from(k);
    if rounding.is_empty() {
        elements.retain(|e| !e.geometry(scale).is_empty());
        return;
    }
    let mut r_in = 0usize;
    let mut r_out = 0usize;
    let mut e_out = 0usize;
    let len = elements.len();
    for e_in in 0..len {
        let keep = !elements[e_in].geometry(scale).is_empty();
        let has_round = r_in < rounding.len() && rounding[r_in].0 == e_in;
        if keep {
            if e_out != e_in {
                elements.swap(e_out, e_in);
            }
            if has_round {
                rounding[r_out] = (e_out, rounding[r_in].1);
                r_out += 1;
            }
            e_out += 1;
        }
        if has_round {
            r_in += 1;
        }
    }
    elements.truncate(e_out);
    rounding.truncate(r_out);
}

/// A window alone for a capture of it (window sharing): its surfaces at zoom 1 and the capture
/// scale, the frame's `k` and its size in px (`Core::window_frame`). `None` when the window
/// cannot be captured now: unmapped, no size, private, or the session locked (checked again
/// here, when it is drawn: a capture queued just before the lock is not drawn).
#[allow(clippy::type_complexity)]
pub fn window_capture_elements<R>(
    state: &WaylandState,
    renderer: &mut R,
    window: infynitae_core::stage::ElementId,
) -> Result<Option<(Vec<SurfaceElement<R>>, f64, (i32, i32))>, R::Error>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    // a capture asked for just before the lock (or before the window was made private) is drawn
    // after it: nothing of the window then
    if state.is_locked() || state.is_element_private(window) {
        return Ok(None);
    }
    let Some(frame) = state
        .core
        .window_frame(window, state.window_capture_scale())
    else {
        return Ok(None);
    };
    let k = frame.view.k;
    let size = (frame.view.size.0 as i32, frame.view.size.1 as i32);
    let elements = render_elements(renderer, &state.registry, &frame.entries, k)?
        .into_iter()
        .map(|(_, e)| e)
        .collect();
    Ok(Some((elements, k, size)))
}

/// One frame's elements for screencopy, excluding any private window and private layer surface
/// (hidden from screenshots/screenshares).
pub fn output_elements_screencopy<R>(
    state: &mut WaylandState,
    renderer: &mut R,
    output: OutputId,
    include_cursor: bool,
) -> Result<OutputFrame<R>, RenderOutputError<R::Error>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let mut entries = std::mem::take(&mut state.frame_entries);
    entries.clear();
    let result = (|| {
        let view = {
            let frame = state
                .core
                .render_list(output)
                .map_err(|_| RenderOutputError::NoFrame)?;
            entries.extend_from_slice(&frame.entries);
            frame.view
        };
        let mut last_elem = None;
        let mut last_private = false;
        entries.retain(|e| {
            if last_elem != Some(e.element) {
                last_elem = Some(e.element);
                last_private = state.is_element_private(e.element);
            }
            !last_private
        });
        // a window filling the screen hides what is behind it: a capture need not draw that either
        // (a private window that fills it was left out above, and then what is behind it shows)
        let fitted_hides_below = state
            .fitted_window(output)
            .is_some_and(|w| entries.first().is_some_and(|e| e.element == w));
        if fitted_hides_below && let Some(window) = state.fitted_window(output) {
            entries.retain(|e| e.element == window);
        }
        let mut layers = state.core.layer_frame(output);
        // a private layer surface (private apps' notifications) is left out as a private window is
        layers.above.retain(|e| !state.is_layer_private(e.layer));
        layers.below.retain(|e| !state.is_layer_private(e.layer));
        let border_cap = border_element_capacity(state.border_width, &entries);
        let mut elements = Vec::with_capacity(
            entries.len() + border_cap + layers.above.len() + layers.below.len() + 2,
        );
        if include_cursor {
            cursor_elements(state, renderer, output, view.k, &mut elements)
                .map_err(RenderOutputError::Renderer)?;
        }
        push_layer_render_elements(
            renderer,
            &state.registry,
            &layers.above,
            view.k,
            None,
            &mut elements,
        )
        .map_err(RenderOutputError::Renderer)?;
        state.rounding.clear();
        window_elements(
            state,
            renderer,
            &entries,
            view.k,
            view.scale,
            (i64::from(view.size.0), i64::from(view.size.1)),
            &mut elements,
            None,
        )
        .map_err(RenderOutputError::Renderer)?;
        if !fitted_hides_below {
            push_layer_render_elements(
                renderer,
                &state.registry,
                &layers.below,
                view.k,
                None,
                &mut elements,
            )
            .map_err(RenderOutputError::Renderer)?;
        }
        drop_empty(&mut elements, &mut state.rounding, view.k);
        Ok((elements, view.k))
    })();
    entries.clear();
    state.frame_entries = entries;
    result
}

/// One frame's elements for `output`, front to back: the cursor (when the target draws it),
/// overlay and top layers, the Canvas from Core's render list (recorded as the output's
/// ProjectionFrame), bottom and background layers (L2); and the frame's `k`.
pub fn output_elements<R>(
    state: &mut WaylandState,
    renderer: &mut R,
    output: OutputId,
) -> Result<OutputFrame<R>, RenderOutputError<R::Error>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    output_elements_opt(state, renderer, output, state.target.draw_cursor)
}

/// Like `output_elements`, calling `mark` at each element-building stage when provided.
pub fn output_elements_with_marks<R>(
    state: &mut WaylandState,
    renderer: &mut R,
    output: OutputId,
    mark: Option<&mut dyn FnMut(&'static str)>,
) -> Result<OutputFrame<R>, RenderOutputError<R::Error>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    output_elements_marked(state, renderer, output, state.target.draw_cursor, mark)
}

/// While the session is locked (`lock`): the output's frame is only its lock surface, over the
/// whole output, or nothing (drawn over [`LOCKED_CLEAR`]). `None` when not locked.
pub fn lock_elements<R>(
    state: &WaylandState,
    renderer: &mut R,
    output: OutputId,
) -> Result<Option<OutputFrame<R>>, R::Error>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    if !state.is_locked() {
        return Ok(None);
    }
    let k = state.core.view(output).map_or(1.0, |v| v.k);
    let mut elements = Vec::new();
    if let (Some(surface), Some((w, h))) =
        (state.lock_surface(output), state.output_mode_size(output))
    {
        let el = with_states(&surface, |states| {
            WaylandSurfaceRenderElement::from_surface(
                renderer,
                &surface,
                states,
                smithay::utils::Point::<f64, Physical>::from((0.0, 0.0)),
                1.0,
                Kind::Unspecified,
            )
        })?;
        if let Some(el) = el {
            let rect = PhysicalRect {
                x0: 0,
                y0: 0,
                x1: i64::from(w),
                y1: i64::from(h),
            };
            elements.push(OutputElement::Surface(CanonicalRect::new(el, rect, k)));
        }
    }
    Ok(Some((elements, k)))
}

/// What a locked output is cleared to: no window may show through.
pub const LOCKED_CLEAR: smithay::backend::renderer::Color32F =
    smithay::backend::renderer::Color32F::new(0.0, 0.0, 0.0, 1.0);

/// One frame of an output through its damage tracker: [`output_elements`] →
/// `OutputDamageTracker::render_output`. Returns the damage, or `None` when nothing changed.
pub fn render_output<R>(
    state: &mut WaylandState,
    renderer: &mut R,
    framebuffer: &mut R::Framebuffer<'_>,
    output: OutputId,
    age: usize,
) -> Result<Option<Damage>, RenderOutputError<R::Error>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let (elements, k) = output_elements(state, renderer, output)?;
    let view = state.core.view(output).ok_or(RenderOutputError::NoFrame)?;
    // borrowed, not cloned: the model's key owns strings, and it is read only for a rebuild
    let model = state
        .core
        .output(output)
        .ok_or(RenderOutputError::NoFrame)?;
    let handle = state
        .outputs
        .iter_mut()
        .find(|h| h.id == output)
        .ok_or(RenderOutputError::NoFrame)?;
    // C12.F15.4: the tracker computes damage and opaque regions at its Scale(k); a frame at
    // another k (a fit, a restore, a presentation) rebuilds it before rendering
    if handle.tracker_k != k {
        handle.tracker = damage_tracker(model, &view, state.target);
        handle.tracker_k = k;
    }
    let result = handle
        .tracker
        .render_output(renderer, framebuffer, age, &elements, state.target.clear)
        .map_err(|e| match e {
            smithay::backend::renderer::damage::Error::Rendering(e) => {
                RenderOutputError::Renderer(e)
            }
            smithay::backend::renderer::damage::Error::OutputNoMode(_) => {
                RenderOutputError::NoFrame
            }
        })?;
    Ok(result.damage.cloned())
}

// ------------------------------------------------------------------ cursor (T8, 2026-10-22)

/// The built-in arrow, one row per entry: the outline covers `[0, row + 1)`, the fill
/// `[1, row)` — a right triangle with its tip at the hotspot, each row's fill in front of
/// its outline.
pub fn arrow_rects(at: (i32, i32), unit: i32) -> Vec<(bool, Rectangle<i32, Physical>)> {
    let mut out = Vec::with_capacity(2 * crate::cursor::ARROW_ROWS as usize);
    for row in 0..crate::cursor::ARROW_ROWS {
        let y = at.1 + row * unit;
        if row >= 2 {
            out.push((
                true,
                Rectangle::new((at.0 + unit, y).into(), ((row - 1) * unit, unit).into()),
            ));
        }
        out.push((
            false,
            Rectangle::new((at.0, y).into(), ((row + 1) * unit, unit).into()),
        ));
    }
    out
}

/// The input method's popups (the candidate list), each under the text cursor of the window it
/// types into, scaled like that window: the cursor rectangle and the popup's size are in the
/// window's surface coordinates, which its entry maps to the frame (`entries`, this frame's).
/// A popup whose window is not in the frame is not drawn.
pub(crate) fn input_method_popups<R>(
    state: &WaylandState,
    renderer: &mut R,
    entries: &[FrameEntry],
    k: f64,
    out: &mut Vec<OutputElement<R>>,
) -> Result<(), R::Error>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    for popup in &state.input_method.popups {
        let surface = popup.wl_surface();
        if !surface.is_alive() {
            continue;
        }
        let Some(parent) = popup.get_parent() else {
            continue;
        };
        let Some(key) = state.registry.key(&parent.surface) else {
            continue;
        };
        let Some(e) = entries.iter().find(|e| e.surface == key) else {
            continue;
        };
        let (pw, ph) = (f64::from(e.size.w), f64::from(e.size.h));
        if pw <= 0.0 || ph <= 0.0 {
            continue;
        }
        let sx = (e.rect.x1 - e.rect.x0) as f64 / pw;
        let sy = (e.rect.y1 - e.rect.y0) as f64 / ph;
        let size = with_states(surface, |states| {
            states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .and_then(|d| d.lock().unwrap_or_else(|e| e.into_inner()).view())
                .map(|v| v.dst)
                .unwrap_or_default()
        });
        let cursor = popup.text_input_rectangle();
        let x0 = e.rect.x0 + (f64::from(cursor.loc.x) * sx).round() as i64;
        let y0 = e.rect.y0 + (f64::from(cursor.loc.y + cursor.size.h) * sy).round() as i64;
        let rect = PhysicalRect {
            x0,
            y0,
            x1: x0 + (f64::from(size.w) * sx).round() as i64,
            y1: y0 + (f64::from(size.h) * sy).round() as i64,
        };
        let el = with_states(surface, |states| {
            WaylandSurfaceRenderElement::from_surface(
                renderer,
                surface,
                states,
                Point::from((x0 as f64, y0 as f64)),
                1.0,
                Kind::Unspecified,
            )
        })?;
        if let Some(el) = el {
            out.push(OutputElement::Surface(CanonicalRect::new(el, rect, k)));
        }
    }
    Ok(())
}

/// The cursor's elements on `output` (front-most first), when the pointer is on it.
pub(crate) fn cursor_elements<R>(
    state: &WaylandState,
    renderer: &mut R,
    output: OutputId,
    k: f64,
    out: &mut Vec<OutputElement<R>>,
) -> Result<(), R::Error>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let default_status = CursorImageStatus::default_named();
    let (p, cursor_status) = match state.tablet_cursor(output) {
        crate::pointer::TabletCursor::OnOutput { p, status } => {
            (p, status.unwrap_or(&default_status))
        }
        crate::pointer::TabletCursor::OnOtherOutput => return Ok(()),
        crate::pointer::TabletCursor::Inactive => {
            let PointerState::Located { output: o, p } = state.core.pointer() else {
                return Ok(());
            };
            if o != output {
                return Ok(());
            }
            (p, &state.cursor)
        }
    };
    let Some(scale) = state.core.output(output).map(|m| m.scale) else {
        return Ok(());
    };
    let px = |v: f64| (v * scale).round() as i32;
    cursor_image_elements(state, renderer, cursor_status, p, scale, k, out)?;
    // the icon of a drag the client holds, under the cursor, moved by its attach offsets
    if let Some(icon) = state.drag_icon.as_ref().filter(|i| i.surface.is_alive()) {
        let size = with_states(&icon.surface, |states| {
            states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .and_then(|d| d.lock().unwrap_or_else(|e| e.into_inner()).view())
                .map(|v| v.dst)
                .unwrap_or_default()
        });
        let x0 = px(p.0 + f64::from(icon.offset.0));
        let y0 = px(p.1 + f64::from(icon.offset.1));
        let rect = PhysicalRect {
            x0: i64::from(x0),
            y0: i64::from(y0),
            x1: i64::from(x0 + px(f64::from(size.w))),
            y1: i64::from(y0 + px(f64::from(size.h))),
        };
        let el = with_states(&icon.surface, |states| {
            WaylandSurfaceRenderElement::from_surface(
                renderer,
                &icon.surface,
                states,
                Point::from((f64::from(x0), f64::from(y0))),
                1.0,
                Kind::Unspecified,
            )
        })?;
        if let Some(el) = el {
            out.push(OutputElement::Surface(CanonicalRect::new(el, rect, k)));
        }
    }
    Ok(())
}

/// The cursor image's element at `p` (output logical), front-most first.
fn cursor_image_elements<R>(
    state: &WaylandState,
    renderer: &mut R,
    cursor_status: &CursorImageStatus,
    p: (f64, f64),
    scale: f64,
    k: f64,
    out: &mut Vec<OutputElement<R>>,
) -> Result<(), R::Error>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    let px = |v: f64| (v * scale).round() as i32;
    match cursor_status {
        CursorImageStatus::Hidden => {}
        CursorImageStatus::Named(icon) if icon.name() == "none" => {}
        CursorImageStatus::Surface(surface) if surface.is_alive() => {
            let (hotspot, size) = with_states(surface, |states| {
                let hotspot = states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .map(|d| d.lock().unwrap_or_else(|e| e.into_inner()).hotspot)
                    .unwrap_or_default();
                let size = states
                    .data_map
                    .get::<RendererSurfaceStateUserData>()
                    .and_then(|d| d.lock().unwrap_or_else(|e| e.into_inner()).view())
                    .map(|v| v.dst)
                    .unwrap_or_default();
                (hotspot, size)
            });
            let x0 = px(p.0 - f64::from(hotspot.x));
            let y0 = px(p.1 - f64::from(hotspot.y));
            let rect = PhysicalRect {
                x0: i64::from(x0),
                y0: i64::from(y0),
                x1: i64::from(x0 + px(f64::from(size.w))),
                y1: i64::from(y0 + px(f64::from(size.h))),
            };
            let el = with_states(surface, |states| {
                WaylandSurfaceRenderElement::from_surface(
                    renderer,
                    surface,
                    states,
                    Point::from((f64::from(x0), f64::from(y0))),
                    1.0,
                    Kind::Cursor,
                )
            })?;
            if let Some(el) = el {
                out.push(OutputElement::Surface(CanonicalRect::new(el, rect, k)));
            }
        }
        // a named cursor, or a cursor surface that is gone: the theme's image, or fallback arrow
        _ => {
            let icon_name = match cursor_status {
                CursorImageStatus::Named(icon) => icon.name(),
                _ => "default",
            };
            let loaded = state.cursor_image_for_scale(icon_name, scale);
            if let Some(img) = loaded {
                let x0 = px(p.0) - img.xhot;
                let y0 = px(p.1) - img.yhot;
                let rect = PhysicalRect {
                    x0: i64::from(x0),
                    y0: i64::from(y0),
                    x1: i64::from(x0 + img.width),
                    y1: i64::from(y0 + img.height),
                };
                let el = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    Point::from((f64::from(x0), f64::from(y0))),
                    &img.buffer,
                    None,
                    None,
                    None,
                    Kind::Cursor,
                )?;
                out.push(OutputElement::NamedCursor(CanonicalRect::new(el, rect, k)));
            } else {
                let unit = scale.round().max(1.0) as i32;
                let (mut fill, mut outline) = (state.arrow.fill.iter(), state.arrow.outline.iter());
                for (is_fill, rect) in arrow_rects((px(p.0), px(p.1)), unit) {
                    let (id, color) = if is_fill {
                        (fill.next(), Color32F::new(1.0, 1.0, 1.0, 1.0))
                    } else {
                        (outline.next(), Color32F::new(0.0, 0.0, 0.0, 1.0))
                    };
                    if let Some(id) = id {
                        out.push(OutputElement::Solid(SolidColorRenderElement::new(
                            id.clone(),
                            rect,
                            CommitCounter::default(),
                            color,
                            Kind::Unspecified,
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Damage of one frame, in the output's element (view) space.
pub type Damage = Vec<Rectangle<i32, Physical>>;

#[derive(Debug)]
pub enum RenderOutputError<E> {
    /// The output is not connected or has no view.
    NoFrame,
    Renderer(E),
}

pub fn hint_to_local_point(location: GlobalPoint) -> LocalPoint {
    LocalPoint {
        x: location.x as i32,
        y: location.y as i32,
    }
}

pub(crate) fn convert_region(
    attrs: &smithay::wayland::compositor::RegionAttributes,
) -> Option<LocalRect> {
    let mut min_x = i64::MAX;
    let mut min_y = i64::MAX;
    let mut max_x = i64::MIN;
    let mut max_y = i64::MIN;
    let mut any = false;
    for (kind, r) in &attrs.rects {
        if matches!(kind, smithay::wayland::compositor::RectangleKind::Add) {
            any = true;
            let rx = r.loc.x as i64;
            let ry = r.loc.y as i64;
            let rw = r.size.w as i64;
            let rh = r.size.h as i64;
            min_x = min_x.min(rx);
            min_y = min_y.min(ry);
            max_x = max_x.max(rx.saturating_add(rw));
            max_y = max_y.max(ry.saturating_add(rh));
        }
    }
    if any && max_x > min_x && max_y > min_y {
        let x = min_x.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let y = min_y.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        let w = (max_x - min_x).clamp(0, i32::MAX as i64) as i32;
        let h = (max_y - min_y).clamp(0, i32::MAX as i64) as i32;
        if w > 0 && h > 0 {
            Some(LocalRect {
                loc: LocalPoint { x, y },
                size: LocalSize { w, h },
            })
        } else {
            None
        }
    } else {
        None
    }
}

/// Sends an element's hint to every surface of its tree: the root tree and each popup tree, the
/// set the snapshot reports to Core and `s_max(E)` ranges over (F-SCALE-2).
pub fn send_preferred_scale_to_window(
    window: &smithay::desktop::Window,
    scale_120: u32,
    integer_scale: u32,
) {
    window.with_surfaces(|surface, states| {
        send_preferred_scale(surface, states, scale_120, integer_scale);
    });
}

/// Sends a hint to `root` and the subsurfaces below it: a subtree that joined an element.
pub(crate) fn send_preferred_scale_to_tree(
    root: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    scale_120: u32,
    integer_scale: u32,
) {
    smithay::desktop::utils::with_surfaces_surface_tree(root, |surface, states| {
        send_preferred_scale(surface, states, scale_120, integer_scale);
    });
}

/// `wp_fractional_scale_v1.preferred_scale` and `wl_surface.preferred_buffer_scale` for one
/// surface; Smithay sends each only when it differs from what the surface was last told.
///
/// Dispatch safety: `states` is the `SurfaceData` the traversal hands out while it holds the
/// surface's lock. A `with_states` call for the same surface here would deadlock.
fn send_preferred_scale(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    states: &smithay::wayland::compositor::SurfaceData,
    scale_120: u32,
    integer_scale: u32,
) {
    smithay::wayland::fractional_scale::with_fractional_scale(states, |fs| {
        fs.set_preferred_scale(scale_120 as f64 / 120.0);
    });
    smithay::wayland::compositor::send_surface_state(
        surface,
        states,
        integer_scale as i32,
        smithay::utils::Transform::Normal,
    );
}

/// A consumer's capture state unused this long is dropped (its session or client is gone).
const CONSUMER_TTL: std::time::Duration = std::time::Duration::from_secs(60);

struct ConsumerTracker {
    tracker: OutputDamageTracker,
    size: (i32, i32),
    scale: f64,
    transform: smithay::utils::Transform,
    used: std::time::Instant,
}

/// What changed for each consumer since its last capture (`OutputDamageTracker` per consumer),
/// by any key (a [`Consumer`](crate::screencopy::Consumer); a number in the tests).
pub struct CaptureDamage<K = crate::screencopy::Consumer> {
    trackers: std::collections::HashMap<K, ConsumerTracker>,
}

impl<K> Default for CaptureDamage<K> {
    fn default() -> Self {
        Self {
            trackers: std::collections::HashMap::new(),
        }
    }
}

impl<K: std::hash::Hash + Eq + Clone> CaptureDamage<K> {
    /// The damage of `elements` (a `size` px frame at scale `k`, drawn through `transform`) since
    /// `consumer`'s last capture, as rectangles in the frame's px: the whole frame for its first
    /// capture or after a size or scale change, `None` when nothing changed (the capture waits).
    pub fn damage<E: smithay::backend::renderer::element::Element>(
        &mut self,
        consumer: &K,
        size: (i32, i32),
        k: f64,
        transform: smithay::utils::Transform,
        elements: &[E],
        now: std::time::Instant,
    ) -> Option<Vec<(i32, i32, i32, i32)>> {
        self.trackers
            .retain(|_, t| now.duration_since(t.used) < CONSUMER_TTL);
        let fresh = !matches!(
            self.trackers.get(consumer),
            Some(t) if t.size == size && t.scale == k && t.transform == transform
        );
        if fresh {
            self.trackers.insert(
                consumer.clone(),
                ConsumerTracker {
                    tracker: OutputDamageTracker::new(
                        size,
                        smithay::utils::Scale::from(k),
                        transform,
                    ),
                    size,
                    scale: k,
                    transform,
                    used: now,
                },
            );
        }
        let entry = self.trackers.get_mut(consumer)?;
        entry.used = now;
        let damage = entry.tracker.damage_output(1, elements).ok()?.0.cloned();
        if fresh {
            return Some(vec![(0, 0, size.0, size.1)]);
        }
        let rects: Vec<_> = damage
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.loc.x, r.loc.y, r.size.w, r.size.h))
            .filter(|r| r.2 > 0 && r.3 > 0)
            .collect();
        (!rects.is_empty()).then_some(rects)
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::*;

    /// The arrow's tip is the hotspot; its fill never covers the outline's left column or the
    /// diagonal; 13 outline rows and 11 fill rows; scaled by whole units.
    #[test]
    fn the_arrow_has_its_tip_at_the_hotspot() {
        let r = arrow_rects((100, 50), 1);
        assert_eq!(r.iter().filter(|(f, _)| !f).count(), 13);
        assert_eq!(r.iter().filter(|(f, _)| *f).count(), 11);
        let tip = r.iter().find(|(f, _)| !f).unwrap().1;
        assert_eq!(tip, Rectangle::new((100, 50).into(), (1, 1).into()));
        for (fill, rect) in &r {
            if *fill {
                assert!(rect.loc.x > 100);
                let row = rect.loc.y - 50;
                assert!(rect.loc.x + rect.size.w < 100 + row + 1);
            }
        }
        let big = arrow_rects((0, 0), 2);
        assert_eq!(
            big.last().unwrap().1,
            Rectangle::new((0, 24).into(), (26, 2).into())
        );
    }

    #[test]
    fn convert_region_handles_overflow_and_clamps() {
        use smithay::wayland::compositor::{RectangleKind, RegionAttributes};
        let mut attrs = RegionAttributes::default();
        attrs.rects.push((
            RectangleKind::Add,
            Rectangle::new((i32::MAX - 10, 10).into(), (100, 50).into()),
        ));
        let rect = convert_region(&attrs).expect("region should be valid");
        assert_eq!(rect.loc.x, i32::MAX - 10);
        assert_eq!(rect.loc.y, 10);
        assert!(rect.size.w > 0);
        assert_eq!(rect.size.h, 50);

        let mut attrs2 = RegionAttributes::default();
        attrs2.rects.push((
            RectangleKind::Add,
            Rectangle::new((10, i32::MAX - 20).into(), (50, 100).into()),
        ));
        let rect2 = convert_region(&attrs2).expect("region should be valid");
        assert_eq!(rect2.loc.y, i32::MAX - 20);
        assert!(rect2.size.h > 0);

        let mut attrs3 = RegionAttributes::default();
        attrs3.rects.push((
            RectangleKind::Add,
            Rectangle::new((i32::MIN, i32::MIN).into(), (i32::MAX, i32::MAX).into()),
        ));
        let rect3 = convert_region(&attrs3).expect("region should be valid");
        assert_eq!(rect3.loc.x, i32::MIN);
        assert_eq!(rect3.loc.y, i32::MIN);
        assert_eq!(rect3.size.w, i32::MAX);
        assert_eq!(rect3.size.h, i32::MAX);
    }

    #[test]
    fn canvas_clear_matches_default_canvas_color() {
        let default_cfg = crate::parse_color_hex("#0b0f14").unwrap();
        assert_eq!(CANVAS_CLEAR, default_cfg);
        assert_eq!(CANVAS_CLEAR.a(), 1.0);
    }

    #[test]
    fn mark_phase_skips_when_none_and_records_when_some() {
        let mut seen: Vec<&'static str> = Vec::new();
        let mut none: Option<&mut dyn FnMut(&'static str)> = None;
        mark_phase(&mut none, "cursor");
        assert!(seen.is_empty());

        {
            let mut push = |name: &'static str| seen.push(name);
            let mut some: Option<&mut dyn FnMut(&'static str)> = Some(&mut push);
            mark_phase(&mut some, "cursor");
            mark_phase(&mut some, "windows");
        }
        assert_eq!(seen, ["cursor", "windows"]);
    }
}
