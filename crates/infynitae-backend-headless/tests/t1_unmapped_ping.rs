//! A window that was configured and has drawn nothing is pinged, on a growing wait: Waydroid's
//! composer sleeps until some event comes when its two threads race for a roundtrip's answer.

mod common;

use common::input::*;
use std::time::Duration;

fn ms(v: u64) -> Duration {
    Duration::from_millis(v)
}

/// A window that takes its configure and does not draw (the probe draws on the first configure,
/// so it is told it has). Returns the probe's index of it.
fn undrawn(r: &mut Rig) -> usize {
    let idx =
        r.ls.probe
            .toplevel_uncommitted(&r.ls.qh, "undrawn", (300, 200));
    r.ls.probe.surfaces[idx].configured = true;
    r.ls.probe.surfaces[idx].wl.commit();
    r.ls.pump();
    assert!(r.ls.probe.configures.contains(&"undrawn"));
    idx
}

#[test]
fn an_undrawn_window_is_pinged_until_the_last_wait() {
    let mut r = Rig::x8();
    r.ls.run_until(r.ls.now + Duration::from_secs(40));
    assert_eq!(r.ls.probe.pings, 0, "drawn windows are not pinged");
    let start = r.ls.now;
    undrawn(&mut r);
    r.ls.run_until(start + ms(200));
    assert_eq!(r.ls.probe.pings, 0, "not before the first wait");
    r.ls.run_until(start + ms(350));
    assert_eq!(r.ls.probe.pings, 1);
    r.ls.run_until(start + ms(1000));
    assert_eq!(r.ls.probe.pings, 2, "again after twice the wait");
    r.ls.run_until(start + Duration::from_secs(120));
    assert_eq!(r.ls.probe.pings, 7, "and no more after the last");
}

#[test]
fn a_window_that_draws_or_goes_is_pinged_no_more() {
    let mut r = Rig::x8();
    let start = r.ls.now;
    let drawn = undrawn(&mut r);
    r.ls.run_until(start + ms(350));
    assert_eq!(r.ls.probe.pings, 1);
    r.ls.probe.draw(&r.ls.qh, drawn);
    r.ls.pump();
    r.ls.run_until(start + Duration::from_secs(10));
    assert_eq!(r.ls.probe.pings, 1, "it drew");

    let start = r.ls.now;
    let gone = undrawn(&mut r);
    r.ls.run_until(start + ms(350));
    assert_eq!(r.ls.probe.pings, 2);
    r.ls.probe.destroy_toplevel(gone);
    r.ls.pump();
    r.ls.run_until(start + Duration::from_secs(10));
    assert_eq!(r.ls.probe.pings, 2, "it went");
}
