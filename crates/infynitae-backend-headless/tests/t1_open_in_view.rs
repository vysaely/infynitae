//! New windows open where the user sees them (owner, 2026-11-09): a window the camera does not
//! come to (an app opened it, it is a child, or TELEPORT_ON_OPEN is off) and that the placement
//! put mostly outside the view is brought into it; one mostly in view stays beside the others.

mod common;

use common::input::*;
use infynitae_core::stage::ElementId;

fn rect(r: &Rig, id: ElementId) -> (i64, i64, i64, i64) {
    let core = r.ls.state.core();
    let a = core.stage().anchor(id).unwrap();
    let g = core.stage().tree(id).unwrap().geometry;
    (
        a.x,
        a.y,
        a.x + i64::from(g.size.w),
        a.y + i64::from(g.size.h),
    )
}

/// The usable view `(x0, y0, x1, y1)` of the first output in Canvas pixels (no layers here).
fn view(r: &Rig) -> (i64, i64, i64, i64) {
    let core = r.ls.state.core();
    let o = &core.outputs()[0];
    let camera = core.cameras().camera_for_output(o.id).unwrap();
    let c = core.cameras().center(camera).unwrap();
    let z = core.cameras().zoom(camera).unwrap();
    let (w, h) = o.logical_extent();
    let (cx, cy) = (c.x as f64 / 65536.0, c.y as f64 / 65536.0);
    let (x0, y0) = (cx - w / 2.0 / z, cy - h / 2.0 / z);
    (
        x0.ceil() as i64,
        y0.ceil() as i64,
        (x0 + w / z).floor() as i64,
        (y0 + h / z).floor() as i64,
    )
}

/// The part of `r` inside `v`, as a share of `r`.
fn seen(r: (i64, i64, i64, i64), v: (i64, i64, i64, i64)) -> f64 {
    let w = (r.2.min(v.2) - r.0.max(v.0)).max(0);
    let h = (r.3.min(v.3) - r.1.max(v.1)).max(0);
    (w * h) as f64 / ((r.2 - r.0) * (r.3 - r.1)) as f64
}

fn open(r: &mut Rig, label: &'static str, size: (i32, i32)) -> ElementId {
    let qh = r.ls.qh.clone();
    r.ls.probe.toplevel(&qh, label, size, 0);
    r.ls.pump();
    r.frame();
    *r.ls.state.core().stage().mapped_elements().last().unwrap()
}

fn bring(r: &mut Rig, id: ElementId) {
    infynitae_backend_headless::bring_into_view(&mut r.ls.state, &mut r.ls.input, id)
        .expect("bring into view");
    r.frame();
}

fn cluster() -> Rig {
    let mut r = Rig::x8();
    r.ls.state
        .core_mut()
        .set_placement_policy(infynitae_core::PlacementPolicy::ClusterTiling);
    r
}

fn overlaps(a: (i64, i64, i64, i64), b: (i64, i64, i64, i64)) -> bool {
    a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3
}

/// Under ClusterTiling, when the view is already full of windows, bring_into_view never drags
/// the new window on top of existing windows — it stays at its non-overlapping cluster spot.
#[test]
fn a_window_placed_outside_a_full_view_does_not_overlap_existing_windows() {
    let mut r = cluster();
    let mut existing = Vec::new();
    for l in ["A", "B", "C", "D"] {
        existing.push(open(&mut r, l, (900, 480)));
    }
    let picker = open(&mut r, "Picker", (700, 500));
    let before = rect(&r, picker);
    bring(&mut r, picker);
    let after = rect(&r, picker);
    assert_eq!(after, before, "must not be dragged onto a full viewport");
    for e in existing {
        assert!(
            !overlaps(after, rect(&r, e)),
            "picker {after:?} overlaps {:?} after bring_into_view",
            rect(&r, e)
        );
    }
}

/// A window already in view is left where it is.
#[test]
fn a_window_in_view_stays() {
    let mut r = cluster();
    let w = *r.ls.state.core().stage().mapped_elements().last().unwrap();
    let before = rect(&r, w);
    bring(&mut r, w);
    assert_eq!(rect(&r, w), before);
}

/// Under ClusterTiling, a second window placed beside the first never overlaps it even after
/// bring_into_view (zero overlap beats pulling into a crowded viewport).
#[test]
fn a_window_brought_into_view_never_overlaps_first_window() {
    let mut r = cluster();
    let w = *r.ls.state.core().stage().mapped_elements().last().unwrap();
    let b = open(&mut r, "B", (800, 600));
    bring(&mut r, b);
    let (rb, rw) = (rect(&r, b), rect(&r, w));
    assert!(
        !overlaps(rb, rw),
        "B {rb:?} must not overlap W {rw:?} after bring_into_view"
    );
}

/// When a window is outside the view and there IS a non-overlapping spot inside the view,
/// bring_into_view moves it into the view without covering any other window.
#[test]
fn a_window_outside_view_moves_in_when_free_room_exists() {
    let mut r = cluster();
    let w = *r.ls.state.core().stage().mapped_elements().last().unwrap();
    let small = open(&mut r, "Small", (300, 200));
    // Place Small far off-screen while the viewport still has free corner room around W.
    let eref = infynitae_core::stage::ElementRef {
        instance: r.ls.state.core().stage().instance(),
        element: small,
    };
    let fx =
        r.ls.state
            .core_mut()
            .shell_command(
                &mut r.ls.shell,
                infynitae_core::ShellCommand::MoveElement {
                    element: eref,
                    to: (5000.0, 5000.0),
                    stream: infynitae_core::ShellStream::Atomic,
                },
            )
            .unwrap();
    r.ls.state.apply(&fx);
    r.frame();
    bring(&mut r, small);
    let (rs, rw, v) = (rect(&r, small), rect(&r, w), view(&r));
    assert!(seen(rs, v) > 0.99, "Small {rs:?} moved into view {v:?}");
    assert!(!overlaps(rs, rw), "Small {rs:?} must not overlap W {rw:?}");
}

/// A window larger than the view shows its top left corner when alone, and never buries an
/// existing window under ClusterTiling.
#[test]
fn a_window_larger_than_the_view_shows_its_top_left_without_burying_others() {
    let mut r = cluster();
    let w = *r.ls.state.core().stage().mapped_elements().last().unwrap();
    let big = open(&mut r, "Big", (3000, 2000));
    bring(&mut r, big);
    assert!(
        !overlaps(rect(&r, big), rect(&r, w)),
        "Big {:?} must not bury W {:?}",
        rect(&r, big),
        rect(&r, w)
    );
}
