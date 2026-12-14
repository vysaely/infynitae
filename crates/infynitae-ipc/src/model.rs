//! The shell's view (C7.2 Queries and Events, INV-SHELL-2): an immutable copy of Stage metadata,
//! cameras, outputs, focus and attention, read through Core's public readers only, and the events
//! that turn one copy into the next. Everything here is derived; nothing is authority.

use std::collections::{BTreeMap, BTreeSet};

use infynitae_core::Core;
use infynitae_core::output::{OutputId, OutputModel, Transform};
use infynitae_core::stage::{ElementId, Lifecycle};

use crate::json::Value;

#[derive(Clone, Debug, PartialEq)]
struct RawOutput {
    id: u64,
    name: String,
    make: String,
    model: String,
    phys: (u32, u32),
    scale: f64,
    transform: Transform,
    refresh_mhz: u32,
    arrangement: (f64, f64),
    camera: Option<((i64, i64), f64)>,
    presenting: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
struct RawElement {
    id: u64,
    state: u8,
    anchor: Option<(i64, i64)>,
    size: Option<(i32, i32)>,
    maximized: Option<((i64, i64), (i32, i32))>,
    title: Option<String>,
    app_id: Option<String>,
    fullscreen: Option<u64>,
    attention: bool,
    minimized: bool,
    on_top: bool,
}

fn lifecycle_tag(state: Option<Lifecycle>) -> u8 {
    match state {
        Some(Lifecycle::Mapped) => 2,
        Some(Lifecycle::Unmapped) => 1,
        _ => 0,
    }
}

fn camera_of(core: &Core, id: OutputId) -> Option<((i64, i64), f64)> {
    let c = core.cameras().camera_for_output(id)?;
    let p = core.cameras().center(c)?;
    let z = core.cameras().zoom(c)?;
    Some(((p.x, p.y), z))
}

impl RawOutput {
    fn of(core: &Core, o: &OutputModel) -> Self {
        RawOutput {
            id: o.id.get(),
            name: o.key.connector.clone(),
            make: o.key.make.clone(),
            model: o.key.model.clone(),
            phys: o.phys,
            scale: o.scale,
            transform: o.transform,
            refresh_mhz: o.refresh_mhz,
            arrangement: o.arrangement,
            camera: camera_of(core, o.id),
            presenting: core.presentation(o.id).map(|e| e.get().get()),
        }
    }

    fn matches(&self, core: &Core, o: &OutputModel) -> bool {
        let cam_eq = match (self.camera, camera_of(core, o.id)) {
            (None, None) => true,
            (Some((p0, z0)), Some((p1, z1))) => p0 == p1 && z0.to_bits() == z1.to_bits(),
            _ => false,
        };
        self.id == o.id.get()
            && self.phys == o.phys
            && self.scale.to_bits() == o.scale.to_bits()
            && self.transform == o.transform
            && self.refresh_mhz == o.refresh_mhz
            && self.arrangement.0.to_bits() == o.arrangement.0.to_bits()
            && self.arrangement.1.to_bits() == o.arrangement.1.to_bits()
            && self.presenting == core.presentation(o.id).map(|e| e.get().get())
            && cam_eq
            && self.name == o.key.connector
            && self.make == o.key.make
            && self.model == o.key.model
    }

    fn to_value(&self, instance: u64) -> Value {
        let q = (1u64 << 16) as f64;
        let camera = self.camera.map(|((x, y), zoom)| {
            Value::obj([
                ("center", pair(x as f64 / q, y as f64 / q)),
                ("zoom", zoom.into()),
            ])
        });
        let presenting = self.presenting.map(|e| element_ref(instance, e));
        Value::obj([
            ("id", self.id.into()),
            ("name", self.name.as_str().into()),
            ("make", self.make.as_str().into()),
            ("model", self.model.as_str().into()),
            ("mode", pair(self.phys.0 as f64, self.phys.1 as f64)),
            ("scale", self.scale.into()),
            ("transform", transform_name(self.transform).into()),
            ("refresh_mhz", u64::from(self.refresh_mhz).into()),
            ("position", pair(self.arrangement.0, self.arrangement.1)),
            ("camera", camera.unwrap_or(Value::Null)),
            ("presenting", presenting.unwrap_or(Value::Null)),
        ])
    }
}

impl RawElement {
    fn of(core: &Core, id: ElementId) -> Self {
        let stage = core.stage();
        let meta = stage.meta(id);
        RawElement {
            id: id.get().get(),
            state: lifecycle_tag(stage.state(id)),
            anchor: stage.anchor(id).map(|a| (a.x, a.y)),
            size: stage
                .tree(id)
                .map(|t| (t.geometry.size.w, t.geometry.size.h)),
            maximized: stage
                .saved_floating(id)
                .map(|(a, s)| ((a.x, a.y), (s.w, s.h))),
            title: meta.and_then(|m| m.title.clone()),
            app_id: meta.and_then(|m| m.app_id.clone()),
            fullscreen: core.fullscreen_of(id).map(|f| f.output.get()),
            attention: core.focus().attention().contains(&id),
            minimized: stage.is_minimized(id),
            on_top: stage.is_above(id),
        }
    }

    fn matches(&self, core: &Core, id: ElementId) -> bool {
        let stage = core.stage();
        if self.id != id.get().get()
            || self.state != lifecycle_tag(stage.state(id))
            || self.anchor != stage.anchor(id).map(|a| (a.x, a.y))
            || self.size
                != stage
                    .tree(id)
                    .map(|t| (t.geometry.size.w, t.geometry.size.h))
            || self.maximized
                != stage
                    .saved_floating(id)
                    .map(|(a, s)| ((a.x, a.y), (s.w, s.h)))
            || self.fullscreen != core.fullscreen_of(id).map(|f| f.output.get())
            || self.attention != core.focus().attention().contains(&id)
            || self.minimized != stage.is_minimized(id)
            || self.on_top != stage.is_above(id)
        {
            return false;
        }
        let meta = stage.meta(id);
        self.title.as_deref() == meta.and_then(|m| m.title.as_deref())
            && self.app_id.as_deref() == meta.and_then(|m| m.app_id.as_deref())
    }

    fn to_value(&self, instance: u64) -> Value {
        let state = match self.state {
            2 => "mapped",
            1 => "unmapped",
            _ => "pending",
        };
        Value::obj([
            ("id", element_ref(instance, self.id)),
            ("state", state.into()),
            (
                "anchor",
                self.anchor
                    .map_or(Value::Null, |(x, y)| pair(x as f64, y as f64)),
            ),
            (
                "size",
                self.size
                    .map_or(Value::Null, |(w, h)| pair(f64::from(w), f64::from(h))),
            ),
            // maximized by Super+Enter: the place and size it had before (session restore)
            (
                "maximized",
                self.maximized.map_or(Value::Null, |((x, y), (w, h))| {
                    Value::obj([
                        ("anchor", pair(x as f64, y as f64)),
                        ("size", pair(f64::from(w), f64::from(h))),
                    ])
                }),
            ),
            (
                "title",
                self.title.as_deref().map_or(Value::Null, Into::into),
            ),
            (
                "app_id",
                self.app_id.as_deref().map_or(Value::Null, Into::into),
            ),
            (
                "fullscreen",
                self.fullscreen.map_or(Value::Null, Into::into),
            ),
            // the window wants attention (opened without the focus, or its activation was refused):
            // the edge marks its tile, Super+Tab goes to it first (owner, 2026-10-31)
            ("attention", self.attention.into()),
            // minimized by its app's button: hidden until picked from the list (2026-11-07)
            ("minimized", self.minimized.into()),
            // kept on top of normal windows (`Stage` `above`), following camera pans
            ("on_top", self.on_top.into()),
        ])
    }
}

/// One copy of what the shell may know. Elements are bottom to top (Stage z-order).
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub instance: u64,
    pub outputs: Vec<(u64, Value)>,
    pub elements: Vec<(u64, Value)>,
    pub focus: Option<u64>,
    pub attention: Vec<u64>,
    /// The session is locked (`ext-session-lock`), as the compositor says; the sleep lock asks
    /// this instead of looking for a process name (M1, owner 2026-10-31).
    pub locked: bool,
    raw_outputs: Vec<RawOutput>,
    raw_elements: Vec<RawElement>,
}

/// An element as the shell names it: `[instance, element]` (D-B4, INV-STAGE-3).
pub fn element_ref(instance: u64, id: u64) -> Value {
    Value::Arr(vec![instance.into(), id.into()])
}

fn transform_name(t: Transform) -> &'static str {
    match t {
        Transform::Normal => "normal",
        Transform::R90 => "90",
        Transform::R180 => "180",
        Transform::R270 => "270",
        Transform::Flipped => "flipped",
        Transform::Flipped90 => "flipped-90",
        Transform::Flipped180 => "flipped-180",
        Transform::Flipped270 => "flipped-270",
    }
}

fn pair(a: f64, b: f64) -> Value {
    Value::Arr(vec![a.into(), b.into()])
}

impl Model {
    /// The current copy. Allocates; it runs outside Core, only for a shell that asked for it.
    pub fn of(core: &Core) -> Model {
        let instance = core.stage().instance().get();
        let raw_outputs: Vec<RawOutput> = core
            .outputs()
            .iter()
            .map(|o| RawOutput::of(core, o))
            .collect();
        let outputs = raw_outputs
            .iter()
            .map(|o| (o.id, o.to_value(instance)))
            .collect();
        let raw_elements: Vec<RawElement> = core
            .stage()
            .z_order()
            .iter()
            .map(|&id| RawElement::of(core, id))
            .collect();
        let elements = raw_elements
            .iter()
            .map(|e| (e.id, e.to_value(instance)))
            .collect();
        Model {
            instance,
            outputs,
            elements,
            focus: core.focus().target().map(|e| e.get().get()),
            attention: core
                .focus()
                .attention()
                .iter()
                .map(|e| e.get().get())
                .collect(),
            locked: false,
            raw_outputs,
            raw_elements,
        }
    }

    /// Zero-allocation check whether `core` and `locked` still match this cached snapshot verbatim.
    /// When true, `Model::of(core).with_locked(locked)` would produce zero diff events.
    pub(crate) fn matches(&self, core: &Core, locked: bool) -> bool {
        if self.locked != locked
            || self.instance != core.stage().instance().get()
            || self.focus != core.focus().target().map(|e| e.get().get())
        {
            return false;
        }
        let attn = core.focus().attention();
        if self.attention.len() != attn.len()
            || !self
                .attention
                .iter()
                .zip(attn)
                .all(|(&a, b)| a == b.get().get())
        {
            return false;
        }
        let outs = core.outputs();
        if self.raw_outputs.len() != outs.len()
            || !self
                .raw_outputs
                .iter()
                .zip(outs)
                .all(|(r, o)| r.matches(core, o))
        {
            return false;
        }
        let z = core.stage().z_order();
        if self.raw_elements.len() != z.len()
            || !self
                .raw_elements
                .iter()
                .zip(z)
                .all(|(r, &id)| r.matches(core, id))
        {
            return false;
        }
        true
    }

    /// The copy with the session's lock state, which the adapter holds (not Core).
    pub fn with_locked(mut self, locked: bool) -> Model {
        self.locked = locked;
        self
    }

    /// The Snapshot body (C7.2 Queries).
    pub fn to_value(&self) -> Value {
        let i = self.instance;
        Value::obj([
            ("instance", i.into()),
            (
                "outputs",
                Value::Arr(self.outputs.iter().map(|(_, v)| v.clone()).collect()),
            ),
            (
                "elements",
                Value::Arr(self.elements.iter().map(|(_, v)| v.clone()).collect()),
            ),
            (
                "focus",
                self.focus.map_or(Value::Null, |e| element_ref(i, e)),
            ),
            (
                "attention",
                Value::Arr(self.attention.iter().map(|&e| element_ref(i, e)).collect()),
            ),
            ("locked", self.locked.into()),
        ])
    }

    /// The events that turn `self` into `next`, in a fixed order: outputs removed, added, changed;
    /// elements removed, added, changed; the stacking order; focus; attention. Empty when nothing
    /// the shell can see changed.
    pub fn events_to(&self, next: &Model) -> Vec<Value> {
        let i = next.instance;
        let mut ev = Vec::new();
        let event =
            |name: &str, key: &str, v: Value| Value::obj([("event", name.into()), (key, v)]);
        diff(
            &self.outputs,
            &next.outputs,
            &mut ev,
            |id| event("output_removed", "output", id.into()),
            |v| event("output_added", "output", v.clone()),
            |v| event("output_changed", "output", v.clone()),
        );
        diff(
            &self.elements,
            &next.elements,
            &mut ev,
            |id| event("element_removed", "element", element_ref(i, id)),
            |v| event("element_added", "element", v.clone()),
            |v| event("element_changed", "element", v.clone()),
        );
        let order = |m: &Model| m.elements.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let (before, after) = (order(self), order(next));
        // the stacking of the elements both copies hold, compared without the ones that came or went
        let (in_before, in_after): (BTreeSet<_>, BTreeSet<_>) =
            (before.iter().collect(), after.iter().collect());
        let kept: Vec<_> = before.iter().filter(|id| in_after.contains(id)).collect();
        let kept_after: Vec<_> = after.iter().filter(|id| in_before.contains(id)).collect();
        if kept != kept_after {
            ev.push(event(
                "stacking",
                "order",
                Value::Arr(after.iter().map(|&e| element_ref(i, e)).collect()),
            ));
        }
        if self.focus != next.focus {
            ev.push(event(
                "focus",
                "element",
                next.focus.map_or(Value::Null, |e| element_ref(i, e)),
            ));
        }
        if self.attention != next.attention {
            ev.push(event(
                "attention",
                "elements",
                Value::Arr(next.attention.iter().map(|&e| element_ref(i, e)).collect()),
            ));
        }
        if self.locked != next.locked {
            ev.push(event("lock", "locked", next.locked.into()));
        }
        ev
    }
}

/// Event emitted when a client or shortcut opens the window menu for `id` at output-logical `pos`.
pub fn window_menu_event(
    core: &Core,
    id: infynitae_core::stage::ElementId,
    pos: (f64, f64),
    output: Option<infynitae_core::output::OutputId>,
) -> Value {
    let instance = core.stage().instance().get();
    let out_name = output
        .and_then(|oid| core.outputs().iter().find(|o| o.id == oid))
        .map(|o| Value::from(o.key.connector.as_str()))
        .unwrap_or(Value::Null);
    Value::obj([
        ("event", "window_menu".into()),
        ("element", element_ref(instance, id.get().get())),
        ("position", pair(pos.0, pos.1)),
        ("output", out_name),
        ("on_top", core.stage().is_above(id).into()),
        ("maximized", core.is_maximized(id).into()),
        ("fullscreen", core.fullscreen_of(id).is_some().into()),
    ])
}

/// Event emitted when a plain right-click lands on empty canvas (desktop context menu).
pub fn desktop_menu_event(
    core: &Core,
    output: infynitae_core::output::OutputId,
    pos: (f64, f64),
) -> Value {
    let out_name = core
        .outputs()
        .iter()
        .find(|o| o.id == output)
        .map(|o| Value::from(o.key.connector.as_str()))
        .unwrap_or(Value::Null);
    Value::obj([
        ("event", "desktop_menu".into()),
        ("position", pair(pos.0, pos.1)),
        ("output", out_name),
    ])
}

fn diff(
    before: &[(u64, Value)],
    after: &[(u64, Value)],
    ev: &mut Vec<Value>,
    removed: impl Fn(u64) -> Value,
    added: impl Fn(&Value) -> Value,
    changed: impl Fn(&Value) -> Value,
) {
    // by id, so a refresh of n elements costs O(n log n), not O(n²)
    let b: BTreeMap<u64, &Value> = before.iter().map(|(k, v)| (*k, v)).collect();
    let a: BTreeMap<u64, &Value> = after.iter().map(|(k, v)| (*k, v)).collect();
    for id in b.keys() {
        if !a.contains_key(id) {
            ev.push(removed(*id));
        }
    }
    for (id, v) in after {
        match b.get(id) {
            None => ev.push(added(v)),
            Some(old) if *old != v => ev.push(changed(v)),
            Some(_) => {}
        }
    }
}

/// The `layers` diagnostic: for each mapped window, its geometry and surfaces (role, offset,
/// size, mapped) as the last snapshot holds them, and per output the physical rects those
/// surfaces are drawn at (the render list, built here without recording it as a frame). For
/// finding a surface drawn where the app did not put it.
pub fn layers(core: &Core) -> Value {
    use infynitae_core::render::ProjectionFrame;
    use infynitae_core::snapshot::SurfaceRole;
    let instance = core.stage().instance().get();
    let stage = core.stage();
    let frames: Vec<(u64, ProjectionFrame)> = core
        .outputs()
        .iter()
        .filter_map(|o| Some((o.id.get(), ProjectionFrame::build(core.view(o.id)?, stage))))
        .collect();
    let windows = stage
        .z_order()
        .iter()
        .filter_map(|&id| {
            let tree = stage.tree(id)?;
            let anchor = stage.anchor(id)?;
            let g = tree.geometry;
            let surfaces = tree
                .surfaces
                .iter()
                .map(|s| {
                    let (role, parent, offset) = match s.role {
                        SurfaceRole::Root => ("root", Value::Null, (0, 0)),
                        SurfaceRole::Subsurface { parent, offset } => {
                            ("subsurface", (parent as u64).into(), (offset.x, offset.y))
                        }
                        SurfaceRole::Popup { position, .. } => {
                            ("popup", Value::Null, (position.x, position.y))
                        }
                    };
                    Value::obj([
                        ("key", s.key.raw().get().into()),
                        ("role", role.into()),
                        ("parent", parent),
                        ("offset", pair(f64::from(offset.0), f64::from(offset.1))),
                        ("size", pair(f64::from(s.size.w), f64::from(s.size.h))),
                        ("mapped", s.mapped.into()),
                    ])
                })
                .collect();
            let drawn = frames
                .iter()
                .flat_map(|(out, f)| {
                    f.entries.iter().filter(|e| e.element == id).map(move |e| {
                        Value::obj([
                            ("output", (*out).into()),
                            ("key", e.surface.raw().get().into()),
                            ("origin", pair(e.origin.x as f64, e.origin.y as f64)),
                            ("size", pair(f64::from(e.size.w), f64::from(e.size.h))),
                            (
                                "rect",
                                Value::Arr(vec![
                                    (e.rect.x0 as f64).into(),
                                    (e.rect.y0 as f64).into(),
                                    (e.rect.x1 as f64).into(),
                                    (e.rect.y1 as f64).into(),
                                ]),
                            ),
                        ])
                    })
                })
                .collect();
            let app = stage.meta(id).and_then(|m| m.app_id.clone());
            Some(Value::obj([
                ("id", element_ref(instance, id.get().get())),
                ("app_id", app.map_or(Value::Null, |a| a.as_str().into())),
                ("anchor", pair(anchor.x as f64, anchor.y as f64)),
                (
                    "geometry",
                    Value::Arr(vec![
                        f64::from(g.loc.x).into(),
                        f64::from(g.loc.y).into(),
                        f64::from(g.size.w).into(),
                        f64::from(g.size.h).into(),
                    ]),
                ),
                ("surfaces", Value::Arr(surfaces)),
                ("drawn", Value::Arr(drawn)),
            ]))
        })
        .collect();
    Value::obj([("windows", Value::Arr(windows))])
}

#[cfg(test)]
mod tests {
    use super::*;
    use infynitae_core::navigation::PersistedCameras;

    /// M1 (owner, 2026-10-31): the snapshot says whether the session is locked, and a change of
    /// it is an event, so the sleep lock asks the compositor instead of a process name.
    #[test]
    fn the_snapshot_says_whether_the_session_is_locked() {
        let (core, _input, _shell, _token) = Core::new(PersistedCameras::default());
        let open = Model::of(&core);
        assert_eq!(open.to_value().get("locked"), Some(&Value::Bool(false)));
        let locked = Model::of(&core).with_locked(true);
        assert_eq!(locked.to_value().get("locked"), Some(&Value::Bool(true)));
        let ev = open.events_to(&locked);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].get("event"), Some(&Value::Str("lock".into())));
        assert_eq!(ev[0].get("locked"), Some(&Value::Bool(true)));
    }

    #[test]
    fn matches_detects_every_shell_visible_change() {
        use infynitae_core::geom::{LocalPoint, LocalRect, LocalSize};
        use infynitae_core::output::{OutputDescriptor, OutputKey};
        use infynitae_core::snapshot::{
            InputRegion, SnapshotSurface, SurfaceKey, SurfaceRole, SurfaceTree,
        };
        use infynitae_core::{NavigateTo, ShellCommand, ShellStream};

        let make_tree = |k: u64, w: i32, h: i32, mapped: bool| SurfaceTree {
            geometry: LocalRect {
                loc: LocalPoint::default(),
                size: LocalSize { w, h },
            },
            surfaces: vec![SnapshotSurface {
                key: SurfaceKey::from_raw(std::num::NonZeroU64::new(k).unwrap()),
                role: SurfaceRole::Root,
                size: if mapped {
                    LocalSize { w, h }
                } else {
                    LocalSize::default()
                },
                mapped,
                input: InputRegion::Infinite,
                frame_requested: false,
            }],
        };

        let (mut core, mut input, mut shell, mut tok) = Core::new(PersistedCameras::default());
        let (out, _) = core
            .output_connected(
                &mut tok,
                OutputDescriptor {
                    key: OutputKey {
                        device: "d".into(),
                        connector: "DP-1".into(),
                        make: "M".into(),
                        model: "X".into(),
                        serial: None,
                    },
                    mode: (1920, 1080),
                    transform: Transform::Normal,
                    scale_120: 120,
                    refresh_mhz: 60_000,
                },
            )
            .unwrap();
        let w1 = core.toplevel_created();
        let _ = core.toplevel_metadata(w1, Some("One"), Some("app.one"));
        let _ = core
            .toplevel_committed(w1, make_tree(1, 400, 300, false))
            .unwrap();
        let _ = core
            .toplevel_committed(w1, make_tree(1, 400, 300, true))
            .unwrap();
        let w2 = core.toplevel_created();
        let _ = core.toplevel_metadata(w2, Some("Two"), Some("app.two"));
        let _ = core
            .toplevel_committed(w2, make_tree(2, 400, 300, false))
            .unwrap();
        let _ = core
            .toplevel_committed(w2, make_tree(2, 400, 300, true))
            .unwrap();

        let snap = |core: &Core| Model::of(core);
        assert!(snap(&core).matches(&core, false));
        assert!(!snap(&core).matches(&core, true), "lock state");

        let m = snap(&core);
        let _ = core.toplevel_metadata(w1, Some("One-edited"), Some("app.one"));
        assert!(!m.matches(&core, false), "title change");

        let m = snap(&core);
        let _ = core.toplevel_metadata(w1, Some("One-edited"), Some("app.other"));
        assert!(!m.matches(&core, false), "app_id change");

        let m = snap(&core);
        let _ = core
            .toplevel_committed(w1, make_tree(1, 500, 350, true))
            .unwrap();
        assert!(!m.matches(&core, false), "size change");

        let eref = |core: &Core, element: ElementId| infynitae_core::stage::ElementRef {
            instance: core.stage().instance(),
            element,
        };
        let r1 = eref(&core, w1);
        let r2 = eref(&core, w2);

        let m = snap(&core);
        let _ = core
            .shell_command(
                &mut shell,
                ShellCommand::MoveElement {
                    element: r1,
                    to: (100.0, 200.0),
                    stream: ShellStream::Atomic,
                },
            )
            .unwrap();
        assert!(!m.matches(&core, false), "anchor change");

        let m = snap(&core);
        let _ = core
            .shell_command(
                &mut shell,
                ShellCommand::Navigate {
                    output: out,
                    to: NavigateTo::Canvas(300.0, 400.0),
                    zoom: Some(1.5),
                    stream: ShellStream::Atomic,
                },
            )
            .unwrap();
        assert!(!m.matches(&core, false), "camera change");

        let m = snap(&core);
        let _ = core
            .shell_command(&mut shell, ShellCommand::Focus { element: r1 })
            .unwrap();
        assert!(!m.matches(&core, false), "focus/stacking change");

        let m = snap(&core);
        let _ = core.set_focus(&mut input, Some(w2));
        assert!(!m.matches(&core, false), "focus change");

        let m = snap(&core);
        let _ = core
            .shell_command(
                &mut shell,
                ShellCommand::KeepOnTop {
                    element: r1,
                    on: Some(true),
                },
            )
            .unwrap();
        assert!(!m.matches(&core, false), "on_top change");

        let m = snap(&core);
        let _ = core
            .shell_command(&mut shell, ShellCommand::MinimizeElement { element: r2 })
            .unwrap();
        assert!(!m.matches(&core, false), "minimized change");

        let m = snap(&core);
        let _ = core.toplevel_destroyed(w2);
        assert!(!m.matches(&core, false), "element removed");
    }
}
