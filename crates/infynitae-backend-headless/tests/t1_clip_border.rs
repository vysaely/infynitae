//! A window is drawn inside its window geometry only (CLIP_TO_GEOMETRY): the margins apps keep
//! around it for shadows and resize handles are not shown, so pixels the app left there are never
//! seen (owner, 2026-10-27: black blocks beside Discord's windows, gone after a resize). Its
//! border (BORDER_WIDTH) lies just outside the geometry, in the focused or unfocused colour.

mod common;

use common::input::*;
use infynitae_core::geom::{CanvasPos, Q16_ONE};
use infynitae_wayland::convert::{self, OutputElement};
use smithay::backend::renderer::element::Element;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::utils::Scale;

/// W: 800×600 content in a surface with a 20 px shadow margin on every side.
fn w_geometry(r: &Rig) -> (i32, i32, i32, i32) {
    let core = r.ls.state.core();
    let w = *core.stage().mapped_elements().last().unwrap();
    let a = core.stage().anchor(w).unwrap();
    let view = core.view(r.ls.output()).unwrap();
    let p = view.project(CanvasPos {
        x: a.x * Q16_ONE,
        y: a.y * Q16_ONE,
    });
    let (x, y) = (p.x.round() as i32, p.y.round() as i32);
    (x, y, x + 800, y + 600)
}

type Rects = Vec<smithay::utils::Rectangle<i32, smithay::utils::Physical>>;

/// The frame's surface rects and solid rects.
fn frame(r: &mut Rig) -> (Rects, Rects) {
    let o = r.ls.output();
    let mut renderer = PixmanRenderer::new().expect("pixman");
    let (elements, k) =
        convert::output_elements(&mut r.ls.state, &mut renderer, o).expect("elements");
    let mut surfaces = Vec::new();
    let mut solids = Vec::new();
    for e in &elements {
        match e {
            OutputElement::Surface(s) => surfaces.push(s.geometry(Scale::from(k))),
            OutputElement::Solid(s) => solids.push(s.geometry(Scale::from(k))),
            _ => {}
        }
    }
    (surfaces, solids)
}

#[test]
fn a_window_is_drawn_inside_its_geometry_with_its_border_just_outside() {
    let mut r = Rig::x8();
    r.ls.state.border_width = 1;
    let (x0, y0, x1, y1) = w_geometry(&r);
    let (surfaces, solids) = frame(&mut r);

    // the root surface, 840×640 with its margins, is cut to the 800×600 geometry
    assert_eq!(surfaces.len(), 1);
    let s = surfaces[0];
    assert_eq!(
        (s.loc.x, s.loc.y, s.loc.x + s.size.w, s.loc.y + s.size.h),
        (x0, y0, x1, y1),
        "drawn exactly over the window geometry, not its shadow margins"
    );

    // a 1 px border on the four sides, outside the geometry
    let border: Vec<_> = solids
        .iter()
        .map(|b| (b.loc.x, b.loc.y, b.loc.x + b.size.w, b.loc.y + b.size.h))
        .filter(|&(bx0, by0, bx1, by1)| {
            bx0 >= x0 - 1 && by0 >= y0 - 1 && bx1 <= x1 + 1 && by1 <= y1 + 1
        })
        .collect();
    assert_eq!(
        border,
        vec![
            (x0 - 1, y0 - 1, x1 + 1, y0),
            (x0 - 1, y1, x1 + 1, y1 + 1),
            (x0 - 1, y0, x0, y1),
            (x1, y0, x1 + 1, y1),
        ]
    );
}

#[test]
fn with_clip_to_geometry_off_the_whole_surface_is_drawn() {
    let mut r = Rig::x8();
    r.ls.state.clip_to_geometry = false;
    let (x0, y0, x1, y1) = w_geometry(&r);
    let (surfaces, _) = frame(&mut r);
    let s = surfaces[0];
    assert_eq!(
        (s.loc.x, s.loc.y, s.loc.x + s.size.w, s.loc.y + s.size.h),
        (x0 - 20, y0 - 20, x1 + 20, y1 + 20)
    );
}

/// SQUARE_CORNERS: a window is told it is tiled on every side, so an app that rounds its corners
/// draws them square, flush with the border; switched off, it is told nothing of the kind.
#[test]
fn windows_are_told_they_are_tiled_unless_square_corners_is_off() {
    const TILED: [u32; 4] = [5, 6, 7, 8];
    let mut r = Rig::x8();
    let states = |r: &Rig, label: &str| {
        let idx =
            r.ls.probe
                .surfaces
                .iter()
                .position(|s| s.label == label)
                .unwrap();
        r.ls.probe
            .toplevel_states
            .iter()
            .rev()
            .find(|(i, _)| *i == idx)
            .map(|(_, s)| s.clone())
            .unwrap()
    };
    assert!(TILED.iter().all(|t| states(&r, "W").contains(t)));

    r.ls.state.square_corners = false;
    let qh = r.ls.qh.clone();
    r.ls.probe.toplevel(&qh, "X", (300, 200), 0);
    r.ls.pump();
    r.frame();
    assert!(TILED.iter().all(|t| !states(&r, "X").contains(t)));
}

/// The border follows the focus: when the window loses it, the border's colour changes and so
/// does its commit, which is what makes the damage tracker repaint it (2026-10-27: the border
/// kept its focused colour after the focus moved).
#[test]
fn the_border_is_repainted_when_the_focus_moves() {
    use smithay::backend::renderer::element::solid::SolidColorRenderElement;
    let mut r = Rig::x8();
    r.ls.state.border_width = 1;
    let border = |r: &mut Rig| {
        let o = r.ls.output();
        let mut renderer = PixmanRenderer::new().expect("pixman");
        let (elements, _) =
            convert::output_elements(&mut r.ls.state, &mut renderer, o).expect("elements");
        let solid: Vec<&SolidColorRenderElement> = elements
            .iter()
            .filter_map(|e| match e {
                OutputElement::Solid(s) => Some(s),
                _ => None,
            })
            .collect();
        let first = solid.first().copied().expect("a border");
        (first.color(), first.current_commit())
    };
    let w = *r.ls.state.core().stage().mapped_elements().last().unwrap();
    infynitae_backend_headless::set_focus(&mut r.ls.state, &mut r.ls.input, Some(w)).unwrap();
    let (on, c_on) = border(&mut r);
    assert_eq!(on, r.ls.state.border_active);
    infynitae_backend_headless::set_focus(&mut r.ls.state, &mut r.ls.input, None).unwrap();
    let (off, c_off) = border(&mut r);
    assert_eq!(off, r.ls.state.border_inactive);
    assert_ne!(c_on, c_off, "a new colour is a new commit");
    // unchanged: the same commit, nothing to repaint
    assert_eq!(border(&mut r).1, c_off);
}

/// A window's menu that opens over its edge is drawn over the window's border, not under it
/// (2026-10-27: the border line crossed Thunar's context menu). Front to back, the border comes
/// after every surface of its window, popups included.
#[test]
fn a_menu_over_the_windows_edge_covers_its_border() {
    use common::PopupSpec;
    let mut r = Rig::x8();
    r.ls.state.border_width = 1;
    let qh = r.ls.qh.clone();
    let w_idx =
        r.ls.probe
            .surfaces
            .iter()
            .position(|s| s.label == "W")
            .unwrap();
    // a 200 x 300 menu anchored at W's bottom edge (W: 800 x 600 inside a 20 px margin)
    r.ls.probe.popup(
        &qh,
        "M",
        w_idx,
        PopupSpec {
            content: (200, 300),
            shadow: 0,
            anchor_rect: (100, 590, 1, 1),
            slide: false,
        },
    );
    r.ls.pump();
    r.frame();
    let o = r.ls.output();
    let mut renderer = PixmanRenderer::new().expect("pixman");
    let (elements, _) =
        convert::output_elements(&mut r.ls.state, &mut renderer, o).expect("elements");
    let kinds: Vec<&str> = elements
        .iter()
        .filter_map(|e| match e {
            OutputElement::Surface(_) => Some("surface"),
            OutputElement::Solid(_) => Some("border"),
            _ => None,
        })
        .collect();
    let surfaces = kinds.iter().filter(|k| **k == "surface").count();
    assert_eq!(surfaces, 2, "the window and its menu: {kinds:?}");
    let first_border = kinds.iter().position(|k| *k == "border").expect("a border");
    let last_surface = kinds.iter().rposition(|k| *k == "surface").unwrap();
    assert!(
        first_border > last_surface,
        "front to back the border is behind the window and its menu: {kinds:?}"
    );
}

/// A window that goes away takes its border with it at once (owner, 2026-10-29: a border outline
/// stayed on screen for a moment after a Steam window closed). The border is drawn just outside
/// the window, so the next frame must repaint those four strips too, not only the window: the
/// damage after an unmap and after a destroy covers every side of the old border.
#[test]
fn a_closed_windows_border_is_repainted_in_the_next_frame() {
    use smithay::backend::renderer::damage::OutputDamageTracker;
    use smithay::utils::{Rectangle, Transform};
    for destroy in [false, true] {
        let mut r = Rig::x8();
        r.ls.state.border_width = 1;
        let (x0, y0, x1, y1) = w_geometry(&r);
        let sides = [
            (x0 - 1, y0 - 1, x1 + 1, y0),
            (x0 - 1, y1, x1 + 1, y1 + 1),
            (x0 - 1, y0, x0, y1),
            (x1, y0, x1 + 1, y1),
        ];
        let o = r.ls.output();
        let mut renderer = PixmanRenderer::new().expect("pixman");
        let (before, k) =
            convert::output_elements(&mut r.ls.state, &mut renderer, o).expect("elements");
        let mut tracker =
            OutputDamageTracker::new((x1 + 64, y1 + 64), Scale::from(k), Transform::Normal);
        tracker.damage_output(1, &before).expect("first frame");

        let w_idx =
            r.ls.probe
                .surfaces
                .iter()
                .position(|s| s.label == "W")
                .unwrap();
        if destroy {
            r.ls.probe.destroy_toplevel(w_idx);
        } else {
            r.ls.probe.unmap(w_idx);
        }
        r.ls.pump();
        r.frame();
        let (after, _) =
            convert::output_elements(&mut r.ls.state, &mut renderer, o).expect("elements");
        assert!(
            !after.iter().any(|e| matches!(e, OutputElement::Solid(_))),
            "no border without the window (destroy: {destroy})"
        );
        let (damage, _) = tracker.damage_output(1, &after).expect("second frame");
        let damage = damage.cloned().unwrap_or_default();
        for (sx0, sy0, sx1, sy1) in sides {
            let side = Rectangle::new((sx0, sy0).into(), (sx1 - sx0, sy1 - sy0).into());
            let covered: i64 = damage
                .iter()
                .filter_map(|d| d.intersection(side))
                .map(|i| i64::from(i.size.w) * i64::from(i.size.h))
                .sum();
            assert!(
                covered >= i64::from(side.size.w) * i64::from(side.size.h),
                "the old border side {side:?} is repainted (destroy: {destroy}): {damage:?}"
            );
        }
    }
}

#[test]
fn the_accent_draws_the_focused_border_and_border_active_does_not() {
    use smithay::backend::renderer::element::solid::SolidColorRenderElement;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempHome(std::path::PathBuf);
    impl TempHome {
        fn new() -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let p = std::env::temp_dir().join(format!(
                "infynitae-border-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(p.join(".config/infynitae")).unwrap();
            Self(p)
        }
        fn write_cfg(&self, text: &str) {
            std::fs::write(self.0.join(".config/infynitae/config"), text).unwrap();
        }
    }
    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let focused_borders = |cfg_text: &str| {
        let home = TempHome::new();
        home.write_cfg(cfg_text);
        let mut r = Rig::x8();
        r.ls.state.set_config_home(home.0.clone());
        r.ls.state.reload_config();
        let w = *r.ls.state.core().stage().mapped_elements().last().unwrap();
        infynitae_backend_headless::set_focus(&mut r.ls.state, &mut r.ls.input, Some(w)).unwrap();
        let o = r.ls.output();
        let mut renderer = PixmanRenderer::new().expect("pixman");
        let (elements, k) =
            convert::output_elements(&mut r.ls.state, &mut renderer, o).expect("elements");
        elements
            .iter()
            .filter_map(|e| match e {
                OutputElement::Solid(s) => {
                    let g = SolidColorRenderElement::geometry(s, Scale::from(k));
                    Some((g.loc.x, g.loc.y, g.size.w, g.size.h, s.color()))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };

    let base: String = include_str!("../../../config/config")
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            !t.starts_with("ACCENT=") && !t.starts_with("LOCK_WHEN_AWAY=")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let old_cfg = format!(
        "{base}\nBORDER_WIDTH=\"1\"\nBORDER_ACTIVE=\"#cc70a9\"\nBORDER_INACTIVE=\"#452e3c\"\n"
    );
    let new_cfg =
        format!("{base}\nBORDER_WIDTH=\"1\"\nACCENT=\"#cc70a9\"\nBORDER_INACTIVE=\"#452e3c\"\n");
    let both_cfg = format!(
        "{base}\nBORDER_WIDTH=\"1\"\nACCENT=\"#1188ee\"\nBORDER_ACTIVE=\"#cc70a9\"\nBORDER_INACTIVE=\"#452e3c\"\n"
    );

    // BORDER_ACTIVE, ACCENT's old name, is converted at update (live/config-renames) and not read
    let shipped = infynitae_wayland::parse_color_hex("#7aa2f7").unwrap();
    let old_b = focused_borders(&old_cfg);
    assert_eq!(old_b.len(), 4);
    assert!(old_b.iter().all(|b| b.4 == shipped));
    let accent = infynitae_wayland::parse_color_hex("#cc70a9").unwrap();
    let new_b = focused_borders(&new_cfg);
    assert_eq!(new_b.len(), 4);
    assert!(new_b.iter().all(|b| b.4 == accent));

    let both_b = focused_borders(&both_cfg);
    let win_color = infynitae_wayland::parse_color_hex("#1188ee").unwrap();
    assert_eq!(both_b.len(), 4);
    assert!(both_b.iter().all(|b| b.4 == win_color));
}

#[test]
fn border_state_is_cleared_when_toplevel_is_destroyed() {
    let mut r = Rig::x8();
    r.ls.state.border_width = 1;
    r.ls.state.window_corners = 8.0;
    r.ls.state.corners_drawn = true;
    let w_id = *r.ls.state.core().stage().mapped_elements().last().unwrap();
    let _ = frame(&mut r);
    assert!(
        r.ls.state.border_state.contains_key(&w_id),
        "border state recorded after drawing"
    );

    let w_idx =
        r.ls.probe
            .surfaces
            .iter()
            .position(|s| s.label == "W")
            .unwrap();
    r.ls.probe.destroy_toplevel(w_idx);
    r.ls.pump();
    assert!(
        !r.ls.state.border_state.contains_key(&w_id),
        "border state removed when toplevel is destroyed"
    );
}

#[test]
fn multi_window_borders_rounding_and_commit_counters() {
    let mut r = Rig::x8();
    // Add a second mapped toplevel (W2) with a subsurface so we exercise multiple contiguous runs.
    let qh = r.ls.qh.clone();
    let w2 = r.ls.probe.toplevel(&qh, "W2", (400, 300), 10);
    r.ls.pump();
    let _sub =
        r.ls.probe
            .subsurface(&qh, "S2", w2, (20, 20), (80, 60), false);
    r.ls.probe.surfaces[w2].wl.commit();
    r.ls.pump();
    r.frame();

    r.ls.state.border_width = 1;
    r.ls.state.window_corners = 8.0;
    r.ls.state.corners_drawn = true;
    let o = r.ls.output();
    let mut renderer = PixmanRenderer::new().expect("pixman");

    let mapped: Vec<_> = r.ls.state.core().stage().mapped_elements().to_vec();
    assert_eq!(mapped.len(), 2);
    let w_back = mapped[0];
    let w_front = mapped[1];
    infynitae_backend_headless::set_focus(&mut r.ls.state, &mut r.ls.input, Some(w_front)).unwrap();

    let (els1, _) = convert::output_elements(&mut r.ls.state, &mut renderer, o).expect("frame 1");
    // Expected front-to-back order: W2 (2 surfaces) -> W2 border (4 solids) -> W (1 surface) -> W border (4 solids)
    let kinds: Vec<char> = els1
        .iter()
        .map(|e| match e {
            OutputElement::Surface(_) => 'S',
            OutputElement::Solid(_) => 'B',
            _ => 'C',
        })
        .collect();
    assert_eq!(
        kinds,
        vec!['S', 'S', 'B', 'B', 'B', 'B', 'S', 'B', 'B', 'B', 'B']
    );
    // All 3 window surfaces + 8 border pieces are rounded.
    assert_eq!(r.ls.state.rounding.len(), 11);

    let c1_front = r.ls.state.border_state[&w_front].commit;
    let c1_back = r.ls.state.border_state[&w_back].commit;
    let ids1_front = r.ls.state.border_state[&w_front].ids.clone();

    // Unchanged second frame keeps IDs and commit counter identical.
    let _ = convert::output_elements(&mut r.ls.state, &mut renderer, o).expect("frame 2");
    assert_eq!(r.ls.state.border_state[&w_front].commit, c1_front);
    assert_eq!(r.ls.state.border_state[&w_back].commit, c1_back);
    assert_eq!(r.ls.state.border_state[&w_front].ids, ids1_front);

    // Changing focus bumps commit counter on both the newly focused and unfocused windows.
    infynitae_backend_headless::set_focus(&mut r.ls.state, &mut r.ls.input, Some(w_back)).unwrap();
    let _ = convert::output_elements(&mut r.ls.state, &mut renderer, o).expect("frame 3");
    assert_ne!(r.ls.state.border_state[&w_front].commit, c1_front);
    assert_ne!(r.ls.state.border_state[&w_back].commit, c1_back);
    let c3_front = r.ls.state.border_state[&w_front].commit;

    // Changing corner radius bumps commit counter too.
    r.ls.state.window_corners = 0.0;
    let _ = convert::output_elements(&mut r.ls.state, &mut renderer, o).expect("frame 4");
    assert_ne!(r.ls.state.border_state[&w_front].commit, c3_front);
    assert!(r.ls.state.rounding.is_empty());
}
