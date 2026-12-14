//! A window's size the compositor chose — Super+Enter's maximize (`SUPER_ENTER_ACTION="maximize"`),
//! a Super+right drag, the room offered to a window that opened too large, the size a fullscreen
//! window returns to — is kept through focus changes and follows the screen (owner, 2026-10-31:
//! "maximizing is lost on window switch", and windows must fit every resolution and rotation).
//!
//! Every window is told it is tiled on all four sides (SQUARE_CORNERS), and apps told so take a
//! configure without a size (0x0) as "back to your own size": GTK 3 (Firefox, Thunar, Mousepad)
//! returns to the size it opened at. So every configure after the compositor asked for a size
//! carries that size (INV-PROTO-1, amended 2026-10-31) until the app draws another size of its
//! own. The oracle is the client's own record of the configures it received.

mod common;

use common::input::*;
use common::{Lockstep, delta_to, output, output_k};
use infynitae_backend_headless::{VirtualOutput, keyboard_key, set_focus};
use infynitae_core::geom::{CanvasPoint, LocalSize};
use infynitae_core::input::bindings::Modifiers;
use infynitae_core::input::keys::{KEY_ENTER, KEY_LEFTMETA, KEY_LEFTSHIFT};
use infynitae_core::output::Transform;
use infynitae_core::stage::ElementId;
use infynitae_core::{EnterMode, PlacementPolicy};

const LOGO: Modifiers = Modifiers {
    logo: true,
    ctrl: false,
    alt: false,
    shift: false,
};

/// xdg_toplevel state `fullscreen`.
const FULLSCREEN: u32 = 2;

/// The owner's setup: windows beside one another, Super+Enter maximizes.
fn rig(o: VirtualOutput) -> Rig {
    let mut r = Rig::new(Lockstep::new(Some(o)));
    let core = r.ls.state.core_mut();
    core.set_placement_policy(PlacementPolicy::ClusterTiling);
    core.set_enter_mode(EnterMode::Maximize);
    r
}

/// Maps a toplevel of `size`; returns its probe index and element.
fn map(r: &mut Rig, label: &'static str, size: (i32, i32)) -> (usize, ElementId) {
    let qh = r.ls.qh.clone();
    let before = r.ls.state.core().stage().mapped_elements();
    let idx = r.ls.probe.toplevel(&qh, label, size, 0);
    r.ls.pump();
    r.frame();
    r.frame();
    let id = *r
        .ls
        .state
        .core()
        .stage()
        .mapped_elements()
        .iter()
        .find(|e| !before.contains(e))
        .expect("the new window is mapped");
    (idx, id)
}

/// The client draws a frame at `size` (as an app does after the configure that asked for it).
fn draw(r: &mut Rig, idx: usize, size: (i32, i32)) {
    let qh = r.ls.qh.clone();
    r.ls.probe.surfaces[idx].size = size;
    r.ls.probe.draw(&qh, idx);
    r.ls.pump();
    r.frame();
}

fn focus(r: &mut Rig, id: ElementId) {
    set_focus(&mut r.ls.state, &mut r.ls.input, Some(id)).expect("focus");
    r.ls.pump();
    r.frame();
}

/// Holds `mods`, taps `key`, releases `mods`.
fn chord(r: &mut Rig, mods: &[u32], key: u32) {
    let mut press = |key, pressed| {
        r.t += 1000;
        keyboard_key(&mut r.ls.state, &mut r.ls.input, key, pressed, r.t).expect("key");
        r.ls.pump();
    };
    for &k in mods {
        press(k, true);
    }
    press(key, true);
    press(key, false);
    for &k in mods.iter().rev() {
        press(k, false);
    }
    r.frame();
}

/// The pointer over `id`, then Super+Enter: the window is maximized (or restored).
fn super_enter_on(r: &mut Rig, id: ElementId) {
    let d = delta_to(&r.ls, id, (40.0, 40.0));
    r.motion(d);
    chord(r, &[KEY_LEFTMETA], KEY_ENTER);
}

/// The sizes the toplevel `idx` was configured with since configure number `from`.
fn sizes_since(r: &Rig, idx: usize, from: usize) -> Vec<(i32, i32)> {
    r.ls.probe.toplevel_configures[from..]
        .iter()
        .filter(|(i, _, _)| *i == idx)
        .map(|(_, s, _)| *s)
        .collect()
}

fn last_size(r: &Rig, idx: usize) -> Option<(i32, i32)> {
    sizes_since(r, idx, 0).last().copied()
}

/// The usable area of the first output, rounded as Super+Enter rounds it.
fn usable(r: &Rig) -> (i32, i32) {
    let core = r.ls.state.core();
    let (_, _, w, h) = core.usable_area(r.ls.output()).expect("usable area");
    (w.round() as i32, h.round() as i32)
}

/// The owner's case: A is maximized and drawn at the screen's size; the focus goes to B and back
/// to A (a click, Super+1..9, Super+Tab all move the focus the same way). Each of those changes
/// sends A a configure (`activated` changes), and every one of them keeps the maximized size.
/// Before the fix they carried 0x0, and an app told it is tiled went back to its own size.
#[test]
fn a_maximized_window_keeps_its_size_through_focus_changes() {
    let mut r = rig(a_1080());
    let (a, ea) = map(&mut r, "A", (800, 600));
    let (_, eb) = map(&mut r, "B", (800, 600));
    // out of view: a maximize grows only into free space (owner, 2026-11-09), and this test is
    // about the maximized size, the whole view
    move_to(&mut r, eb, (20_000, 0));
    focus(&mut r, ea);
    super_enter_on(&mut r, ea);
    let max = usable(&r);
    assert_eq!(max, (1920, 1080));
    assert_eq!(last_size(&r, a), Some(max), "Super+Enter asks for the view");
    draw(&mut r, a, max);

    let from = r.ls.probe.toplevel_configures.len();
    focus(&mut r, eb);
    focus(&mut r, ea);
    focus(&mut r, eb);
    let seen = sizes_since(&r, a, from);
    assert!(seen.len() >= 3, "each focus change configures A: {seen:?}");
    assert!(
        seen.iter().all(|s| *s == max),
        "every configure keeps the maximized size: {seen:?}"
    );
    // and Super+Enter still knows it is maximized: pressed again it restores 800x600
    focus(&mut r, ea);
    super_enter_on(&mut r, ea);
    assert_eq!(last_size(&r, a), Some((800, 600)), "restored");
    draw(&mut r, a, (800, 600));
    let from = r.ls.probe.toplevel_configures.len();
    focus(&mut r, eb);
    assert_eq!(
        sizes_since(&r, a, from),
        vec![(800, 600)],
        "the restored size is kept too"
    );
}

/// A Super+right drag sizes the window; the size stays through a focus change.
#[test]
fn a_resized_window_keeps_its_size_through_focus_changes() {
    let mut r = rig(a_1080());
    let (a, ea) = map(&mut r, "A", (400, 300));
    let (_, eb) = map(&mut r, "B", (400, 300));
    focus(&mut r, ea);
    // the pointer near A's bottom-right corner: the drag moves the right and bottom sides
    let d = delta_to(&r.ls, ea, (390.0, 290.0));
    r.motion(d);
    r.button(BTN_RIGHT, true, LOGO);
    r.motion((100.0, 50.0));
    draw(&mut r, a, (500, 350));
    r.button(BTN_RIGHT, false, LOGO);
    draw(&mut r, a, (500, 350));
    assert_eq!(last_size(&r, a), Some((500, 350)));
    let from = r.ls.probe.toplevel_configures.len();
    focus(&mut r, eb);
    focus(&mut r, ea);
    let seen = sizes_since(&r, a, from);
    assert!(!seen.is_empty());
    assert!(seen.iter().all(|s| *s == (500, 350)), "{seen:?}");
}

/// A window that opened larger than its room was offered the room; the room stays its size.
#[test]
fn a_window_fitted_to_the_room_keeps_it_through_focus_changes() {
    let mut r = rig(a_1080());
    let (b, eb) = map(&mut r, "B", (800, 600));
    let (a, ea) = map(&mut r, "Discord", (1944, 1124));
    let room = (1920 - 24, 1080 - 24);
    assert_eq!(last_size(&r, a), Some(room), "offered the room");
    draw(&mut r, a, room);
    let from = r.ls.probe.toplevel_configures.len();
    focus(&mut r, eb);
    focus(&mut r, ea);
    let seen = sizes_since(&r, a, from);
    assert!(!seen.is_empty());
    assert!(seen.iter().all(|s| *s == room), "{seen:?}");
    // a window whose size nobody chose is still asked for none
    assert!(
        sizes_since(&r, b, 0).iter().all(|s| *s == (0, 0)),
        "{:?}",
        sizes_since(&r, b, 0)
    );
}

/// An app that draws another size by itself after it drew the one asked of it (it resized its own
/// window) has chosen its size: the compositor no longer holds it to the old one, and a later
/// configure leaves the size to it again (0x0).
#[test]
fn a_window_that_takes_its_own_size_is_let_go() {
    let mut r = rig(a_1080());
    let (a, ea) = map(&mut r, "A", (800, 600));
    let (_, eb) = map(&mut r, "B", (800, 600));
    // out of view: a maximize grows only into free space (owner, 2026-11-09), and this test is
    // about the maximized size, the whole view
    move_to(&mut r, eb, (20_000, 0));
    focus(&mut r, ea);
    super_enter_on(&mut r, ea);
    let max = usable(&r);
    draw(&mut r, a, max);
    assert!(r.ls.state.core().held_size(ea).is_some());
    // a frame at the old size before the app read the configure does not count: here the
    // configure was acknowledged, so this one does
    draw(&mut r, a, (700, 500));
    assert_eq!(r.ls.state.core().held_size(ea), None, "let go");
    let from = r.ls.probe.toplevel_configures.len();
    focus(&mut r, eb);
    assert_eq!(sizes_since(&r, a, from), vec![(0, 0)]);
}

/// A frame drawn at the old size, under the configure acknowledged before the maximize, does not
/// let the window go: it has not answered the maximize yet.
#[test]
fn a_frame_drawn_before_the_maximize_was_read_keeps_the_hold() {
    let mut r = rig(a_1080());
    let (a, ea) = map(&mut r, "A", (800, 600));
    let (_, eb) = map(&mut r, "B", (800, 600));
    // out of view: a maximize grows only into free space (owner, 2026-11-09), and this test is
    // about the maximized size, the whole view
    move_to(&mut r, eb, (20_000, 0));
    focus(&mut r, ea);
    r.ls.probe.hold_acks = true;
    super_enter_on(&mut r, ea);
    // drawn before the client acknowledged the maximize
    draw(&mut r, a, (800, 600));
    let max = usable(&r);
    assert_eq!(
        r.ls.state.core().held_size(ea),
        Some(LocalSize { w: max.0, h: max.1 })
    );
    r.ls.probe.hold_acks = false;
    let from = r.ls.probe.toplevel_configures.len();
    focus(&mut r, eb);
    assert_eq!(sizes_since(&r, a, from), vec![max]);
}

/// One screen setting: a name, its physical mode, scale (×120) and rotation.
struct Screen {
    name: &'static str,
    mode: (u32, u32),
    scale_120: u32,
    transform: Transform,
}

const fn screen(name: &'static str, mode: (u32, u32), scale_120: u32, r90: bool) -> Screen {
    Screen {
        name,
        mode,
        scale_120,
        transform: if r90 {
            Transform::R90
        } else {
            Transform::Normal
        },
    }
}

const SCREENS: [Screen; 10] = [
    screen("1920x1080", (1920, 1080), 120, false),
    screen("1366x768", (1366, 768), 120, false),
    screen("2560x1440", (2560, 1440), 120, false),
    screen("2560x1440@1.5", (2560, 1440), 180, false),
    screen("2560x1440@2", (2560, 1440), 240, false),
    screen("3840x2160@2", (3840, 2160), 240, false),
    screen("1366x768 portrait", (1366, 768), 120, true),
    screen("1920x1080 portrait", (1920, 1080), 120, true),
    screen("1920x1080@1.5", (1920, 1080), 180, false),
    screen("2560x1440@1.5 portrait", (2560, 1440), 180, true),
];

fn virtual_output(s: &Screen) -> VirtualOutput {
    let mut o = output_k("A", s.mode, s.scale_120, 60_000);
    o.transform = s.transform;
    o
}

/// The screen's logical size, rounded down (the fullscreen size, C5.2).
fn logical_floor(r: &Rig) -> (i32, i32) {
    let core = r.ls.state.core();
    let o = core.output(r.ls.output()).expect("output");
    let (w, h) = o.logical_extent();
    (w.floor() as i32, h.floor() as i32)
}

/// The camera's centre on the first output, in whole Canvas px.
fn camera_centre(r: &Rig) -> (i64, i64) {
    let c = r.ls.state.core().cameras().center(0).expect("camera");
    (c.x >> 16, c.y >> 16)
}

/// On every screen of the list, then after a change to every other one while it is open: a
/// maximized window fills the usable area (its configure asks for exactly that size, and it sits
/// in the middle of the view), a fullscreen window is asked for the screen's size, and both keep
/// their sizes through a focus change on the new screen.
#[test]
fn maximized_and_fullscreen_windows_follow_every_screen_change() {
    for from in &SCREENS {
        for to in &SCREENS {
            if from.name == to.name {
                continue;
            }
            let what = format!("{} -> {}", from.name, to.name);
            let mut r = rig(virtual_output(from));
            let (m, em) = map(&mut r, "Maximized", (640, 480));
            let (f, ef) = map(&mut r, "Fullscreen", (640, 480));
            let (_, et) = map(&mut r, "Tiled", (300, 200));
            // out of view: a maximize grows only into free space (owner, 2026-11-09)
            move_to(&mut r, ef, (20_000, 0));
            move_to(&mut r, et, (30_000, 0));

            // the maximized one (first: Super+Enter does nothing over a fullscreen screen)
            focus(&mut r, em);
            super_enter_on(&mut r, em);
            let max = usable(&r);
            assert_eq!(last_size(&r, m), Some(max), "{what}: maximized at first");
            draw(&mut r, m, max);
            let before = r.ls.state.core().stage().anchor(em).expect("anchor");
            let centre = (
                before.x + i64::from(max.0) / 2,
                before.y + i64::from(max.1) / 2,
            );

            // the fullscreen one: granted to the focused window, drawn at the screen's size
            focus(&mut r, ef);
            r.ls.probe.surfaces[f]
                .toplevel
                .as_ref()
                .expect("toplevel")
                .set_fullscreen(None);
            r.ls.pump();
            r.frame();
            let full = logical_floor(&r);
            assert_eq!(last_size(&r, f), Some(full), "{what}: fullscreen at first");
            draw(&mut r, f, full);

            // the screen changes
            let o = r.ls.output();
            r.ls.reconfigure(o, &virtual_output(to));
            r.frame();
            let full = logical_floor(&r);
            let max = usable(&r);
            assert_eq!(last_size(&r, f), Some(full), "{what}: fullscreen follows");
            assert_eq!(last_size(&r, m), Some(max), "{what}: maximized follows");
            draw(&mut r, m, max);
            draw(&mut r, f, full);
            let a = r.ls.state.core().stage().anchor(em).expect("anchor");
            assert_eq!(
                (a.x + i64::from(max.0) / 2, a.y + i64::from(max.1) / 2),
                centre,
                "{what}: it keeps its centre"
            );
            // the camera did not move: the maximized window fills the view it was maximized in
            let (cx, cy) = camera_centre(&r);
            assert!(
                (a.x - (cx - i64::from(max.0) / 2)).abs() <= 2
                    && (a.y - (cy - i64::from(max.1) / 2)).abs() <= 2,
                "{what}: the maximized window {a:?} fills the view around {cx},{cy}"
            );
            // a focus change keeps every size
            let from_n = r.ls.probe.toplevel_configures.len();
            focus(&mut r, et);
            focus(&mut r, em);
            assert!(
                sizes_since(&r, m, from_n).iter().all(|s| *s == max),
                "{what}: maximized through focus"
            );
            assert!(
                sizes_since(&r, f, from_n).iter().all(|s| *s == full),
                "{what}: fullscreen through focus"
            );
            assert!(
                r.ls.state.core().fullscreen_of(ef).is_some(),
                "{what}: still fullscreen"
            );
        }
    }
}

/// A window maximized on a screen that is unplugged fills the screen that is left.
#[test]
fn a_maximized_window_fills_the_screen_left_after_an_unplug() {
    let mut r = rig(output_k("A", (2560, 1440), 120, 60_000));
    let (m, em) = map(&mut r, "Maximized", (640, 480));
    focus(&mut r, em);
    super_enter_on(&mut r, em);
    assert_eq!(last_size(&r, m), Some((2560, 1440)));
    draw(&mut r, m, (2560, 1440));
    let laptop = r.ls.connect(&output_k("B", (1366, 768), 120, 60_000));
    let first = r.ls.output();
    r.ls.disconnect(first);
    r.ls.output = Some(laptop);
    r.frame();
    assert_eq!(last_size(&r, m), Some((1366, 768)));
}

/// Owner, 2026-10-31: "a fullscreen window is shown over the whole screen, not at its place on the
/// canvas: nothing on the canvas makes room for it". Super+Shift+Enter (fullscreen by the
/// compositor) did not follow it: it moved the window to the view's corner and pushed its
/// neighbour away. Now neither moves, as when the app asks.
#[test]
fn super_shift_enter_fullscreen_moves_and_pushes_no_window() {
    let mut r = rig(a_1080());
    let (a, ea) = map(&mut r, "A", (800, 600));
    let (_, eb) = map(&mut r, "B", (800, 600));
    let anchor = |r: &Rig, e| r.ls.state.core().stage().anchor(e).expect("anchor");
    let (a0, b0) = (anchor(&r, ea), anchor(&r, eb));
    focus(&mut r, ea);
    chord(&mut r, &[KEY_LEFTMETA, KEY_LEFTSHIFT], KEY_ENTER);
    assert!(r.ls.state.core().fullscreen_of(ea).is_some(), "fullscreen");
    let full = logical_floor(&r);
    draw(&mut r, a, full);
    assert_eq!(anchor(&r, eb), b0, "B stays where it was");
    assert_eq!(anchor(&r, ea), a0, "A keeps its place on the canvas");
    chord(&mut r, &[KEY_LEFTMETA, KEY_LEFTSHIFT], KEY_ENTER);
    assert!(r.ls.state.core().fullscreen_of(ea).is_none(), "back");
    assert_eq!(last_size(&r, a), Some((800, 600)), "its size before");
    draw(&mut r, a, (800, 600));
    assert_eq!((anchor(&r, ea), anchor(&r, eb)), (a0, b0));
}

/// Maximized, then fullscreen, then back: the window is maximized again, where it was, and
/// Super+Enter restores the size it had before the maximize.
#[test]
fn a_maximized_window_is_maximized_again_after_fullscreen() {
    let mut r = rig(a_1080());
    let (a, ea) = map(&mut r, "A", (800, 600));
    focus(&mut r, ea);
    super_enter_on(&mut r, ea);
    let max = usable(&r);
    draw(&mut r, a, max);
    let at: CanvasPoint = r.ls.state.core().stage().anchor(ea).expect("anchor");
    chord(&mut r, &[KEY_LEFTMETA, KEY_LEFTSHIFT], KEY_ENTER);
    let full = logical_floor(&r);
    draw(&mut r, a, full);
    chord(&mut r, &[KEY_LEFTMETA, KEY_LEFTSHIFT], KEY_ENTER);
    assert!(r.ls.state.core().fullscreen_of(ea).is_none());
    assert_eq!(last_size(&r, a), Some(max), "back at the maximized size");
    draw(&mut r, a, max);
    assert_eq!(r.ls.state.core().stage().anchor(ea), Some(at), "in place");
    super_enter_on(&mut r, ea);
    assert_eq!(last_size(&r, a), Some((800, 600)), "Super+Enter restores");
}

/// The configure a fullscreen window gets carries the `fullscreen` state and the screen's size;
/// the configures above are checked by size, this one by its state too.
#[test]
fn a_fullscreen_window_is_told_so_after_a_rotation() {
    let mut r = rig(a_1080());
    let (f, ef) = map(&mut r, "F", (640, 480));
    focus(&mut r, ef);
    r.ls.probe.surfaces[f]
        .toplevel
        .as_ref()
        .expect("toplevel")
        .set_fullscreen(None);
    r.ls.pump();
    r.frame();
    let o = r.ls.output();
    let mut portrait = output((1920, 1080), 120);
    portrait.transform = Transform::R90;
    r.ls.reconfigure(o, &portrait);
    r.frame();
    let last =
        r.ls.probe
            .toplevel_configures
            .iter()
            .rev()
            .find(|(i, _, _)| *i == f)
            .cloned()
            .expect("a configure");
    assert_eq!(last.1, (1080, 1920));
    assert!(last.2.contains(&FULLSCREEN), "{:?}", last.2);
}

// ---- free space (owner, 2026-10-31): a new window opens in free space near the cursor; a window
// that resizes by itself or comes back from fullscreen never pushes its neighbours and never
// overlaps them. User moves and resizes are left as they were.

/// Two windows side by side (cluster tiling), A focused: (A's probe index, A, B).
fn two_side_by_side(r: &mut Rig) -> (usize, ElementId, ElementId) {
    let (a, ea) = map(r, "A", (800, 600));
    let (_, eb) = map(r, "B", (800, 600));
    focus(r, ea);
    assert!(apart(r, ea, eb), "precondition: side by side");
    (a, ea, eb)
}

/// The window geometries of `x` and `y` are at least the 12 px gap apart.
fn apart(r: &Rig, x: ElementId, y: ElementId) -> bool {
    let core = r.ls.state.core();
    let rect = |e| {
        let a = core.stage().anchor(e).expect("anchor");
        let s = core.stage().tree(e).expect("tree").geometry.size;
        (a.x, a.y, a.x + i64::from(s.w), a.y + i64::from(s.h))
    };
    let (p, q) = (rect(x), rect(y));
    p.2 + 12 <= q.0 || q.2 + 12 <= p.0 || p.3 + 12 <= q.1 || q.3 + 12 <= p.1
}

/// `e` lies wholly in the first screen's view.
fn in_view(r: &Rig, e: ElementId) -> bool {
    let core = r.ls.state.core();
    let a = core.stage().anchor(e).expect("anchor");
    let s = core.stage().tree(e).expect("tree").geometry.size;
    let (cx, cy) = camera_centre(r);
    let (w, h) = logical_floor(r);
    let (vw, vh) = (i64::from(w), i64::from(h));
    a.x >= cx - vw / 2
        && a.y >= cy - vh / 2
        && a.x + i64::from(s.w) <= cx + vw / 2
        && a.y + i64::from(s.h) <= cy + vh / 2
}

fn anchor_of(r: &Rig, e: ElementId) -> CanvasPoint {
    r.ls.state.core().stage().anchor(e).expect("anchor")
}

/// The app asks for fullscreen and draws at the screen's size.
fn app_fullscreen(r: &mut Rig, idx: usize) {
    r.ls.probe.surfaces[idx]
        .toplevel
        .as_ref()
        .expect("toplevel")
        .set_fullscreen(None);
    r.ls.pump();
    r.frame();
    let full = logical_floor(r);
    draw(r, idx, full);
}

fn app_unfullscreen(r: &mut Rig, idx: usize) {
    r.ls.probe.surfaces[idx]
        .toplevel
        .as_ref()
        .expect("toplevel")
        .unset_fullscreen();
    r.ls.pump();
    r.frame();
}

/// A new window with the pointer near the screen's right edge: it opens near the cursor but
/// wholly on the screen (it used to be centred on the cursor, half off the screen).
#[test]
fn a_new_window_near_the_screen_edge_opens_on_the_screen() {
    let mut r = rig(a_1080());
    r.motion((900.0, 0.0));
    let (_, e) = map(&mut r, "A", (800, 600));
    assert!(in_view(&r, e), "on the screen: {:?}", anchor_of(&r, e));
}

/// A new window whose place under the cursor is taken opens beside the window there, on the
/// screen, and moves nothing.
#[test]
fn a_new_window_opens_in_free_space_and_moves_nothing() {
    let mut r = rig(a_1080());
    let (_, ea) = map(&mut r, "A", (800, 600));
    let a0 = anchor_of(&r, ea);
    r.motion((100.0, 50.0));
    let (_, eb) = map(&mut r, "B", (500, 400));
    assert_eq!(anchor_of(&r, ea), a0, "A is not moved");
    assert!(apart(&r, ea, eb), "no overlap");
    assert!(in_view(&r, eb), "on the screen: {:?}", anchor_of(&r, eb));
}

/// An app grows its window by itself toward its neighbour: the neighbour is not pushed (it used
/// to be); the window keeps its far edge and grows away from the neighbour.
#[test]
fn a_window_that_grows_by_itself_pushes_nothing() {
    let mut r = rig(a_1080());
    let (a, ea, eb) = two_side_by_side(&mut r);
    let (a0, b0) = (anchor_of(&r, ea), anchor_of(&r, eb));
    // 200 px more on both axes: toward B whichever side B is on
    draw(&mut r, a, (1000, 800));
    assert_eq!(anchor_of(&r, eb), b0, "the neighbour is not pushed");
    assert!(apart(&r, ea, eb), "no overlap");
    // it grew away from B: the edge that faces B stayed
    let a1 = anchor_of(&r, ea);
    if b0.x >= a0.x + 800 {
        assert_eq!(a1.x + 1000, a0.x + 800, "right edge kept");
    } else if b0.x + 800 <= a0.x {
        assert_eq!(a1.x, a0.x, "left edge kept");
    } else if b0.y >= a0.y + 600 {
        assert_eq!(a1.y + 800, a0.y + 600, "bottom edge kept");
    } else {
        assert_eq!(a1.y, a0.y, "top edge kept");
    }
}

/// An app grows its window by itself so much that it cannot stay: it moves to free space.
#[test]
fn a_window_that_grows_by_itself_past_its_room_moves_to_free_space() {
    let mut r = rig(a_1080());
    let (a, ea, eb) = two_side_by_side(&mut r);
    let (_, ec) = map(&mut r, "C", (800, 600));
    let (b0, c0) = (anchor_of(&r, eb), anchor_of(&r, ec));
    draw(&mut r, a, (1500, 900));
    assert_eq!(
        (anchor_of(&r, eb), anchor_of(&r, ec)),
        (b0, c0),
        "nothing pushed"
    );
    assert!(apart(&r, ea, eb) && apart(&r, ea, ec), "no overlap");
}

/// (a) The app leaves fullscreen and draws at the size offered: both windows where they were.
#[test]
fn back_from_fullscreen_at_its_size_it_keeps_its_place() {
    let mut r = rig(a_1080());
    let (a, ea, eb) = two_side_by_side(&mut r);
    let (a0, b0) = (anchor_of(&r, ea), anchor_of(&r, eb));
    app_fullscreen(&mut r, a);
    app_unfullscreen(&mut r, a);
    assert_eq!(last_size(&r, a), Some((800, 600)), "offered its size");
    draw(&mut r, a, (800, 600));
    assert_eq!((anchor_of(&r, ea), anchor_of(&r, eb)), (a0, b0));
}

/// (b) The app comes back larger than its place (Electron reopening at a size of its own, GTK
/// remembering another): it overlapped its neighbour. Now it moves to the nearest free spot and
/// the neighbour stays.
#[test]
fn back_from_fullscreen_larger_it_moves_to_free_space() {
    let mut r = rig(a_1080());
    let (a, ea, eb) = two_side_by_side(&mut r);
    let b0 = anchor_of(&r, eb);
    app_fullscreen(&mut r, a);
    app_unfullscreen(&mut r, a);
    draw(&mut r, a, (1100, 700));
    assert_eq!(anchor_of(&r, eb), b0, "the neighbour is not pushed");
    assert!(apart(&r, ea, eb), "no overlap");
    // a later frame at the same size does not move it again
    let a1 = anchor_of(&r, ea);
    draw(&mut r, a, (1100, 700));
    assert_eq!(anchor_of(&r, ea), a1);
}

/// (c) Super+Shift+Enter off: as (a); and larger, as (b).
#[test]
fn back_from_fullscreen_by_the_key_keeps_or_finds_its_place() {
    for size in [(800, 600), (1100, 700)] {
        let mut r = rig(a_1080());
        let (a, ea, eb) = two_side_by_side(&mut r);
        let (a0, b0) = (anchor_of(&r, ea), anchor_of(&r, eb));
        chord(&mut r, &[KEY_LEFTMETA, KEY_LEFTSHIFT], KEY_ENTER);
        let full = logical_floor(&r);
        draw(&mut r, a, full);
        chord(&mut r, &[KEY_LEFTMETA, KEY_LEFTSHIFT], KEY_ENTER);
        draw(&mut r, a, size);
        assert_eq!(anchor_of(&r, eb), b0, "{size:?}: the neighbour stays");
        assert!(apart(&r, ea, eb), "{size:?}: no overlap");
        if size == (800, 600) {
            assert_eq!(anchor_of(&r, ea), a0, "its own place");
        }
    }
}

/// (e) While A is fullscreen its neighbour is moved into A's place (a drag, the shell): A comes
/// back to free space next to it instead of on top of it.
#[test]
fn back_from_fullscreen_into_a_taken_place_it_moves_to_free_space() {
    let mut r = rig(a_1080());
    let (a, ea, eb) = two_side_by_side(&mut r);
    let a0 = anchor_of(&r, ea);
    app_fullscreen(&mut r, a);
    let element = infynitae_core::stage::ElementRef {
        instance: r.ls.state.core().stage().instance(),
        element: eb,
    };
    let fx =
        r.ls.state
            .core_mut()
            .shell_command(
                &mut r.ls.shell,
                infynitae_core::ShellCommand::MoveElement {
                    element,
                    to: (a0.x as f64 + 50.0, a0.y as f64 + 30.0),
                    stream: infynitae_core::ShellStream::Atomic,
                },
            )
            .expect("move");
    r.ls.state.apply(&fx);
    r.ls.pump();
    let b1 = anchor_of(&r, eb);
    app_unfullscreen(&mut r, a);
    draw(&mut r, a, (800, 600));
    assert_eq!(
        anchor_of(&r, eb),
        b1,
        "the neighbour stays where it was put"
    );
    assert!(apart(&r, ea, eb), "no overlap");
    // no free place for it is left on this screen: it is beside B on the Canvas
}

/// (f) The screen turns to portrait while A is fullscreen: A comes back without overlapping B.
#[test]
fn back_from_fullscreen_after_a_rotation_overlaps_nothing() {
    let mut r = rig(a_1080());
    let (a, ea, eb) = two_side_by_side(&mut r);
    let b0 = anchor_of(&r, eb);
    app_fullscreen(&mut r, a);
    let o = r.ls.output();
    let mut portrait = output((1920, 1080), 120);
    portrait.transform = Transform::R90;
    r.ls.reconfigure(o, &portrait);
    r.frame();
    let full = logical_floor(&r);
    draw(&mut r, a, full);
    app_unfullscreen(&mut r, a);
    draw(&mut r, a, (800, 600));
    assert_eq!(anchor_of(&r, eb), b0);
    assert!(apart(&r, ea, eb));
}

/// A window that goes fullscreen again before it drew a windowed frame is decided at its next
/// return, not by the frames of the second fullscreen.
#[test]
fn a_regrant_before_the_windowed_frame_keeps_the_decision_for_later() {
    let mut r = rig(a_1080());
    let (a, ea, eb) = two_side_by_side(&mut r);
    let (a0, b0) = (anchor_of(&r, ea), anchor_of(&r, eb));
    app_fullscreen(&mut r, a);
    app_unfullscreen(&mut r, a);
    app_fullscreen(&mut r, a);
    assert_eq!(anchor_of(&r, ea), a0, "a fullscreen frame moves nothing");
    app_unfullscreen(&mut r, a);
    draw(&mut r, a, (800, 600));
    assert_eq!((anchor_of(&r, ea), anchor_of(&r, eb)), (a0, b0));
}

// ---- follow-ups (owner, 2026-10-31)

/// Moves `e` to the Canvas point `to` through the shell (as a drag would put it).
fn move_to(r: &mut Rig, e: ElementId, to: (i64, i64)) {
    let element = infynitae_core::stage::ElementRef {
        instance: r.ls.state.core().stage().instance(),
        element: e,
    };
    let fx =
        r.ls.state
            .core_mut()
            .shell_command(
                &mut r.ls.shell,
                infynitae_core::ShellCommand::MoveElement {
                    element,
                    to: (to.0 as f64, to.1 as f64),
                    stream: infynitae_core::ShellStream::Atomic,
                },
            )
            .expect("move");
    r.ls.state.apply(&fx);
    r.ls.pump();
    r.frame();
}

/// Five 400x300 windows in a row, 12 px apart, A in the middle: (A's index, [D, E] left of A
/// nearest first, A, [B, C] right of A nearest first).
fn row(r: &mut Rig) -> (usize, [ElementId; 5]) {
    let (a, ea) = map(r, "A", (400, 300));
    let (_, eb) = map(r, "B", (400, 300));
    let (_, ec) = map(r, "C", (400, 300));
    let (_, ed) = map(r, "D", (400, 300));
    let (_, ee) = map(r, "E", (400, 300));
    for (e, x) in [(ea, -200), (eb, 212), (ec, 624), (ed, -612), (ee, -1024)] {
        move_to(r, e, (x, -150));
    }
    focus(r, ea);
    (a, [ee, ed, ea, eb, ec])
}

/// Owner, 2026-11-06: "the only window that is supposed to move is the one getting resized". A
/// Super+right drag widens A to the right over B: no other window moves (until then B was
/// pushed, and pushed C in turn).
#[test]
fn a_resize_moves_no_other_window_to_the_right() {
    let mut r = rig(a_1080());
    let (a, es) = row(&mut r);
    let before: Vec<_> = es.iter().map(|e| anchor_of(&r, *e)).collect();
    let d = delta_to(&r.ls, es[2], (390.0, 290.0));
    r.motion(d);
    r.button(BTN_RIGHT, true, LOGO);
    r.motion((200.0, 0.0));
    draw(&mut r, a, (600, 300));
    r.button(BTN_RIGHT, false, LOGO);
    draw(&mut r, a, (600, 300));
    let after: Vec<_> = es.iter().map(|e| anchor_of(&r, *e)).collect();
    assert_eq!(
        after, before,
        "every window where it was, A too (it grew to the right)"
    );
}

/// The same to the left: A widened from its left side keeps its right edge; D and E stay.
#[test]
fn a_resize_moves_no_other_window_to_the_left() {
    let mut r = rig(a_1080());
    let (a, es) = row(&mut r);
    let before: Vec<_> = es.iter().map(|e| anchor_of(&r, *e)).collect();
    let d = delta_to(&r.ls, es[2], (10.0, 10.0));
    r.motion(d);
    r.button(BTN_RIGHT, true, LOGO);
    r.motion((-200.0, 0.0));
    draw(&mut r, a, (600, 300));
    r.button(BTN_RIGHT, false, LOGO);
    draw(&mut r, a, (600, 300));
    for i in [0, 1, 3, 4] {
        assert_eq!(anchor_of(&r, es[i]), before[i], "window {i} stays");
    }
    let mut a_moved = before[2];
    a_moved.x -= 200;
    assert_eq!(anchor_of(&r, es[2]), a_moved, "A keeps its right edge");
}

/// Owner, 2026-11-06: "maximize moves the window itself, not the other windows". A maximize
/// covers its neighbours; none of them moves (until then they were pushed off the view).
#[test]
fn a_maximize_moves_no_other_window() {
    let mut r = rig(a_1080());
    let (a, ea) = map(&mut r, "A", (400, 300));
    let (_, eb) = map(&mut r, "B", (800, 300));
    let (_, ec) = map(&mut r, "C", (400, 300));
    move_to(&mut r, ea, (-200, -150));
    move_to(&mut r, eb, (212, -150));
    move_to(&mut r, ec, (1024, -150));
    focus(&mut r, ea);
    super_enter_on(&mut r, ea);
    let max = usable(&r);
    draw(&mut r, a, max);
    assert_eq!(anchor_of(&r, eb), CanvasPoint { x: 212, y: -150 });
    assert_eq!(anchor_of(&r, ec), CanvasPoint { x: 1024, y: -150 });
}

/// A bar appears (an exclusive zone): the maximized window fills what is left; it goes: the whole
/// screen again.
#[test]
fn a_maximized_window_follows_a_bar() {
    use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
    use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
        Anchor, KeyboardInteractivity,
    };
    let mut r = rig(a_1080());
    r.ls.bind_layer_shell();
    let (a, ea) = map(&mut r, "A", (800, 600));
    focus(&mut r, ea);
    super_enter_on(&mut r, ea);
    draw(&mut r, a, (1920, 1080));
    let bar = r.ls.probe.layer_surface(
        &r.ls.qh,
        "bar",
        Layer::Top,
        Anchor::Top | Anchor::Left | Anchor::Right,
        (0, 30),
        30,
        KeyboardInteractivity::None,
    );
    r.ls.pump();
    r.ls.probe.frame_and_draw(&r.ls.qh, bar);
    r.ls.pump();
    r.frame();
    assert_eq!(last_size(&r, a), Some((1920, 1050)), "below the bar");
    draw(&mut r, a, (1920, 1050));
    r.ls.probe.destroy_layer(bar);
    r.ls.pump();
    r.frame();
    assert_eq!(
        last_size(&r, a),
        Some((1920, 1080)),
        "the whole screen again"
    );
}

/// The screen turns to portrait: a window wider than the new room is offered the room; one that
/// fits is left alone, and nothing moves.
#[test]
fn after_a_rotation_a_window_larger_than_the_room_is_offered_the_room() {
    let mut r = rig(a_1080());
    let (big, eb) = map(&mut r, "Big", (1200, 700));
    let (small, _) = map(&mut r, "Small", (500, 400));
    let at = anchor_of(&r, eb);
    let o = r.ls.output();
    let mut portrait = output((1920, 1080), 120);
    portrait.transform = Transform::R90;
    r.ls.reconfigure(o, &portrait);
    r.frame();
    assert_eq!(
        last_size(&r, big),
        Some((1080 - 24, 700)),
        "the room's width"
    );
    assert_eq!(anchor_of(&r, eb), at, "not moved");
    assert!(
        sizes_since(&r, small, 0).iter().all(|s| *s == (0, 0)),
        "{:?}",
        sizes_since(&r, small, 0)
    );
}

/// Session restore's command: a window comes back at its saved size, or maximized again on this
/// screen (whatever size it was saved at) with the place and size it had before, which Super+Enter
/// then gives back.
#[test]
fn the_shell_brings_a_window_back_at_its_size_or_maximized() {
    let mut r = rig(a_1080());
    let (a, ea) = map(&mut r, "A", (800, 600));
    let (b, eb) = map(&mut r, "B", (800, 600));
    let resize = |r: &mut Rig, e, size, maximized| {
        let element = infynitae_core::stage::ElementRef {
            instance: r.ls.state.core().stage().instance(),
            element: e,
        };
        let fx =
            r.ls.state
                .core_mut()
                .shell_command(
                    &mut r.ls.shell,
                    infynitae_core::ShellCommand::ResizeElement {
                        element,
                        size,
                        maximized,
                    },
                )
                .expect("resize");
        r.ls.state.apply(&fx);
        r.ls.pump();
        r.frame();
    };
    resize(&mut r, eb, (640, 480), None);
    assert_eq!(last_size(&r, b), Some((640, 480)));
    resize(&mut r, ea, (2560, 1440), Some(((5.0, 6.0), (700, 500))));
    assert_eq!(
        last_size(&r, a),
        Some((1920, 1080)),
        "this screen's usable area"
    );
    draw(&mut r, a, (1920, 1080));
    // maximized as by Super+Enter: it follows the screen
    let o = r.ls.output();
    r.ls.reconfigure(o, &output((1366, 768), 120));
    r.frame();
    assert_eq!(last_size(&r, a), Some((1366, 768)), "it follows the screen");
    draw(&mut r, a, (1366, 768));
    focus(&mut r, ea);
    super_enter_on(&mut r, ea);
    assert_eq!(last_size(&r, a), Some((700, 500)), "Super+Enter restores");
    assert_eq!(anchor_of(&r, ea), CanvasPoint { x: 5, y: 6 });
}

/// Session restore's fullscreen command: a window restored to fullscreen on an existing output
/// is granted fullscreen presentation; if restored on an output that no longer exists, it
/// remains normal (windowed).
#[test]
fn the_shell_brings_a_window_back_fullscreen_or_normal_if_output_gone() {
    let mut r = rig(a_1080());
    let o = r.ls.output();
    let b_out = r.ls.connect(&output_k("B", (1366, 768), 120, 60_000));
    r.ls.disconnect(b_out);
    r.frame();

    let (a, ea) = map(&mut r, "A", (800, 600));
    let (b, eb) = map(&mut r, "B", (640, 480));
    let resize = |r: &mut Rig, e, size, maximized| {
        let element = infynitae_core::stage::ElementRef {
            instance: r.ls.state.core().stage().instance(),
            element: e,
        };
        let fx =
            r.ls.state
                .core_mut()
                .shell_command(
                    &mut r.ls.shell,
                    infynitae_core::ShellCommand::ResizeElement {
                        element,
                        size,
                        maximized,
                    },
                )
                .expect("resize");
        r.ls.state.apply(&fx);
        r.ls.pump();
        r.frame();
    };

    let fullscreen = |r: &mut Rig, e, output, fs| {
        let element = infynitae_core::stage::ElementRef {
            instance: r.ls.state.core().stage().instance(),
            element: e,
        };
        let fx =
            r.ls.state
                .core_mut()
                .shell_command(
                    &mut r.ls.shell,
                    infynitae_core::ShellCommand::FullscreenElement {
                        element,
                        output,
                        fullscreen: fs,
                    },
                )
                .expect("fullscreen");
        r.ls.state.apply(&fx);
        r.ls.pump();
        r.frame();
    };

    // B was saved with size (640, 480) and fullscreen on b_out (which is now disconnected / gone):
    // resize restores its windowed size, but fullscreen request on gone output leaves it normal (windowed).
    resize(&mut r, eb, (640, 480), None);
    fullscreen(&mut r, eb, Some(b_out), true);
    assert!(
        r.ls.state.core().fullscreen_of(eb).is_none(),
        "output gone: remains normal"
    );
    assert_eq!(last_size(&r, b), Some((640, 480)));

    // A was saved with size (800, 600) and fullscreen on o (which exists): it becomes fullscreen.
    resize(&mut r, ea, (800, 600), None);
    fullscreen(&mut r, ea, Some(o), true);
    assert!(
        r.ls.state.core().fullscreen_of(ea).is_some(),
        "output exists: fullscreen"
    );
    assert_eq!(last_size(&r, a), Some((1920, 1080)));
    draw(&mut r, a, (1920, 1080));

    // Leaving fullscreen puts it back to windowed size.
    fullscreen(&mut r, ea, None, false);
    assert!(
        r.ls.state.core().fullscreen_of(ea).is_none(),
        "fullscreen cleared"
    );
    assert_eq!(last_size(&r, a), Some((800, 600)));
}

#[test]
fn remembered_app_size_reopens_at_last_windowed_size() {
    let mut r = rig(output((1920, 1080), 120));
    let qh = r.ls.qh.clone();

    // First Firefox window opens, sets app_id, draws 1400x900, and closes.
    let a =
        r.ls.probe
            .toplevel_uncommitted(&qh, "firefox-1", (1400, 900));
    r.ls.probe.surfaces[a]
        .toplevel
        .as_ref()
        .unwrap()
        .set_app_id("org.mozilla.firefox".into());
    r.ls.probe.surfaces[a].wl.commit();
    r.ls.pump();
    r.frame();
    r.frame();
    r.ls.probe.destroy_toplevel(a);
    r.ls.pump();
    r.frame();

    // Second Firefox window opens: its initial configure offers the remembered 1400x900 size.
    let b =
        r.ls.probe
            .toplevel_uncommitted(&qh, "firefox-2", (240, 292));
    r.ls.probe.surfaces[b]
        .toplevel
        .as_ref()
        .unwrap()
        .set_app_id("org.mozilla.firefox".into());
    r.ls.probe.surfaces[b].wl.commit();
    r.ls.pump();
    assert_eq!(
        last_size(&r, b),
        Some((1400, 900)),
        "second launch receives remembered windowed size on initial configure"
    );
}

#[test]
fn premap_maximize_configures_maximized_even_when_zoomed() {
    let mut r = rig(output((1920, 1080), 120));
    let qh = r.ls.qh.clone();

    // Zoom camera away from 1.0 before opening Firefox.
    let o = r.ls.output();
    let fx =
        r.ls.state
            .core_mut()
            .shell_command(
                &mut r.ls.shell,
                infynitae_core::ShellCommand::Navigate {
                    output: o,
                    to: infynitae_core::NavigateTo::Canvas(960.0, 540.0),
                    zoom: Some(0.75),
                    stream: infynitae_core::ShellStream::Atomic,
                },
            )
            .expect("zoom camera");
    r.ls.state.apply(&fx);
    r.frame();

    // Window asks for set_maximized before its initial commit (as Firefox does), then maps.
    let a =
        r.ls.probe
            .toplevel_uncommitted(&qh, "firefox-max", (240, 292));
    r.ls.probe.surfaces[a]
        .toplevel
        .as_ref()
        .unwrap()
        .set_maximized();
    r.ls.probe.surfaces[a].wl.commit();
    r.ls.pump();
    r.frame();
    r.frame();
    r.frame();

    // Once mapped, maximize_opened grants Maximized (state 1) and full usable size even at zoom 0.75.
    let states =
        r.ls.probe
            .toplevel_configures
            .iter()
            .rev()
            .find(|(i, _, _)| *i == a)
            .map(|(_, _, st)| st.clone())
            .expect("maximize configure");
    assert!(
        states.contains(&1),
        "mapped configure carries Maximized state even when zoomed: {states:?}"
    );
    assert_eq!(last_size(&r, a), Some(usable(&r)));
}

#[test]
fn window_and_registry_binary_search_survive_churn() {
    let mut r = rig(a_1080());
    let mut opened = Vec::new();
    for _ in 0..6 {
        let (idx, id) = map(&mut r, "W", (300, 200));
        let root_key =
            r.ls.state
                .core()
                .stage()
                .tree(id)
                .expect("tree")
                .surfaces
                .iter()
                .find(|s| matches!(s.role, infynitae_core::snapshot::SurfaceRole::Root))
                .expect("root")
                .key;
        opened.push((idx, id, root_key));
    }

    // Destroy first, middle, and last windows to create gaps in both elements and registry.
    let mut dead = Vec::new();
    for drop_i in [0, 3, 5] {
        let (idx, id, key) = opened[drop_i];
        r.ls.probe.destroy_toplevel(idx);
        r.ls.probe.surfaces[idx].wl.destroy();
        r.ls.pump();
        dead.push((id, key));
    }
    // Open two more windows after the gaps.
    for _ in 0..2 {
        let (idx, id) = map(&mut r, "W2", (300, 200));
        let root_key =
            r.ls.state
                .core()
                .stage()
                .tree(id)
                .expect("tree")
                .surfaces
                .iter()
                .find(|s| matches!(s.role, infynitae_core::snapshot::SurfaceRole::Root))
                .expect("root")
                .key;
        opened.push((idx, id, root_key));
    }

    let live_ids: Vec<_> = r.ls.state.elements().collect();
    assert!(
        live_ids.windows(2).all(|w| w[0] < w[1]),
        "elements remain strictly ascending"
    );
    for (id, key) in &dead {
        assert!(r.ls.state.window(*id).is_none());
        assert!(r.ls.state.registry().surface(*key).is_none());
    }
    for &(_, id, key) in &opened {
        if dead.iter().any(|(d, _)| *d == id) {
            continue;
        }
        let win_surf = r.ls.state.window_surface(id).expect("live window surface");
        let reg_surf =
            r.ls.state
                .registry()
                .surface(key)
                .expect("live registry surface");
        assert_eq!(&win_surf, reg_surf);
    }
}
