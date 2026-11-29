//! keyboard-shortcuts-inhibit-v1 with a real client: an inhibitor is active only while its window
//! has keyboard focus, and while it is, a bound chord without Super reaches the window as keys and
//! every Super chord stays the compositor's.

mod common;

use std::time::Duration;

use common::{Lockstep, Probe, output};
use infynitae_backend_headless::{keyboard_key, set_focus};
use infynitae_core::input::keys::{
    KEY_A, KEY_ENTER, KEY_LEFTALT, KEY_LEFTMETA, KEY_SYSRQ, KEY_T, KEY_TAB, KeyAction,
    UserBindings, parse_chord,
};
use infynitae_core::stage::ElementId;
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1;
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1::{
    self, ZwpKeyboardShortcutsInhibitorV1,
};

wayland_client::delegate_noop!(Probe: ignore ZwpKeyboardShortcutsInhibitManagerV1);

/// `active` / `inactive` go to the probe's log.
impl wayland_client::Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for Probe {
    fn event(
        st: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        ev: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
        match ev {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => st.log.push("active".into()),
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => st.log.push("inactive".into()),
            _ => {}
        }
    }
}

struct S {
    ls: Lockstep,
    t: u64,
}

impl S {
    fn pump(&mut self) {
        self.ls.pump();
        let t = self.ls.now + Duration::from_micros(1000);
        self.ls.run_until(t);
    }

    /// One 60 Hz period: the output draws, and what is under the pointer is known.
    fn frame(&mut self) {
        self.ls.pump();
        let t = self.ls.now + Duration::from_micros(16_667);
        self.ls.run_until(t);
    }

    fn key(&mut self, k: u32, pressed: bool) {
        self.t += 1000;
        keyboard_key(&mut self.ls.state, &mut self.ls.input, k, pressed, self.t).expect("key");
        self.pump();
    }

    fn focus(&mut self, e: ElementId) {
        set_focus(&mut self.ls.state, &mut self.ls.input, Some(e)).expect("set_focus");
        self.pump();
    }

    /// `key` pressed and released with the keys `held` down around it: whether the focused
    /// client got the key.
    fn held_reaches_client(&mut self, held: &[u32], key: u32) -> bool {
        let before = self.ls.probe.key_events.len();
        for &h in held {
            self.key(h, true);
        }
        self.key(key, true);
        self.key(key, false);
        for &h in held.iter().rev() {
            self.key(h, false);
        }
        self.ls.probe.key_events[before..]
            .iter()
            .any(|(k, pressed)| *k == key && *pressed)
    }

    /// Super+`key`: whether the focused client got the key.
    fn chord_reaches_client(&mut self, key: u32) -> bool {
        self.held_reaches_client(&[KEY_LEFTMETA], key)
    }

    /// The inhibitor of the window drawn by the probe's surface `idx`.
    fn inhibit(&mut self, idx: usize) -> ZwpKeyboardShortcutsInhibitorV1 {
        let (name, _, _) = self
            .ls
            .probe
            .globals
            .iter()
            .find(|(_, i, _)| i == "zwp_keyboard_shortcuts_inhibit_manager_v1")
            .cloned()
            .expect("the inhibit manager is offered");
        let manager: ZwpKeyboardShortcutsInhibitManagerV1 =
            self.ls.registry().bind(name, 1, &self.ls.qh, ());
        let seat = self.ls.probe.seat.clone().expect("seat");
        let surface = self.ls.probe.surfaces[idx].wl.clone();
        let inhibitor = manager.inhibit_shortcuts(&surface, &seat, &self.ls.qh, ());
        self.pump();
        inhibitor
    }
}

#[test]
fn the_focused_window_takes_the_shortcuts_and_gives_them_back() {
    let mut ls = Lockstep::new(Some(output((1920, 1080), 120)));
    let qh = ls.qh.clone();
    let w1 = ls.probe.toplevel(&qh, "W1", (400, 300), 0);
    ls.probe.toplevel(&qh, "W2", (400, 300), 0);
    ls.pump();
    let e: Vec<ElementId> = ls.state.elements().collect();
    let mut s = S { ls, t: 10_000 };
    s.focus(e[0]);
    assert!(
        !s.held_reaches_client(&[], KEY_SYSRQ),
        "Print is a shortcut"
    );

    s.ls.probe.log.clear();
    let inhibitor = s.inhibit(w1);
    assert_eq!(s.ls.probe.log, ["active"], "focused: active at once");
    assert!(
        s.held_reaches_client(&[], KEY_SYSRQ),
        "inhibited: the window gets Print"
    );
    assert!(
        !s.chord_reaches_client(KEY_ENTER),
        "inhibited: Super+Enter stays a shortcut"
    );

    // Super+Tab stays yours, so a game cannot trap you in it (owner, 2026-11-01)
    assert!(
        !s.chord_reaches_client(KEY_TAB),
        "inhibited: Super+Tab does not reach the window"
    );
    assert_eq!(
        s.ls.state.core().focus().target(),
        Some(e[1]),
        "and it switches windows"
    );
    s.focus(e[0]);

    s.ls.probe.log.clear();
    s.focus(e[1]);
    assert_eq!(s.ls.probe.log, ["inactive"], "unfocused: inactive");
    assert!(
        !s.held_reaches_client(&[], KEY_SYSRQ),
        "another window: Print is a shortcut"
    );

    s.focus(e[0]);
    s.ls.probe.log.clear();
    inhibitor.destroy();
    s.pump();
    assert!(
        !s.held_reaches_client(&[], KEY_SYSRQ),
        "destroyed: the shortcuts are back"
    );
}

/// A fullscreen game with the pointer locked holds the shortcuts (owner, 2026-11-29: Stalcraft
/// took them all). Super alone, Super+A, the user's own Super chord and Super+Tab still reach
/// Infynitae; Tab and the user's Alt+F4 reach the game.
#[test]
fn a_fullscreen_game_with_the_shortcuts_and_the_pointer_keeps_no_super_chord() {
    use infynitae_backend_headless::pointer_motion;

    let mut ls = Lockstep::new(Some(output((1920, 1080), 120)));
    // the config's defaults (SUPER_FREES_CURSOR, FULLSCREEN_PAN), read at login
    ls.state.core_mut().set_free_cursor_on_super(true);
    ls.state.core_mut().set_fullscreen_pan(true);
    let alt_f4 = parse_chord("ALT+F4").expect("ALT+F4");
    // BIND_TERMINAL="SUPER+T" and a user Alt+F4 that closes the window
    ls.state.core_mut().set_key_bindings(UserBindings {
        chords: vec![
            (
                parse_chord("SUPER+T").expect("SUPER+T"),
                Some(KeyAction::SpawnTerminal),
            ),
            (alt_f4, Some(KeyAction::CloseFocused)),
        ],
        moved: vec![KeyAction::SpawnTerminal],
    });
    let qh = ls.qh.clone();
    // both open in the middle, OTHER on top; the pointer goes to a corner of the game OTHER
    // leaves free
    let game = ls.probe.toplevel(&qh, "GAME", (800, 600), 0);
    ls.pump();
    ls.probe.draw(&qh, game);
    ls.pump();
    let other = ls.probe.toplevel(&qh, "OTHER", (400, 300), 0);
    ls.pump();
    ls.probe.draw(&qh, other);
    ls.pump();
    let e: Vec<ElementId> = ls.state.elements().collect();
    let (game_id, other_id) = (e[0], e[1]);
    let mut s = S { ls, t: 10_000 };
    s.focus(other_id);
    s.focus(game_id);
    s.t += 1000;
    pointer_motion(
        &mut s.ls.state,
        &mut s.ls.input,
        (300.0, 250.0),
        (300.0, 250.0),
        s.t,
    )
    .expect("motion");
    s.frame();
    s.ls.probe.lock_pointer(&qh, game, false);
    s.frame();
    let _inhibitor = s.inhibit(game);
    assert!(
        s.ls.state.core().constraint().is_some(),
        "precondition: the game holds the pointer"
    );

    // windowed: holding Super alone frees the cursor
    s.key(KEY_LEFTMETA, true);
    assert!(
        s.ls.state.core().constraint().is_none(),
        "inhibited: Super alone still frees the cursor"
    );
    s.key(KEY_LEFTMETA, false);
    assert!(
        s.ls.state.core().constraint().is_some(),
        "and gives it back"
    );

    s.ls.probe.surfaces[game]
        .toplevel
        .as_ref()
        .expect("toplevel")
        .set_fullscreen(None);
    s.pump();
    s.ls.probe.surfaces[game].size = (1920, 1080);
    s.ls.probe.draw(&qh, game);
    s.frame();
    let out = s.ls.output();
    assert_eq!(s.ls.state.core().presentation(out), Some(game_id));
    assert_eq!(s.ls.state.core().focus().target(), Some(game_id));
    assert!(
        s.ls.state.core().constraint().is_some(),
        "precondition: still locked in fullscreen"
    );

    assert!(!s.chord_reaches_client(KEY_A), "Super+A stays ours");
    assert!(
        s.ls.wait_for_launcher_action("control-menu", Duration::from_secs(2)),
        "and opens the control menu: {:?}",
        s.ls.recorded_launcher_actions()
    );
    assert!(
        !s.chord_reaches_client(KEY_T),
        "the user's Super+T stays ours"
    );
    assert!(
        s.ls.wait_for_launcher_action("terminal", Duration::from_secs(2)),
        "and starts the terminal: {:?}",
        s.ls.recorded_launcher_actions()
    );
    assert!(s.held_reaches_client(&[], KEY_TAB), "Tab reaches the game");
    assert!(
        s.held_reaches_client(&[KEY_LEFTALT], alt_f4.key),
        "the user's Alt+F4 reaches the game"
    );
    assert_eq!(
        s.ls.state.core().focus().target(),
        Some(game_id),
        "and closes nothing"
    );

    assert!(!s.chord_reaches_client(KEY_TAB), "Super+Tab stays ours");
    assert_eq!(
        s.ls.state.core().focus().target(),
        Some(other_id),
        "and leaves the game"
    );
    assert!(
        s.ls.state.core().is_presentation_suppressed(out),
        "the game steps aside"
    );
    assert!(
        s.ls.state.core().constraint().is_none(),
        "and lets go of the cursor"
    );
}
