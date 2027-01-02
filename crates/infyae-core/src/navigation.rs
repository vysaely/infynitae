//! The only module that may mutate cameras (INV-CAMERA-1, C1.5).
//!
//! Cameras are created, bound, and unbound through the output-lifecycle entries (M5).
//! Binding precedence follows remembered-and-unbound → persisted (no collision) → default, 1:1
//! (INV-CAMERA-3). Supports direct-manipulation pan (F-PAN-1), one-shot viewport fit (F-FIT-1),
//! and restore with a bounded navigation history (OBJ-30, INV-CAMERA-5 as amended by C12.F16).

use crate::authority::Authorized;
use crate::geom::{CANVAS_LIMIT_PX, CanvasPoint, CanvasPos, Q16_ONE, ZOOM_MAX, ZOOM_MIN, q16};
use crate::output::{OutputId, OutputKey};
use std::time::Duration;

/// Exponential decay to 95% (`-ln(0.05)`): `1 - exp(-3 * tau / tau) ≈ 0.95`.
const LN_20: f64 = 2.995_732_273_553_991;
/// Extra wheel/touchpad coast fraction in `ZoomFeel::Floaty`.
const FLOATY_MOMENTUM_GAIN: f64 = 0.18;
/// Decay time constant (seconds) for `ZoomFeel::Floaty` momentum.
const FLOATY_MOMENTUM_TAU_S: f64 = 0.045;
const LN_ZOOM_SETTLE_EPS: f64 = 3e-5;
const CENTER_SETTLE_EPS_PX: f64 = 0.01;
const VELOCITY_SETTLE_EPS: f64 = 1e-4;
/// Natural angular frequency ω (rad/s) for critically-damped `ZoomFeel::Spring`
/// (reaches 95% in ~198 ms with zero overshoot and smooth velocity continuity).
const SPRING_OMEGA: f64 = 24.0;
const CENTER_VELOCITY_SETTLE_EPS_PX_S: f64 = 0.5;

/// Camera zoom glide feel (`ZOOM_FEEL`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ZoomFeel {
    /// Immediate camera writes with no animation.
    #[default]
    Instant,
    /// Exponential glide reaching 95% in about 100 ms.
    Quick,
    /// Exponential glide reaching 95% in about 165 ms (150-180 ms).
    Smooth,
    /// Exponential glide reaching 95% in about 300 ms, plus decaying wheel momentum.
    Floaty,
    /// Critically-damped analytical spring with interruptible velocity continuity (~200 ms to 95%).
    Spring,
}

impl ZoomFeel {
    /// Parses a `ZOOM_FEEL` config value, defaulting unrecognized values to `Instant`.
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "quick" => Self::Quick,
            "smooth" => Self::Smooth,
            "floaty" => Self::Floaty,
            "spring" => Self::Spring,
            _ => Self::Instant,
        }
    }

    /// Time constant τ in seconds (`None` for `Instant`), where `t_95% = τ · ln(20)`.
    pub const fn tau_secs(self) -> Option<f64> {
        match self {
            Self::Instant => None,
            Self::Quick => Some(0.100 / LN_20),
            Self::Smooth => Some(0.165 / LN_20),
            Self::Floaty => Some(0.300 / LN_20),
            Self::Spring => Some(1.0 / SPRING_OMEGA),
        }
    }
}

/// Exact analytical step of a critically-damped spring (`x'' + 2ω x' + ω²(x - target) = 0`).
/// Unconditionally stable for any `dt >= 0` with zero overshoot from rest.
fn step_critically_damped_spring(
    pos: f64,
    vel: f64,
    target: f64,
    omega: f64,
    dt: f64,
) -> (f64, f64) {
    let x0 = pos - target;
    let c1 = x0;
    let c2 = vel + omega * x0;
    let decay = (-omega * dt).exp();
    let next_x = (c1 + c2 * dt) * decay;
    let next_v = (vel - omega * c2 * dt) * decay;
    (target + next_x, next_v)
}

#[derive(Clone, Copy, Debug)]
struct ZoomAnchor {
    /// Logical pointer offset relative to output center (`p - extent / 2`).
    pointer_rel: (f64, f64),
    /// Exact unrounded canvas point under `pointer_rel`.
    canvas_point: (f64, f64),
}

#[derive(Clone, Debug)]
struct ZoomGlide {
    feel: ZoomFeel,
    center: (f64, f64),
    ln_zoom: f64,
    target_center: (f64, f64),
    target_ln_zoom: f64,
    /// Verbatim target for unanchored glides (`fit`, `jump`, `restore`), written on settle.
    exact_target: Option<CameraValue>,
    anchor: Option<ZoomAnchor>,
    ln_velocity: f64,
    center_velocity: (f64, f64),
    primed: bool,
}

impl ZoomGlide {
    fn current_zoom(&self) -> f64 {
        self.ln_zoom.exp().clamp(ZOOM_MIN, ZOOM_MAX)
    }

    fn target_value(&self) -> CameraValue {
        if let Some(exact) = self.exact_target {
            return exact;
        }
        let zoom = self.target_ln_zoom.exp().clamp(ZOOM_MIN, ZOOM_MAX);
        CameraValue {
            center: canvas_pos_from_f64(self.target_center.0, self.target_center.1),
            zoom,
        }
    }
}

fn canvas_pos_from_f64(x: f64, y: f64) -> CanvasPos {
    let limit = CANVAS_LIMIT_PX * Q16_ONE;
    CanvasPos {
        x: q16(x).clamp(-limit, limit),
        y: q16(y).clamp(-limit, limit),
    }
}

fn canvas_pos_to_f64(c: CanvasPos) -> (f64, f64) {
    (c.x as f64 / Q16_ONE as f64, c.y as f64 / Q16_ONE as f64)
}

#[derive(Debug)]
struct Camera {
    center: CanvasPos,
    zoom: f64,
    /// The `OutputKey` the camera is remembered under (cameras survive outputs).
    key: OutputKey,
    /// 1:1 binding (INV-CAMERA-3): a camera is bound to at most one output.
    bound: Option<OutputId>,
    /// OBJ-30: the values before the fits of the current binding; emptied at unbinding (C12.F16).
    history: NavigationHistory,
    glide: Option<ZoomGlide>,
    last_frame_tick: Option<Duration>,
}

/// A camera's value, as stored: the centre in Q16 and the zoom. An OBJ-30 entry is a copy of one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraValue {
    pub center: CanvasPos,
    pub zoom: f64,
}

/// OBJ-30's capacity: entries per bound camera, i.e. per output (C12.F16).
pub const HISTORY_CAPACITY: usize = 256;

/// OBJ-30 (C12.F16): a bounded stack of exact prior camera values — a fixed ring of
/// [`HISTORY_CAPACITY`] entries, reserved at most once per binding at its first fit and never
/// grown; at capacity a push overwrites the oldest entry in place. An empty history holds no
/// storage. Written only through [`CameraSet`]'s fit, restore and unbinding.
#[derive(Debug, Default)]
pub struct NavigationHistory {
    ring: Option<Box<[CameraValue; HISTORY_CAPACITY]>>,
    /// Index of the oldest entry.
    head: usize,
    len: usize,
}

impl NavigationHistory {
    /// Retains `v` as the newest entry; when full, the oldest is evicted first.
    fn push(&mut self, v: CameraValue) {
        let ring = self
            .ring
            .get_or_insert_with(|| Box::new([v; HISTORY_CAPACITY]));
        if self.len == HISTORY_CAPACITY {
            ring[self.head] = v;
            self.head = (self.head + 1) % HISTORY_CAPACITY;
        } else {
            ring[(self.head + self.len) % HISTORY_CAPACITY] = v;
            self.len += 1;
        }
    }

    /// Removes and returns the newest entry.
    fn pop(&mut self) -> Option<CameraValue> {
        let ring = self.ring.as_ref()?;
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        Some(ring[(self.head + self.len) % HISTORY_CAPACITY])
    }

    /// The binding ended: every entry and the storage go.
    fn clear(&mut self) {
        *self = NavigationHistory::default();
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The entries the storage can hold: [`HISTORY_CAPACITY`] once reserved, else 0.
    pub fn reserved(&self) -> usize {
        if self.ring.is_some() {
            HISTORY_CAPACITY
        } else {
            0
        }
    }

    /// The entries, oldest first.
    pub fn values(&self) -> impl Iterator<Item = CameraValue> + '_ {
        (0..self.len).filter_map(move |i| {
            self.ring
                .as_ref()
                .map(|r| r[(self.head + i) % HISTORY_CAPACITY])
        })
    }
}

/// F-FIT-1 (C12.F15) for a view of `view_size` physical px at output scale `scale` and a window
/// geometry `g = (x, y, w, h)` in Canvas px: `None` (refused) when `g.w ≤ 0` or `g.h ≤ 0`;
/// otherwise the centre of g in Q16 (exact: g is integral), each component clamped into
/// INV-COORD-1, and `zoom = clamp(min(view_w / g.w, view_h / g.h) / scale, 2⁻²⁰, 2¹⁶)`. Pure.
/// F-FIT-1 within the output's usable area (L4, layer C12.F19 prepared): the window fits the
/// usable area `(x, y, w, h)` (output-logical px; `extent` the output's logical size) and its
/// centre is shown at the usable area's centre. With nothing reserved (`usable` = the whole
/// extent) this is exactly [`fit_target`].
pub fn fit_target_in(
    view_size: (u32, u32),
    extent: (f64, f64),
    usable: (f64, f64, f64, f64),
    scale: f64,
    g: (i64, i64, i64, i64),
) -> Option<CameraValue> {
    if usable == (0.0, 0.0, extent.0, extent.1) {
        return fit_target(view_size, scale, g);
    }
    // the usable area in physical px, as the view is
    let size = (
        (usable.2 * scale).round().max(1.0) as u32,
        (usable.3 * scale).round().max(1.0) as u32,
    );
    let mut t = fit_target(size, scale, g)?;
    // the usable centre's offset from the view centre, in Canvas px at the fitted zoom
    let d = (
        (usable.0 + usable.2 / 2.0 - extent.0 / 2.0) / t.zoom,
        (usable.1 + usable.3 / 2.0 - extent.1 / 2.0) / t.zoom,
    );
    let limit = CANVAS_LIMIT_PX * Q16_ONE;
    t.center = CanvasPos {
        x: t.center.x.saturating_sub(q16(d.0)).clamp(-limit, limit),
        y: t.center.y.saturating_sub(q16(d.1)).clamp(-limit, limit),
    };
    Some(t)
}

/// Super+Space: the camera centre that puts the centre of the window geometry `g` (Canvas px) at
/// the centre of the usable area (output-logical, as `extent`) at `zoom`. `None` for a degenerate
/// geometry. Saturated at the stored-Canvas bound (INV-COORD-1). Pure.
pub fn recenter_target(
    extent: (f64, f64),
    usable: (f64, f64, f64, f64),
    zoom: f64,
    g: (i64, i64, i64, i64),
) -> Option<CanvasPos> {
    let (x, y, w, h) = g;
    if w <= 0 || h <= 0 || zoom.is_nan() || zoom <= 0.0 {
        return None;
    }
    let limit = CANVAS_LIMIT_PX * Q16_ONE;
    // Q16 of o + extent/2 is (2o + extent)·2¹⁵, exactly (as `fit_target`)
    let centre = |o: i64, extent: i64| {
        ((2 * o as i128 + extent as i128) * (Q16_ONE as i128 / 2))
            .clamp(-(limit as i128), limit as i128) as i64
    };
    // the usable centre's offset from the view centre, in Canvas px at this zoom
    let d = (
        (usable.0 + usable.2 / 2.0 - extent.0 / 2.0) / zoom,
        (usable.1 + usable.3 / 2.0 - extent.1 / 2.0) / zoom,
    );
    Some(CanvasPos {
        x: centre(x, w).saturating_sub(q16(d.0)).clamp(-limit, limit),
        y: centre(y, h).saturating_sub(q16(d.1)).clamp(-limit, limit),
    })
}

/// Super+Space's zoom and the area (output-logical) the window is centred in (owner, 2026-11-06:
/// "a window bigger than the viewport can handle ... make Super+Space fit the scaling too"):
/// - a window `w` x `h` (Canvas px) that fits the usable area: 1.0, centred in it;
/// - one that fits the whole screen `extent` but not the usable area (a borderless game, a window
///   filling the screen under the bars): 1.0, centred on the screen, so it covers it edge to edge;
/// - one bigger than the screen: the zoom at which it fits the usable area with a 12 px margin on
///   each side, centred in it.
///
/// A maximized window is exactly the usable area: it stays at 1.0 (owner, 2026-11-06: the margin
/// once zoomed such a window out and showed the wallpaper at its corners). Never above 1.0. Pure.
pub fn recenter_zoom(
    extent: (f64, f64),
    usable: (f64, f64, f64, f64),
    w: i64,
    h: i64,
) -> (f64, (f64, f64, f64, f64)) {
    const MARGIN: f64 = 12.0;
    // half a pixel of slack: the sizes are rounded from logical px
    let fits = |aw: f64, ah: f64| w as f64 <= aw + 0.5 && h as f64 <= ah + 0.5;
    if w <= 0 || h <= 0 || fits(usable.2, usable.3) {
        return (1.0, usable);
    }
    if fits(extent.0, extent.1) {
        return (1.0, (0.0, 0.0, extent.0, extent.1));
    }
    let room_w = (usable.2 - 2.0 * MARGIN).max(1.0);
    let room_h = (usable.3 - 2.0 * MARGIN).max(1.0);
    let zoom = (room_w / w as f64).min(room_h / h as f64).min(1.0);
    (zoom, usable)
}

pub fn fit_target(
    view_size: (u32, u32),
    scale: f64,
    g: (i64, i64, i64, i64),
) -> Option<CameraValue> {
    let (x, y, w, h) = g;
    if w <= 0 || h <= 0 {
        return None;
    }
    let ratio = (view_size.0 as f64 / w as f64).min(view_size.1 as f64 / h as f64);
    let zoom = (ratio / scale).clamp(crate::geom::ZOOM_MIN, crate::geom::ZOOM_MAX);
    let limit = CANVAS_LIMIT_PX * Q16_ONE;
    // Q16 of x + w/2 is (2x + w)·2¹⁵, exactly; i128 for |x| ≤ 2³⁶ and any i64 w
    let centre = |o: i64, extent: i64| {
        ((2 * o as i128 + extent as i128) * (Q16_ONE as i128 / 2))
            .clamp(-(limit as i128), limit as i128) as i64
    };
    Some(CameraValue {
        center: CanvasPos {
            x: centre(x, w),
            y: centre(y, h),
        },
        zoom,
    })
}

/// OBJ-09: persisted camera state, a passive read-only lookup given to `Core::new` and consulted
/// only inside `output_connected` (INV-OUTPUT-2). There is no restore API.
#[derive(Debug, Default)]
pub struct PersistedCameras {
    entries: Vec<(OutputKey, CanvasPos, f64)>,
}

/// A persisted entry Core refuses (the file is validated all-or-nothing, INV-FAIL-1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersistedError {
    /// Zoom outside the representable domain ([`crate::geom::zoom_in_domain`]).
    Zoom { entry: usize },
    /// Centre outside ±2³⁶ px (INV-COORD-1).
    Centre { entry: usize },
    /// Two entries for the same key.
    DuplicateKey { entry: usize },
}

impl PersistedCameras {
    /// Builds the lookup from validated persistence entries `(key, centre, zoom)`; any invalid
    /// entry rejects the whole table.
    pub fn from_entries(entries: Vec<(OutputKey, CanvasPos, f64)>) -> Result<Self, PersistedError> {
        for (i, (key, centre, zoom)) in entries.iter().enumerate() {
            if !crate::geom::zoom_in_domain(*zoom) {
                return Err(PersistedError::Zoom { entry: i });
            }
            if CanvasPoint::new(centre.x >> 16, centre.y >> 16).is_none() {
                return Err(PersistedError::Centre { entry: i });
            }
            if entries[..i].iter().any(|(k, _, _)| k == key) {
                return Err(PersistedError::DuplicateKey { entry: i });
            }
        }
        Ok(PersistedCameras { entries })
    }

    fn lookup(&self, key: &OutputKey) -> Option<(CanvasPos, f64)> {
        self.entries
            .iter()
            .find(|(k, _, _)| k == key)
            .map(|(_, c, z)| (*c, *z))
    }
}

#[derive(Debug)]
pub struct CameraSet {
    cameras: Vec<Camera>,
}

impl CameraSet {
    pub(crate) fn empty() -> Self {
        CameraSet {
            cameras: Vec::new(),
        }
    }

    /// Read access is public.
    pub fn center(&self, camera: usize) -> Option<CanvasPos> {
        self.cameras.get(camera).map(|c| c.center)
    }

    pub fn zoom(&self, camera: usize) -> Option<f64> {
        self.cameras.get(camera).map(|c| c.zoom)
    }

    pub fn key(&self, camera: usize) -> Option<&OutputKey> {
        self.cameras.get(camera).map(|c| &c.key)
    }

    pub fn bound_output(&self, camera: usize) -> Option<OutputId> {
        self.cameras.get(camera).and_then(|c| c.bound)
    }

    pub fn camera_for_output(&self, output: OutputId) -> Option<usize> {
        self.cameras.iter().position(|c| c.bound == Some(output))
    }

    pub fn len(&self) -> usize {
        self.cameras.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cameras.is_empty()
    }

    /// M5 on `output_connected`: re-binds the lowest-indexed **unbound** camera remembered for the
    /// key (value unchanged); otherwise creates a camera seeded from the persisted lookup unless a
    /// camera with that key already exists this session (a concurrent key collision), else at the
    /// internal default placement (Canvas origin, zoom 1). Returns the camera index.
    pub(crate) fn bind_on_connect(
        &mut self,
        _proof: Authorized,
        key: &OutputKey,
        output: OutputId,
        persisted: &PersistedCameras,
    ) -> usize {
        #[cfg(feature = "probe_sealed_key_steal")]
        // NEGATIVE CONTROL (runtime 2i, OB-49): the sealed 2R rule re-binds a remembered camera
        // even while it is bound, stealing it from its output.
        let free = self.cameras.iter().position(|c| &c.key == key);
        #[cfg(not(feature = "probe_sealed_key_steal"))]
        let free = self
            .cameras
            .iter()
            .position(|c| &c.key == key && c.bound.is_none());
        if let Some(i) = free {
            self.cameras[i].bound = Some(output);
            return i;
        }
        let collision = self.cameras.iter().any(|c| &c.key == key);
        let seeded = if collision {
            None
        } else {
            persisted.lookup(key)
        };
        let (center, zoom) = seeded.unwrap_or((CanvasPos { x: 0, y: 0 }, 1.0));
        // every camera zoom is in the representable domain: a persisted one was validated, the
        // default is 1 (F-VIEW-1, C12.F14). A future zoom writer must validate too.
        debug_assert!(
            crate::geom::zoom_in_domain(zoom),
            "zoom {zoom} outside the domain"
        );
        self.cameras.push(Camera {
            center,
            zoom,
            key: key.clone(),
            bound: Some(output),
            history: NavigationHistory::default(),
            glide: None,
            last_frame_tick: None,
        });
        self.cameras.len() - 1
    }

    /// M5 on `output_disconnected`: the camera is unbound and kept with its value; its navigation
    /// history ends with the binding, under the same proof (C12.F16), so no entry reaches another
    /// output or a later connection.
    pub(crate) fn unbind_on_disconnect(
        &mut self,
        _proof: Authorized,
        output: OutputId,
    ) -> Option<usize> {
        let i = self.camera_for_output(output)?;
        self.cameras[i].bound = None;
        self.cameras[i].history.clear();
        self.cameras[i].glide = None;
        self.cameras[i].last_frame_tick = None;
        Some(i)
    }

    /// Whether `camera` currently has an active zoom glide.
    pub fn is_gliding(&self, camera: usize) -> bool {
        self.cameras.get(camera).is_some_and(|c| c.glide.is_some())
    }

    /// Whether any bound camera currently has an active zoom glide.
    pub fn any_gliding(&self) -> bool {
        self.cameras
            .iter()
            .any(|c| c.bound.is_some() && c.glide.is_some())
    }

    /// Current glide velocity in `ln(zoom)/s` when a `Floaty` glide is coasting.
    pub fn glide_velocity(&self, camera: usize) -> Option<f64> {
        self.cameras
            .get(camera)
            .and_then(|c| c.glide.as_ref().map(|g| g.ln_velocity))
    }

    /// Target `CameraValue` if `camera` is gliding, otherwise its current value.
    pub fn effective_value(&self, camera: usize) -> Option<CameraValue> {
        let c = self.cameras.get(camera)?;
        Some(match &c.glide {
            Some(g) => g.target_value(),
            None => CameraValue {
                center: c.center,
                zoom: c.zoom,
            },
        })
    }

    /// OBJ-30 of a camera: read access (public, like every camera reader).
    pub fn history(&self, camera: usize) -> Option<&NavigationHistory> {
        self.cameras.get(camera).map(|c| &c.history)
    }

    /// F-FIT-1's one mutation: the camera's exact value is retained as the newest history entry
    /// (the oldest evicted when 256 are held), then the camera becomes `target`. Consumes a proof.
    pub(crate) fn fit(&mut self, _proof: Authorized, camera: usize, target: CameraValue) {
        if let Some(c) = self.cameras.get_mut(camera) {
            debug_assert!(crate::geom::zoom_in_domain(target.zoom));
            c.glide = None;
            c.history.push(CameraValue {
                center: c.center,
                zoom: c.zoom,
            });
            c.center = target.center;
            c.zoom = target.zoom;
        }
    }

    /// Restore (M8): the newest entry is removed and applied verbatim — no recomputation,
    /// re-quantisation or clamp; `false` (refused, nothing changed) when the history is empty.
    /// Consumes a proof.
    pub(crate) fn restore(&mut self, _proof: Authorized, camera: usize) -> bool {
        let Some(c) = self.cameras.get_mut(camera) else {
            return false;
        };
        let Some(v) = c.history.pop() else {
            return false;
        };
        c.glide = None;
        c.center = v.center;
        c.zoom = v.zoom;
        true
    }

    /// F-PAN-1 update of a pan gesture: the camera becomes `start − Q16(sum)` (Grab) or
    /// `start + Q16(sum)` (Rts), quantised once from the f64 sum of the whole gesture (R2,
    /// INV-COORD-3). Consumes a proof (INV-CAMERA-1).
    pub(crate) fn pan(
        &mut self,
        proof: Authorized,
        camera: usize,
        start: CanvasPos,
        sum: (f64, f64),
        mode: PanMode,
    ) {
        self.set_center(proof, camera, pan_target_mode(start, sum, mode));
    }

    /// Record the camera's value as the newest history entry before jumping to `target` if either
    /// center or zoom changes. Consumes a proof (INV-CAMERA-1).
    pub(crate) fn jump(&mut self, _proof: Authorized, camera: usize, target: CameraValue) {
        if let Some(c) = self.cameras.get_mut(camera) {
            debug_assert!(crate::geom::zoom_in_domain(target.zoom));
            c.glide = None;
            if c.center != target.center || c.zoom.to_bits() != target.zoom.to_bits() {
                c.history.push(CameraValue {
                    center: c.center,
                    zoom: c.zoom,
                });
            }
            c.center = target.center;
            c.zoom = target.zoom;
        }
    }

    /// A shell `Navigate` (C7.2): the camera's centre becomes `center`, its zoom unchanged;
    /// no history entry (OBJ-30 records fits). Consumes a proof (INV-CAMERA-1).
    pub(crate) fn navigate(&mut self, proof: Authorized, camera: usize, center: CanvasPos) {
        self.set_center(proof, camera, center);
    }

    /// Zoom adjustment (Super+Shift+Scroll / zoom reset): adjusts camera zoom and center without
    /// pushing to history. Consumes a proof (INV-CAMERA-1).
    pub(crate) fn set_zoom_and_center(
        &mut self,
        _proof: Authorized,
        camera: usize,
        zoom: f64,
        center: CanvasPos,
    ) {
        if let Some(c) = self.cameras.get_mut(camera) {
            debug_assert!(crate::geom::zoom_in_domain(zoom));
            c.glide = None;
            c.zoom = zoom;
            c.center = center;
        }
    }

    /// Starts or updates a fit glide (equivalent to [`fit`](Self::fit) when `feel` is `Instant`).
    pub(crate) fn glide_fit(
        &mut self,
        proof: Authorized,
        camera: usize,
        target: CameraValue,
        feel: ZoomFeel,
    ) {
        if feel == ZoomFeel::Instant {
            self.fit(proof, camera, target);
            return;
        }
        if let Some(c) = self.cameras.get_mut(camera) {
            debug_assert!(crate::geom::zoom_in_domain(target.zoom));
            c.history.push(CameraValue {
                center: c.center,
                zoom: c.zoom,
            });
            Self::start_unanchored_glide(c, target, feel);
        }
    }

    /// Starts or updates an unanchored glide to `target`, recording history when `record_history`
    /// is true (`Instant` applies immediately).
    pub(crate) fn glide_to(
        &mut self,
        proof: Authorized,
        camera: usize,
        target: CameraValue,
        record_history: bool,
        feel: ZoomFeel,
    ) {
        if feel == ZoomFeel::Instant {
            if record_history {
                self.jump(proof, camera, target);
            } else {
                self.set_zoom_and_center(proof, camera, target.zoom, target.center);
            }
            return;
        }
        if let Some(c) = self.cameras.get_mut(camera) {
            debug_assert!(crate::geom::zoom_in_domain(target.zoom));
            if record_history
                && (c.center != target.center || c.zoom.to_bits() != target.zoom.to_bits())
            {
                c.history.push(CameraValue {
                    center: c.center,
                    zoom: c.zoom,
                });
            }
            Self::start_unanchored_glide(c, target, feel);
        }
    }

    /// Pops the newest history entry and glides back to it (`Instant` applies verbatim immediately).
    pub(crate) fn glide_restore(
        &mut self,
        proof: Authorized,
        camera: usize,
        feel: ZoomFeel,
    ) -> bool {
        if feel == ZoomFeel::Instant {
            return self.restore(proof, camera);
        }
        let Some(c) = self.cameras.get_mut(camera) else {
            return false;
        };
        let Some(v) = c.history.pop() else {
            return false;
        };
        Self::start_unanchored_glide(c, v, feel);
        true
    }

    fn start_unanchored_glide(c: &mut Camera, target: CameraValue, feel: ZoomFeel) {
        let (center, ln_zoom, prev_ln_vel, prev_center_vel) = match &c.glide {
            Some(g) => (
                g.center,
                g.ln_zoom,
                if feel == ZoomFeel::Spring && g.feel == ZoomFeel::Spring {
                    g.ln_velocity
                } else {
                    0.0
                },
                if feel == ZoomFeel::Spring && g.feel == ZoomFeel::Spring {
                    g.center_velocity
                } else {
                    (0.0, 0.0)
                },
            ),
            None => (canvas_pos_to_f64(c.center), c.zoom.ln(), 0.0, (0.0, 0.0)),
        };
        let target_center = canvas_pos_to_f64(target.center);
        let target_ln_zoom = target.zoom.ln();
        if (ln_zoom - target_ln_zoom).abs() < LN_ZOOM_SETTLE_EPS
            && (center.0 - target_center.0).hypot(center.1 - target_center.1) < CENTER_SETTLE_EPS_PX
            && prev_ln_vel.abs() < VELOCITY_SETTLE_EPS
            && prev_center_vel.0.hypot(prev_center_vel.1) < CENTER_VELOCITY_SETTLE_EPS_PX_S
        {
            c.glide = None;
            c.center = target.center;
            c.zoom = target.zoom;
            return;
        }
        c.glide = Some(ZoomGlide {
            feel,
            center,
            ln_zoom,
            target_center,
            target_ln_zoom,
            exact_target: Some(target),
            anchor: None,
            ln_velocity: prev_ln_vel,
            center_velocity: prev_center_vel,
            primed: false,
        });
    }

    /// Adds a log-zoom step `d_ln` to an animated pointer-anchored glide, preserving the exact
    /// unrounded canvas point under `p`. Returns whether the glide changed.
    pub(crate) fn glide_zoom_step(
        &mut self,
        _proof: Authorized,
        camera: usize,
        p: (f64, f64),
        extent: (f64, f64),
        d_ln: f64,
        feel: ZoomFeel,
    ) -> bool {
        let Some(c) = self.cameras.get_mut(camera) else {
            return false;
        };
        let (ln_min, ln_max) = (ZOOM_MIN.ln(), ZOOM_MAX.ln());
        let pointer_rel = (p.0 - extent.0 / 2.0, p.1 - extent.1 / 2.0);
        let (center, ln_zoom, prev_target, prev_anchor, prev_vel) = match &c.glide {
            Some(g) => (
                g.center,
                g.ln_zoom,
                g.target_ln_zoom,
                g.anchor,
                if g.feel == feel { g.ln_velocity } else { 0.0 },
            ),
            None => (
                canvas_pos_to_f64(c.center),
                c.zoom.ln(),
                c.zoom.ln(),
                None,
                0.0,
            ),
        };
        let next_target = (prev_target + d_ln).clamp(ln_min, ln_max);
        if c.glide.is_none() && (next_target - ln_zoom).abs() < 1e-9 {
            return false;
        }
        let anchor = Self::anchor_from_existing(prev_anchor, center, ln_zoom.exp(), pointer_rel);
        let mut ln_velocity = if feel == ZoomFeel::Floaty {
            let base = if d_ln * prev_vel < 0.0 { 0.0 } else { prev_vel };
            let hit_clamp =
                (next_target <= ln_min && d_ln < 0.0) || (next_target >= ln_max && d_ln > 0.0);
            if hit_clamp {
                0.0
            } else {
                base + d_ln * FLOATY_MOMENTUM_GAIN / FLOATY_MOMENTUM_TAU_S
            }
        } else if feel == ZoomFeel::Spring {
            prev_vel
        } else {
            0.0
        };
        if ln_velocity.abs() < VELOCITY_SETTLE_EPS {
            ln_velocity = 0.0;
        }
        let target_zoom = next_target.exp().clamp(ZOOM_MIN, ZOOM_MAX);
        let target_center = (
            anchor.canvas_point.0 - anchor.pointer_rel.0 / target_zoom,
            anchor.canvas_point.1 - anchor.pointer_rel.1 / target_zoom,
        );
        c.glide = Some(ZoomGlide {
            feel,
            center,
            ln_zoom,
            target_center,
            target_ln_zoom: next_target,
            exact_target: None,
            anchor: Some(anchor),
            ln_velocity,
            center_velocity: (0.0, 0.0),
            primed: false,
        });
        true
    }

    /// Starts an animated pointer-anchored glide to `target_zoom` (used by `zoom_reset`).
    pub(crate) fn glide_zoom_to(
        &mut self,
        _proof: Authorized,
        camera: usize,
        p: (f64, f64),
        extent: (f64, f64),
        target_zoom: f64,
        feel: ZoomFeel,
    ) -> bool {
        let Some(c) = self.cameras.get_mut(camera) else {
            return false;
        };
        let target_zoom = target_zoom.clamp(ZOOM_MIN, ZOOM_MAX);
        let pointer_rel = (p.0 - extent.0 / 2.0, p.1 - extent.1 / 2.0);
        let (center, ln_zoom, prev_anchor, prev_ln_vel) = match &c.glide {
            Some(g) => (
                g.center,
                g.ln_zoom,
                g.anchor,
                if g.feel == ZoomFeel::Spring && feel == ZoomFeel::Spring {
                    g.ln_velocity
                } else {
                    0.0
                },
            ),
            None => (canvas_pos_to_f64(c.center), c.zoom.ln(), None, 0.0),
        };
        let target_ln_zoom = target_zoom.ln();
        if (ln_zoom - target_ln_zoom).abs() < LN_ZOOM_SETTLE_EPS
            && prev_ln_vel.abs() < VELOCITY_SETTLE_EPS
        {
            return false;
        }
        let anchor = Self::anchor_from_existing(prev_anchor, center, ln_zoom.exp(), pointer_rel);
        let target_center = (
            anchor.canvas_point.0 - anchor.pointer_rel.0 / target_zoom,
            anchor.canvas_point.1 - anchor.pointer_rel.1 / target_zoom,
        );
        c.glide = Some(ZoomGlide {
            feel,
            center,
            ln_zoom,
            target_center,
            target_ln_zoom,
            exact_target: None,
            anchor: Some(anchor),
            ln_velocity: prev_ln_vel,
            center_velocity: (0.0, 0.0),
            primed: false,
        });
        true
    }

    fn anchor_from_existing(
        existing: Option<ZoomAnchor>,
        center: (f64, f64),
        zoom: f64,
        pointer_rel: (f64, f64),
    ) -> ZoomAnchor {
        if let Some(a) = existing
            && (a.pointer_rel.0 - pointer_rel.0).abs() < 1e-6
            && (a.pointer_rel.1 - pointer_rel.1).abs() < 1e-6
        {
            return a;
        }
        ZoomAnchor {
            pointer_rel,
            canvas_point: (
                center.0 + pointer_rel.0 / zoom,
                center.1 + pointer_rel.1 / zoom,
            ),
        }
    }

    /// Re-anchors an active pointer-anchored glide when the pointer moves. Only mutates an
    /// already-authorized glide (`c.glide.is_some()`).
    pub(crate) fn update_glide_pointer(
        &mut self,
        camera: usize,
        p: (f64, f64),
        extent: (f64, f64),
    ) {
        let Some(c) = self.cameras.get_mut(camera) else {
            return;
        };
        let Some(g) = &mut c.glide else {
            return;
        };
        let zoom = g.current_zoom();
        let Some(a) = &mut g.anchor else {
            return;
        };
        let rel = (p.0 - extent.0 / 2.0, p.1 - extent.1 / 2.0);
        if (rel.0 - a.pointer_rel.0).abs() < 1e-6 && (rel.1 - a.pointer_rel.1).abs() < 1e-6 {
            return;
        }
        a.pointer_rel = rel;
        a.canvas_point = (g.center.0 + rel.0 / zoom, g.center.1 + rel.1 / zoom);
        let tz = g.target_ln_zoom.exp().clamp(ZOOM_MIN, ZOOM_MAX);
        g.target_center = (a.canvas_point.0 - rel.0 / tz, a.canvas_point.1 - rel.1 / tz);
    }

    /// Advances an already-authorized active glide (`c.glide.is_some()`) on `camera` to frame
    /// timestamp `now` (`frame_period` bounds the first step after idle). Returns whether
    /// `c.center` or `c.zoom` changed.
    pub(crate) fn tick_glide(
        &mut self,
        camera: usize,
        now: Duration,
        frame_period: Duration,
    ) -> bool {
        let Some(c) = self.cameras.get_mut(camera) else {
            return false;
        };
        let prev_tick = c.last_frame_tick;
        c.last_frame_tick = Some(now);
        let Some(g) = c.glide.as_mut() else {
            return false;
        };
        // the first step of a glide is one refresh: it starts moving at the first frame drawn
        // after the input, by a normal step whether or not the camera had been ticked lately (it
        // used to stand still for a frame, or jump up to two steps after a quiet moment;
        // AUDIT_FRAME_TIMING finding 2); after that it follows the real time between refreshes
        let dt = match (g.primed, prev_tick) {
            (false, _) => frame_period,
            (true, Some(prev)) => now.saturating_sub(prev),
            (true, None) => Duration::ZERO,
        };
        g.primed = true;
        if dt.is_zero() {
            return false;
        }
        let Some(tau_s) = g.feel.tau_secs() else {
            c.glide = None;
            return false;
        };
        let dt_s = dt.as_secs_f64();
        let (ln_min, ln_max) = (ZOOM_MIN.ln(), ZOOM_MAX.ln());
        if g.feel == ZoomFeel::Floaty && g.ln_velocity.abs() > 0.0 {
            let mom_remain = (-dt_s / FLOATY_MOMENTUM_TAU_S).exp();
            let d_coast = g.ln_velocity * FLOATY_MOMENTUM_TAU_S * (1.0 - mom_remain);
            g.target_ln_zoom = (g.target_ln_zoom + d_coast).clamp(ln_min, ln_max);
            g.ln_velocity *= mom_remain;
            if (g.target_ln_zoom <= ln_min && g.ln_velocity < 0.0)
                || (g.target_ln_zoom >= ln_max && g.ln_velocity > 0.0)
                || g.ln_velocity.abs() < VELOCITY_SETTLE_EPS
            {
                g.ln_velocity = 0.0;
            }
            if let Some(a) = g.anchor {
                let tz = g.target_ln_zoom.exp().clamp(ZOOM_MIN, ZOOM_MAX);
                g.target_center = (
                    a.canvas_point.0 - a.pointer_rel.0 / tz,
                    a.canvas_point.1 - a.pointer_rel.1 / tz,
                );
            }
        }

        let (zoom, settled) = if g.feel == ZoomFeel::Spring {
            let (next_ln, next_ln_v) = step_critically_damped_spring(
                g.ln_zoom,
                g.ln_velocity,
                g.target_ln_zoom,
                SPRING_OMEGA,
                dt_s,
            );
            g.ln_zoom = next_ln.clamp(ln_min, ln_max);
            let ln_at_bound = (g.ln_zoom <= ln_min && next_ln_v < 0.0)
                || (g.ln_zoom >= ln_max && next_ln_v > 0.0);
            let ln_settled = (g.ln_zoom - g.target_ln_zoom).abs() < LN_ZOOM_SETTLE_EPS
                && next_ln_v.abs() < VELOCITY_SETTLE_EPS;
            g.ln_velocity = if ln_at_bound || ln_settled {
                0.0
            } else {
                next_ln_v
            };
            let zoom = g.current_zoom();
            if let Some(a) = g.anchor {
                g.center = (
                    a.canvas_point.0 - a.pointer_rel.0 / zoom,
                    a.canvas_point.1 - a.pointer_rel.1 / zoom,
                );
                g.center_velocity = (0.0, 0.0);
            } else {
                let (cx, vx) = step_critically_damped_spring(
                    g.center.0,
                    g.center_velocity.0,
                    g.target_center.0,
                    SPRING_OMEGA,
                    dt_s,
                );
                let (cy, vy) = step_critically_damped_spring(
                    g.center.1,
                    g.center_velocity.1,
                    g.target_center.1,
                    SPRING_OMEGA,
                    dt_s,
                );
                g.center = (cx, cy);
                let center_settled = (cx - g.target_center.0).hypot(cy - g.target_center.1)
                    < CENTER_SETTLE_EPS_PX
                    && vx.hypot(vy) < CENTER_VELOCITY_SETTLE_EPS_PX_S;
                g.center_velocity = if center_settled { (0.0, 0.0) } else { (vx, vy) };
            }
            let settled = g.ln_velocity == 0.0
                && g.center_velocity == (0.0, 0.0)
                && (g.ln_zoom - g.target_ln_zoom).abs() < LN_ZOOM_SETTLE_EPS
                && (g.center.0 - g.target_center.0).hypot(g.center.1 - g.target_center.1)
                    < CENTER_SETTLE_EPS_PX;
            (zoom, settled)
        } else {
            let remain = (-dt_s / tau_s).exp();
            g.ln_zoom = g.target_ln_zoom + (g.ln_zoom - g.target_ln_zoom) * remain;
            let zoom = g.current_zoom();
            g.center = if let Some(a) = g.anchor {
                (
                    a.canvas_point.0 - a.pointer_rel.0 / zoom,
                    a.canvas_point.1 - a.pointer_rel.1 / zoom,
                )
            } else {
                (
                    g.target_center.0 + (g.center.0 - g.target_center.0) * remain,
                    g.target_center.1 + (g.center.1 - g.target_center.1) * remain,
                )
            };
            let settled = g.ln_velocity == 0.0
                && (g.ln_zoom - g.target_ln_zoom).abs() < LN_ZOOM_SETTLE_EPS
                && (g.center.0 - g.target_center.0).hypot(g.center.1 - g.target_center.1)
                    < CENTER_SETTLE_EPS_PX;
            (zoom, settled)
        };

        let (next_center, next_zoom) = if settled {
            let v = g.target_value();
            c.glide = None;
            (v.center, v.zoom)
        } else {
            (canvas_pos_from_f64(g.center.0, g.center.1), zoom)
        };
        debug_assert!(crate::geom::zoom_in_domain(next_zoom));
        let changed = c.center != next_center || c.zoom.to_bits() != next_zoom.to_bits();
        c.center = next_center;
        c.zoom = next_zoom;
        changed
    }

    /// Mutation is private to this module and consumes a proof.
    fn set_center(&mut self, _proof: Authorized, camera: usize, center: CanvasPos) {
        if let Some(c) = self.cameras.get_mut(camera) {
            c.glide = None;
            c.center = center;
        }
    }
}

/// Canvas pan interaction style: Grab (dragging canvas), Rts (camera scroll), or Free (canvas follows pointer, pointer moves with mouse).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PanMode {
    /// Grab: dragging pulls the canvas under the pointer (standard infinite canvas / paper drag).
    #[default]
    Grab,
    /// RTS: moving the mouse pushes the camera in that direction (RTS camera scroll style).
    Rts,
    /// Free: dragging pulls canvas and pointer moves naturally with the mouse (Hyprland / smooth remote desktop style).
    Free,
}

/// F-PAN-1: `C = C_start − Q16(Σ)`, Q16 ties-even, saturated at the stored-Canvas bound ±2³⁶ px
/// (INV-COORD-1). Pure.
#[cfg(test)]
pub fn pan_target(start: CanvasPos, sum: (f64, f64)) -> CanvasPos {
    pan_target_mode(start, sum, PanMode::Grab)
}

/// Pan target calculation with customizable interaction mode.
pub fn pan_target_mode(start: CanvasPos, sum: (f64, f64), mode: PanMode) -> CanvasPos {
    let limit = CANVAS_LIMIT_PX * Q16_ONE;
    let axis = |c: i64, s: f64| match mode {
        PanMode::Grab | PanMode::Free => c.saturating_sub(q16(s)).clamp(-limit, limit),
        PanMode::Rts => c.saturating_add(q16(s)).clamp(-limit, limit),
    };
    CanvasPos {
        x: axis(start.x, sum.0),
        y: axis(start.y, sum.1),
    }
}

/// The trusted source of a navigation request. Not visible outside core. The physical-input pan
/// is identified by its mint site; the distinction is first needed by shell navigation commands.
#[expect(
    dead_code,
    reason = "authority shape; first use arrives with INC-11 (shell navigation commands)"
)]
pub(crate) enum Authority {
    PhysicalInput,
    Shell,
}

#[cfg(test)]
mod tests {
    #[test]
    fn super_space_zooms_out_only_for_a_window_bigger_than_the_screen() {
        let extent = (1920.0, 1080.0);
        let usable = (0.0, 32.0, 1920.0, 1048.0);
        let screen = (0.0, 0.0, 1920.0, 1080.0);
        let z = |w, h| super::recenter_zoom(extent, usable, w, h);
        assert_eq!(z(800, 600), (1.0, usable), "fits: 100%");
        assert_eq!(
            z(1920, 1048),
            (1.0, usable),
            "maximized: 100%, no wallpaper"
        );
        assert_eq!(
            z(1920, 1080),
            (1.0, screen),
            "fills the screen: 100%, on the screen"
        );
        let (zm, area) = z(3840, 1048);
        assert_eq!(area, usable);
        assert!((zm - 1896.0 / 3840.0).abs() < 1e-9, "twice as wide, {zm}");
        let (zm, _) = z(1000, 3048);
        assert!(
            (zm - 1024.0 / 3048.0).abs() < 1e-9,
            "three times as tall, {zm}"
        );
        assert_eq!(z(0, 600), (1.0, usable));
    }

    use super::*;
    use crate::output::tests::key;

    fn pos(x: i64, y: i64) -> CanvasPos {
        CanvasPos {
            x: x << 16,
            y: y << 16,
        }
    }

    /// F-PAN-1 oracle: hand-derived Q16 values (ties-even at the Q16 half step) and saturation.
    #[test]
    fn pan_target_quantises_the_sum_once() {
        let s = pos(100, -50);
        assert_eq!(pan_target(s, (219.0, -63.0)), pos(-119, 13));
        // 0.5 / 65536 px is a tie: rounds to the even Q16 value 0
        let half = 0.5 / 65536.0;
        assert_eq!(pan_target(s, (half, 0.0)), s);
        // 1.5 / 65536 px rounds to 2 units
        let r = pan_target(s, (3.0 * half, 0.0));
        assert_eq!(r.x, s.x - 2);
        let far = pan_target(s, (-1e30, 1e30));
        assert_eq!((far.x, far.y), ((1 << 36) << 16, -((1 << 36) << 16)));
    }

    #[test]
    fn persisted_table_is_validated_all_or_nothing() {
        assert!(PersistedCameras::from_entries(vec![(key("A"), pos(1, 2), 1.5)]).is_ok());
        assert_eq!(
            PersistedCameras::from_entries(vec![
                (key("A"), pos(1, 2), 1.0),
                (key("B"), pos(0, 0), 0.0)
            ])
            .err(),
            Some(PersistedError::Zoom { entry: 1 })
        );
        assert_eq!(
            PersistedCameras::from_entries(vec![(key("A"), pos((1 << 36) + 1, 0), 1.0)]).err(),
            Some(PersistedError::Centre { entry: 0 })
        );
        assert_eq!(
            PersistedCameras::from_entries(vec![
                (key("A"), pos(0, 0), 1.0),
                (key("A"), pos(5, 5), 1.0)
            ])
            .err(),
            Some(PersistedError::DuplicateKey { entry: 1 })
        );
    }

    // F-FIT-1 (C12.F15): pure computation. History on the production path is
    // tested through Core's entries (lib.rs tests).

    /// The lower clamp: at scale 1 on a 1920 × 1080 view, a window 1920·2²⁰ px wide fits at exactly
    /// 2⁻²⁰; one pixel wider is clamped to it; one narrower is not clamped.
    #[test]
    fn fit_zoom_clamps_at_the_lower_bound() {
        let w = 1920i64 << 20;
        let at = fit_target((1920, 1080), 1.0, (0, 0, w, 1)).unwrap().zoom;
        assert_eq!(at, crate::geom::ZOOM_MIN);
        let below = fit_target((1920, 1080), 1.0, (0, 0, w + 1, 1))
            .unwrap()
            .zoom;
        assert_eq!(below, crate::geom::ZOOM_MIN, "clamped");
        assert!(
            1920.0 / ((w + 1) as f64) < crate::geom::ZOOM_MIN,
            "the raw zoom was below"
        );
        let above = fit_target((1920, 1080), 1.0, (0, 0, w - 1, 1))
            .unwrap()
            .zoom;
        assert!(above > crate::geom::ZOOM_MIN);
        assert_eq!(above, 1920.0 / (w - 1) as f64);
    }

    /// The upper clamp is reachable (C12.F15.6 erratum 2): a 1 px window on a 2¹⁵ px view at scale
    /// 0.25 gives z_raw = 2¹⁵ / 1 / 0.25 = 2¹⁷, clamped to 2¹⁶.
    #[test]
    fn fit_zoom_clamps_at_the_upper_bound() {
        let side = crate::geom::MODE_MAX;
        let z = fit_target((side, side), 0.25, (5, 7, 1, 1)).unwrap().zoom;
        assert_eq!(z, crate::geom::ZOOM_MAX);
        assert_eq!(f64::from(side) / 0.25, (1u64 << 17) as f64);
        // and at scale 8 the same window fits unclamped
        assert_eq!(
            fit_target((side, side), 8.0, (5, 7, 1, 1)).unwrap().zoom,
            4096.0
        );
    }

    /// Units (C12.F15.2): `scale_O` is divided out once. At scale 2 a 1920 × 1080 physical view is
    /// 960 × 540 Canvas px at zoom 1, so a 960 × 540 window fits at zoom 1, k = 2, and covers the
    /// view: its physical rect is the whole view within ±1 px (here exactly).
    #[test]
    fn a_window_that_fits_the_view_at_scale_2_fits_at_zoom_1() {
        let t = fit_target((1920, 1080), 2.0, (-480, -270, 960, 540)).unwrap();
        assert_eq!(t.zoom, 1.0);
        assert_eq!(t.center, CanvasPos { x: 0, y: 0 });
        let view = crate::projection::View::new(crate::projection::ViewParams {
            centre: t.center,
            zoom: t.zoom,
            scale: 2.0,
            view_size: (1920, 1080),
        })
        .unwrap();
        let r = view.physical_rect(
            crate::geom::CanvasPoint { x: -480, y: -270 },
            crate::geom::LocalSize { w: 960, h: 540 },
        );
        for (got, want) in [(r.x0, 0), (r.y0, 0), (r.x1, 1920), (r.y1, 1080)] {
            assert!((got - want).abs() <= 1, "{r:?}");
        }
    }

    /// Refusal: a zero or negative window side has no fit (F-FIT-1).
    #[test]
    fn a_degenerate_window_has_no_fit() {
        for g in [(0, 0, 0, 10), (0, 0, 10, 0), (0, 0, -5, 10), (0, 0, 10, -1)] {
            assert_eq!(fit_target((1920, 1080), 1.0, g), None, "{g:?}");
        }
    }

    /// The centre is g's centre in Q16, exact for odd sides, and clamped into INV-COORD-1 at both
    /// ends (±2³⁶ px); every fitted camera is accepted by `View::new` (F-VIEW-1's domain).
    #[test]
    fn the_fit_centre_is_exact_and_clamped_into_the_canvas() {
        let t = fit_target((1920, 1080), 1.0, (-3, 4, 7, 9)).unwrap();
        assert_eq!(
            t.center,
            CanvasPos {
                x: (1 << 16) / 2,
                y: (17 << 16) / 2
            }
        );
        let limit = CANVAS_LIMIT_PX << 16;
        let lim = CANVAS_LIMIT_PX;
        let hi = fit_target((1920, 1080), 1.0, (lim - 10, lim - 10, 100, 100)).unwrap();
        assert_eq!(hi.center, CanvasPos { x: limit, y: limit });
        let lo = fit_target((1920, 1080), 1.0, (-lim - 50, -lim - 50, 20, 20)).unwrap();
        assert_eq!(
            lo.center,
            CanvasPos {
                x: -limit,
                y: -limit
            }
        );
        for (view, scale, g) in [
            ((1920u32, 1080u32), 1.0, (lim - 10, lim - 10, 100, 100)),
            ((1920, 1080), 1.0, (-lim - 50, -lim - 50, 20, 20)),
            ((1, 1), 8.0, (0, 0, 1i64 << 36, 1i64 << 36)),
            ((crate::geom::MODE_MAX, 1), 0.25, (0, 0, 1, 1)),
            ((1920, 1080), 1.5, (-123, 77, 801, 603)),
        ] {
            let t = fit_target(view, scale, g).unwrap();
            assert!(
                crate::projection::View::new(crate::projection::ViewParams {
                    centre: t.center,
                    zoom: t.zoom,
                    scale,
                    view_size: view,
                })
                .is_ok(),
                "{view:?} {scale} {g:?} → {t:?}"
            );
        }
    }

    /// OBJ-30's ring itself: push beyond capacity overwrites the oldest in place; pop returns
    /// newest first; clear releases the storage.
    #[test]
    fn the_ring_keeps_the_newest_256_values() {
        let v = |i: i64| CameraValue {
            center: CanvasPos { x: i, y: -i },
            zoom: 1.0 + i as f64,
        };
        let mut h = NavigationHistory::default();
        assert_eq!((h.len(), h.reserved()), (0, 0));
        assert_eq!(h.pop(), None);
        for i in 0..300 {
            h.push(v(i));
        }
        assert_eq!(
            (h.len(), h.reserved()),
            (HISTORY_CAPACITY, HISTORY_CAPACITY)
        );
        assert!(h.values().eq((44..300).map(v)));
        for i in (44..300).rev() {
            assert_eq!(h.pop(), Some(v(i)));
        }
        assert_eq!(h.pop(), None);
        h.push(v(7));
        h.clear();
        assert_eq!((h.len(), h.reserved()), (0, 0));
    }

    /// Super+Space: the window-geometry centre, exactly; with a 30-px bar on top the usable centre
    /// is 15 logical px below the view centre, 7.5 Canvas px at zoom 2; degenerate: none.
    #[test]
    fn recenter_puts_the_window_centre_at_the_usable_centre() {
        let full = (0.0, 0.0, 1920.0, 1080.0);
        let g = (100, 200, 400, 301);
        let q = |v: f64| (v * Q16_ONE as f64) as i64;
        assert_eq!(
            recenter_target((1920.0, 1080.0), full, 2.0, g),
            Some(CanvasPos {
                x: q(300.0),
                y: q(350.5)
            })
        );
        assert_eq!(
            recenter_target((1920.0, 1080.0), (0.0, 30.0, 1920.0, 1050.0), 2.0, g),
            Some(CanvasPos {
                x: q(300.0),
                y: q(350.5 - 7.5)
            })
        );
        assert_eq!(
            recenter_target((1920.0, 1080.0), full, 2.0, (0, 0, 0, 10)),
            None
        );
    }

    #[test]
    fn zoom_feel_parses_all_values_and_defaults_to_instant() {
        assert_eq!(ZoomFeel::parse("instant"), ZoomFeel::Instant);
        assert_eq!(ZoomFeel::parse("QUICK"), ZoomFeel::Quick);
        assert_eq!(ZoomFeel::parse("smooth"), ZoomFeel::Smooth);
        assert_eq!(ZoomFeel::parse("floaty"), ZoomFeel::Floaty);
        assert_eq!(ZoomFeel::parse("unknown"), ZoomFeel::Instant);
        assert_eq!(ZoomFeel::parse(""), ZoomFeel::Instant);
        assert!(ZoomFeel::Instant.tau_secs().is_none());
        let q = ZoomFeel::Quick.tau_secs().unwrap() * LN_20 * 1000.0;
        let s = ZoomFeel::Smooth.tau_secs().unwrap() * LN_20 * 1000.0;
        let f = ZoomFeel::Floaty.tau_secs().unwrap() * LN_20 * 1000.0;
        assert!((q - 100.0).abs() < 1e-6);
        assert!((150.0..=180.0).contains(&s));
        assert!((f - 300.0).abs() < 1e-6);
    }

    /// One 165 Hz screen with a Quick glide; the input port stays with the test (an authority
    /// value is never returned from a helper).
    #[cfg(test)]
    fn prepare_gliding(
        c: &mut crate::Core,
        t: &mut crate::OutputLifecycleToken,
    ) -> (crate::output::OutputId, usize) {
        let (a, _) = c
            .output_connected(
                t,
                crate::output::OutputDescriptor {
                    key: key("A"),
                    mode: (1920, 1080),
                    transform: crate::output::Transform::Normal,
                    scale_120: 120,
                    refresh_mhz: 165_000,
                },
            )
            .unwrap();
        c.set_zoom_feel(ZoomFeel::Quick);
        let cam = c.cameras().camera_for_output(a).unwrap();
        (a, cam)
    }

    fn trigger_wheel_zoom(c: &mut crate::Core, i: &mut crate::InputPort, t_us: u64) {
        use crate::PhysicalEvent;
        use crate::input::bindings::Modifiers;
        use crate::input::keys::{KEY_LEFTMETA, KEY_LEFTSHIFT};
        use crate::input::{Axis, AxisSource};
        use crate::protocol::EffectBuf;

        let mut fx = EffectBuf::default();
        let mods = Modifiers {
            logo: true,
            shift: true,
            ..Default::default()
        };
        c.physical_input(
            i,
            PhysicalEvent::KeyboardKey {
                key: KEY_LEFTMETA,
                pressed: true,
                modifiers: mods,
                mods_changed: true,
                time_us: t_us,
            },
            &mut fx,
        )
        .unwrap();
        c.physical_input(
            i,
            PhysicalEvent::KeyboardKey {
                key: KEY_LEFTSHIFT,
                pressed: true,
                modifiers: mods,
                mods_changed: true,
                time_us: t_us + 1,
            },
            &mut fx,
        )
        .unwrap();
        c.physical_input(
            i,
            PhysicalEvent::PointerAxis {
                axis: Axis {
                    source: AxisSource::Wheel,
                    amount: (0.0, -30.0),
                    v120: (0, -240),
                },
                time_us: t_us + 2,
            },
            &mut fx,
        )
        .unwrap();
    }

    #[test]
    fn tick_glide_first_tick_without_prior_frame_moves_camera() {
        use std::time::Duration;

        let (mut c, mut i, _, mut t) = crate::Core::new(PersistedCameras::default());
        let (a, cam) = prepare_gliding(&mut c, &mut t);
        trigger_wheel_zoom(&mut c, &mut i, 10);
        assert!(c.zoom_gliding());

        let moved = c.zoom_tick(a, Duration::from_micros(6_060));
        let zoom = c.cameras().zoom(cam).unwrap();
        assert!(
            !moved.is_empty() && zoom > 1.0,
            "first tick after glide trigger should move camera, got zoom={zoom}"
        );
    }

    #[test]
    fn tick_glide_first_step_after_quiet_gap_does_not_exceed_one_refresh() {
        use std::time::Duration;

        // Control: primed 1 frame_period before first glide tick.
        let period = Duration::from_micros(6_060);
        let (mut ctrl, mut ctrl_i, _, mut ctrl_t) = crate::Core::new(PersistedCameras::default());
        let (ctrl_a, ctrl_cam) = prepare_gliding(&mut ctrl, &mut ctrl_t);
        ctrl.zoom_tick(ctrl_a, Duration::ZERO);
        trigger_wheel_zoom(&mut ctrl, &mut ctrl_i, 100);
        ctrl.zoom_tick(ctrl_a, period);
        let ctrl_step = ctrl.cameras().zoom(ctrl_cam).unwrap().ln();

        // Idle for 1.9 * period before the wheel event; next vblank is at 1.9 * period.
        let (mut c, mut i, _, mut t) = crate::Core::new(PersistedCameras::default());
        let (a, cam) = prepare_gliding(&mut c, &mut t);
        c.zoom_tick(a, Duration::from_micros(6_060));
        let quiet_tick = Duration::from_micros(6_060 + 11_514);
        trigger_wheel_zoom(&mut c, &mut i, quiet_tick.as_micros() as u64 - 500);
        c.zoom_tick(a, quiet_tick);
        let gap_step = c.cameras().zoom(cam).unwrap().ln();

        assert!(
            gap_step <= ctrl_step * 1.05,
            "first frame after quiet gap stepped {gap_step:.5} vs 1-refresh {ctrl_step:.5}"
        );
    }

    #[test]
    fn spring_glide_is_monotonic_from_rest_and_preserves_velocity_on_interrupt() {
        assert_eq!(ZoomFeel::parse("spring"), ZoomFeel::Spring);
        assert_eq!(ZoomFeel::parse(" SPRING "), ZoomFeel::Spring);

        // From rest: zero overshoot, reaches >95% by 210 ms, settles cleanly.
        let (mut pos, mut vel) = (0.0, 0.0);
        let target = 100.0;
        let dt = 1.0 / 165.0;
        let mut prev_pos = pos;
        for step in 1..=35 {
            (pos, vel) = step_critically_damped_spring(pos, vel, target, SPRING_OMEGA, dt);
            assert!(
                pos >= prev_pos && pos <= target + 1e-9,
                "step {step}: spring from rest must be monotonic without overshoot (pos={pos})"
            );
            prev_pos = pos;
        }
        assert!(
            pos > 95.0,
            "critically-damped spring should pass 95% within ~210 ms, got {pos:.2}"
        );

        // Mid-flight interruption: preserves non-zero velocity smoothly across target switch.
        let (mut p2, mut v2) = (0.0, 0.0);
        for _ in 0..8 {
            (p2, v2) = step_critically_damped_spring(p2, v2, 100.0, SPRING_OMEGA, dt);
        }
        assert!(v2 > 50.0, "expected active mid-flight velocity, got {v2}");
        let (p_after, v_after) = step_critically_damped_spring(p2, v2, 0.0, SPRING_OMEGA, dt);
        assert!(
            (v_after - v2).abs() < v2 * 0.6 && p_after > p2,
            "mid-flight reversal should decelerate smoothly instead of snapping backward"
        );
    }
}
