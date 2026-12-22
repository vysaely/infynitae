//! Cluster magnet (owner, 2026-11-29, in place of the grid; `BIND_CLUSTER_LAYOUT`, no default
//! key, and `infynitae msg arrange magnet`), with real clients: the window nearest the middle of
//! the focused window's cluster stays, the others close up around it 12 px apart, nearest first,
//! each keeping its side where it can and filling the free space a later one fits. Every window
//! keeps its size (no configure asks for another); nothing moves unless asked.

mod common;

use common::Lockstep;
use common::input::*;
use infynitae_backend_headless::keyboard_key;
use infynitae_core::ShellCommand;
use infynitae_core::arrange::ClusterLayout;
use infynitae_core::input::keys::{KEY_G, KEY_LEFTMETA, KeyAction, UserBindings, parse_chord};
use infynitae_core::stage::{ElementId, ElementRef};

type Rect = (i64, i64, i64, i64);
/// A window to open: its size and where it is put.
type Win = ((i32, i32), (i64, i64));

/// Maps a `size` window labelled `label`, a child of the probe's window `parent` when given.
fn open(
    r: &mut Rig,
    label: &'static str,
    size: (i32, i32),
    parent: Option<usize>,
) -> (ElementId, usize) {
    let qh = r.ls.qh.clone();
    let idx = r.ls.probe.toplevel(&qh, label, size, 0);
    if let Some(p) = parent {
        let parent_tl = r.ls.probe.surfaces[p].toplevel.clone().unwrap();
        r.ls.probe.surfaces[idx]
            .toplevel
            .as_ref()
            .unwrap()
            .set_parent(Some(&parent_tl));
    }
    r.ls.pump();
    r.frame();
    let id = *r.ls.state.core().stage().mapped_elements().last().unwrap();
    (id, idx)
}

fn eref(r: &Rig, id: ElementId) -> ElementRef {
    ElementRef {
        instance: r.ls.state.core().stage().instance(),
        element: id,
    }
}

fn rect(r: &Rig, id: ElementId) -> Rect {
    let core = r.ls.state.core();
    let a = core.stage().anchor(id).unwrap();
    let s = core.stage().tree(id).unwrap().geometry.size;
    (a.x, a.y, i64::from(s.w), i64::from(s.h))
}

fn shell(r: &mut Rig, cmd: ShellCommand) {
    let fx =
        r.ls.state
            .core_mut()
            .shell_command(&mut r.ls.shell, cmd)
            .unwrap();
    r.ls.state.apply(&fx);
    r.ls.pump();
    r.frame();
}

fn place(r: &mut Rig, id: ElementId, (x, y): (i64, i64)) {
    let element = eref(r, id);
    shell(
        r,
        ShellCommand::MoveElement {
            element,
            to: (x as f64, y as f64),
            stream: infynitae_core::ShellStream::Atomic,
        },
    );
}

/// Opens one window per `(size, at)`, places it at `at` and focuses the last one.
fn scatter(r: &mut Rig, wins: &[Win]) -> Vec<(ElementId, usize)> {
    const LABELS: [&str; 10] = ["A", "B", "C", "D", "E", "F", "G", "H", "I", "J"];
    let ids: Vec<_> = wins
        .iter()
        .enumerate()
        .map(|(i, &(size, _))| open(r, LABELS[i], size, None))
        .collect();
    for (&(id, _), &(_, at)) in ids.iter().zip(wins) {
        place(r, id, at);
    }
    let element = eref(r, ids.last().unwrap().0);
    shell(r, ShellCommand::Focus { element });
    ids
}

/// Super+G bound to the layout, as `BIND_CLUSTER_LAYOUT="SUPER+G"` does, and pressed.
fn press_layout_key(r: &mut Rig) {
    let chord = parse_chord("SUPER+G").unwrap();
    r.ls.state.core_mut().set_key_bindings(UserBindings {
        chords: vec![(chord, Some(KeyAction::ArrangeCluster))],
        moved: vec![KeyAction::ArrangeCluster],
    });
    press_super_g(r);
}

fn press_super_g(r: &mut Rig) {
    for (k, down) in [
        (KEY_LEFTMETA, true),
        (KEY_G, true),
        (KEY_G, false),
        (KEY_LEFTMETA, false),
    ] {
        r.t += 1000;
        keyboard_key(&mut r.ls.state, &mut r.ls.input, k, down, r.t).expect("key");
        r.ls.pump();
    }
    r.frame();
}

fn magnet_by_shell(r: &mut Rig) {
    shell(
        r,
        ShellCommand::ArrangeCluster {
            element: None,
            layout: ClusterLayout::Magnet,
        },
    );
}

fn apart(a: Rect, b: Rect) -> bool {
    a.0 + a.2 <= b.0 || b.0 + b.2 <= a.0 || a.1 + a.3 <= b.1 || b.1 + b.3 <= a.1
}

/// `a` and `b` flush edge-to-edge, sharing part of an edge.
fn beside(a: Rect, b: Rect) -> bool {
    let spans = |s0: i64, l0: i64, s1: i64, l1: i64| s0 < s1 + l1 && s1 < s0 + l0;
    ((a.0 + a.2 == b.0 || b.0 + b.2 == a.0) && spans(a.1, a.3, b.1, b.3))
        || ((a.1 + a.3 == b.1 || b.1 + b.3 == a.1) && spans(a.0, a.2, b.0, b.2))
}

/// Runs the layout by `arrange` over the windows `wins` opened at their places and checks what
/// holds for every magnet layout: each window kept its size and was asked for no other, no two
/// are closer than 12 px. Returns the places after.
fn magnet_of(wins: &[Win], arrange: fn(&mut Rig)) -> Vec<Rect> {
    let mut r = Rig::new(Lockstep::new(Some(a_1080())));
    let ids = scatter(&mut r, wins);
    let cluster = r.ls.state.core().cluster_for_element(ids[0].0);
    assert_eq!(cluster.len(), ids.len(), "one cluster");
    let before: Vec<_> = ids.iter().map(|&(e, _)| rect(&r, e)).collect();
    let from = r.ls.probe.toplevel_configures.len();
    arrange(&mut r);
    let after: Vec<_> = ids.iter().map(|&(e, _)| rect(&r, e)).collect();
    for (i, (b, a)) in before.iter().zip(&after).enumerate() {
        assert_eq!((a.2, a.3), (b.2, b.3), "window {i} kept its size");
        let own = (b.2 as i32, b.3 as i32);
        for (_, size, _) in r.ls.probe.toplevel_configures[from..]
            .iter()
            .filter(|(s, ..)| *s == ids[i].1)
        {
            assert!(
                *size == (0, 0) || *size == own,
                "window {i} asked for {size:?}"
            );
        }
    }
    for (i, x) in after.iter().enumerate() {
        for y in &after[i + 1..] {
            assert!(apart(*x, *y), "{x:?} {y:?}");
        }
    }
    after
}

/// A row with gaps of 200 and 300 px, by the key: the middle window stays and the others close
/// up beside it, 12 px apart, level with it. The spots above and below the middle window are
/// nearer its centre; the windows keep their sides instead.
#[test]
fn the_key_closes_a_row_and_each_window_keeps_its_side() {
    let after = magnet_of(
        &[
            ((400, 300), (0, 0)),
            ((400, 300), (600, 0)),
            ((400, 300), (1300, 0)),
        ],
        press_layout_key,
    );
    assert_eq!(
        after,
        [(200, 0, 400, 300), (600, 0, 400, 300), (1000, 0, 400, 300)]
    );
}

/// A tall window nearest the middle stays, a short one at its top right snaps flush keeping
/// its top alignment, and a small window from the right fills the pocket under it, flush with both.
#[test]
fn a_pocket_a_small_window_fits_is_filled() {
    let after = magnet_of(
        &[
            ((400, 800), (0, 0)),
            ((300, 380), (400, 0)),
            ((300, 800), (-300, 0)),
            ((250, 300), (900, 450)),
        ],
        magnet_by_shell,
    );
    assert_eq!(
        after,
        [
            (0, 0, 400, 800),
            (400, 0, 300, 380),
            (-300, 0, 300, 800),
            (400, 380, 250, 300),
        ]
    );
}

/// Ten sizes in three loose rows 150 px apart: after the layout the window nearest the old
/// middle is where it was, every window sits 12 px beside another, and the group takes less
/// room than before.
#[test]
fn ten_sizes_pack_tight_around_the_window_nearest_the_middle() {
    let wins = [
        ((640, 480), (0, 0)),
        ((500, 400), (790, 0)),
        ((420, 300), (1440, 0)),
        ((360, 240), (0, 630)),
        ((300, 500), (510, 630)),
        ((260, 200), (960, 630)),
        ((220, 340), (1370, 630)),
        ((180, 160), (0, 1280)),
        ((160, 280), (330, 1280)),
        ((120, 100), (640, 1280)),
    ];
    let before: Vec<Rect> = wins
        .iter()
        .map(|&((w, h), (x, y))| (x, y, i64::from(w), i64::from(h)))
        .collect();
    let after = magnet_of(&wins, magnet_by_shell);
    let bounds = |rs: &[Rect]| {
        let x0 = rs.iter().map(|r| r.0).min().unwrap();
        let y0 = rs.iter().map(|r| r.1).min().unwrap();
        let x1 = rs.iter().map(|r| r.0 + r.2).max().unwrap();
        let y1 = rs.iter().map(|r| r.1 + r.3).max().unwrap();
        (x0, y0, x1, y1)
    };
    let (x0, y0, x1, y1) = bounds(&before);
    let lead = (0..before.len())
        .min_by_key(|&i| {
            let r = before[i];
            (2 * r.0 + r.2 - x0 - x1).pow(2) + (2 * r.1 + r.3 - y0 - y1).pow(2)
        })
        .unwrap();
    assert_eq!(
        after[lead], before[lead],
        "the window nearest the middle stays"
    );
    for (i, &a) in after.iter().enumerate() {
        assert!(
            after
                .iter()
                .enumerate()
                .any(|(j, &b)| j != i && beside(a, b)),
            "window {i} at {a:?} has a neighbour 12 px away"
        );
    }
    let area = |(x0, y0, x1, y1): (i64, i64, i64, i64)| (x1 - x0) * (y1 - y0);
    assert!(area(bounds(&after)) < area(bounds(&before)));
}

#[test]
fn one_window_does_not_move() {
    let after = magnet_of(&[((640, 480), (-300, -200))], press_layout_key);
    assert_eq!(after, [(-300, -200, 640, 480)]);
}

/// Fullscreen, minimized and kept-on-top windows stay where they are; the others close up.
#[test]
fn windows_off_the_canvas_stay() {
    let mut r = Rig::new(Lockstep::new(Some(a_1080())));
    let ids = scatter(
        &mut r,
        &[
            ((400, 300), (0, 0)),
            ((400, 300), (600, 0)),
            ((300, 200), (100, 450)),
            ((300, 200), (700, 450)),
            ((300, 200), (1100, 100)),
        ],
    );
    let (a, b, top, mini, full) = (ids[0].0, ids[1].0, ids[2].0, ids[3].0, ids[4].0);
    let element = eref(&r, top);
    shell(
        &mut r,
        ShellCommand::KeepOnTop {
            element,
            on: Some(true),
        },
    );
    let element = eref(&r, mini);
    shell(&mut r, ShellCommand::MinimizeElement { element });
    let element = eref(&r, full);
    let output = r.ls.state.core().outputs().first().map(|o| o.id);
    shell(
        &mut r,
        ShellCommand::FullscreenElement {
            element,
            output,
            fullscreen: true,
        },
    );
    let element = eref(&r, a);
    shell(&mut r, ShellCommand::Focus { element });
    let others: Vec<_> = [top, mini, full]
        .iter()
        .map(|&e| r.ls.state.core().stage().anchor(e))
        .collect();
    magnet_by_shell(&mut r);
    // A and B alone: A, first in reading order of the two equally near the middle, stays
    assert_eq!(rect(&r, a), (0, 0, 400, 300));
    assert_eq!(rect(&r, b), (400, 0, 400, 300));
    let now: Vec<_> = [top, mini, full]
        .iter()
        .map(|&e| r.ls.state.core().stage().anchor(e))
        .collect();
    assert_eq!(now, others);
}

/// A dialog is left out of the layout and moves with its parent.
#[test]
fn a_dialog_moves_with_its_parent() {
    let mut r = Rig::new(Lockstep::new(Some(a_1080())));
    let (a, _) = open(&mut r, "A", (400, 300), None);
    let (b, b_idx) = open(&mut r, "B", (400, 300), None);
    let (c, _) = open(&mut r, "C", (400, 300), None);
    let (dialog, _) = open(&mut r, "D", (200, 100), Some(b_idx));
    assert_eq!(r.ls.state.core().toplevel_parent(dialog), Some(b));
    place(&mut r, a, (600, 0));
    place(&mut r, b, (0, 0));
    place(&mut r, c, (1300, 0));
    place(&mut r, dialog, (100, 100));
    let element = eref(&r, dialog);
    shell(&mut r, ShellCommand::Focus { element });
    magnet_by_shell(&mut r);
    assert_eq!(rect(&r, a), (600, 0, 400, 300), "A, in the middle, stays");
    assert_eq!(rect(&r, b), (200, 0, 400, 300));
    assert_eq!(rect(&r, c), (1000, 0, 400, 300));
    assert_eq!(
        rect(&r, dialog),
        (300, 100, 200, 100),
        "moved by B's 200 px"
    );
}

/// Nothing gathers by itself: windows opened, placed, closed and minimized, frames passing and
/// Super+G pressed with nothing bound to it leave every window where it was put.
#[test]
fn nothing_moves_without_the_key() {
    let mut r = Rig::new(Lockstep::new(Some(a_1080())));
    let ids = scatter(
        &mut r,
        &[
            ((400, 300), (0, 0)),
            ((400, 300), (600, 0)),
            ((400, 300), (1300, 0)),
            ((300, 200), (600, 500)),
        ],
    );
    let (a, b, c) = (ids[0].0, ids[1].0, ids[2].0);
    r.ls.probe.unmap(ids[3].1);
    r.ls.pump();
    r.frame();
    let element = eref(&r, c);
    shell(&mut r, ShellCommand::MinimizeElement { element });
    for _ in 0..10 {
        r.frame();
    }
    press_super_g(&mut r);
    assert_eq!(rect(&r, a), (0, 0, 400, 300));
    assert_eq!(rect(&r, b), (600, 0, 400, 300));
}

/// Two visible windows separated by more than the 300 px cluster gap (e.g. after closing a
/// middle window) still snap flush when Super+Shift+G is pressed, while an off-screen window
/// stays untouched.
#[test]
fn visible_windows_across_a_large_gap_snap_together_without_moving_offscreen() {
    let mut r = Rig::new(Lockstep::new(Some(a_1080())));
    let (left, _) = open(&mut r, "L", (400, 300), None);
    let (right, _) = open(&mut r, "R", (400, 300), None);
    let (far, _) = open(&mut r, "F", (400, 300), None);
    place(&mut r, left, (-700, -150));
    place(&mut r, right, (300, -150));
    place(&mut r, far, (5000, 5000));
    let element = eref(&r, left);
    shell(&mut r, ShellCommand::Focus { element });
    magnet_by_shell(&mut r);
    assert_eq!(rect(&r, left), (-700, -150, 400, 300));
    assert_eq!(rect(&r, right), (-300, -150, 400, 300));
    assert_eq!(rect(&r, far), (5000, 5000, 400, 300));
}
