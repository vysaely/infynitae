//! A window that was sent its first configure and has drawn nothing yet gets an
//! `xdg_wm_base.ping` after [`FIRST`], then again after twice the wait, up to [`LAST`].
//!
//! Waydroid needs it (found in the VM, 2026-12-14). Its composer opens a window with
//! `wl_display_roundtrip` on an event queue a second of its threads reads too. When that thread
//! takes the roundtrip's answer, the first one sleeps until any other event comes, and a window
//! that has not drawn is sent none: Android hangs and no app shows. A ping is such an event. A
//! client that is only slow to start answers it and goes on.
//!
//! The wait for a drawn window ends with the last ping, so a client that never draws does not
//! keep waking the loop.

use std::time::Duration;

use infynitae_core::stage::ElementId;

/// The wait before the first ping.
pub const FIRST: Duration = Duration::from_millis(250);
/// The longest wait between two pings; the ping after it is the last.
pub const LAST: Duration = Duration::from_secs(16);

/// The configured windows that have not drawn: when each is pinged next and the wait before that.
#[derive(Default)]
pub struct Unmapped {
    pending: Vec<(ElementId, Duration, Duration)>,
}

impl Unmapped {
    /// `element` was sent its first configure at `now`.
    pub fn start(&mut self, element: ElementId, now: Duration) {
        self.pending.retain(|(e, ..)| *e != element);
        self.pending.push((element, now + FIRST, FIRST));
    }

    /// The windows to ping at `now`; those that mapped or went (`!waiting`) are forgotten.
    pub fn due(&mut self, now: Duration, waiting: impl Fn(ElementId) -> bool) -> Vec<ElementId> {
        let mut out = Vec::new();
        self.pending.retain_mut(|(e, at, wait)| {
            if !waiting(*e) {
                return false;
            }
            if *at > now {
                return true;
            }
            out.push(*e);
            *wait *= 2;
            *at = now + *wait;
            *wait <= LAST
        });
        out
    }

    /// When the next ping is due; `None` when no window waits.
    pub fn deadline(&self) -> Option<Duration> {
        self.pending.iter().map(|(_, at, _)| *at).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u64) -> ElementId {
        infynitae_core::stage::ElementRef::from_raw(1, n)
            .unwrap()
            .element
    }

    #[test]
    fn the_wait_doubles_and_ends() {
        let mut u = Unmapped::default();
        u.start(id(1), Duration::ZERO);
        let mut at = Vec::new();
        while let Some(next) = u.deadline() {
            assert!(u.due(next - Duration::from_millis(1), |_| true).is_empty());
            assert_eq!(u.due(next, |_| true), [id(1)]);
            at.push(next.as_millis());
        }
        assert_eq!(at, [250, 750, 1750, 3750, 7750, 15750, 31750]);
    }

    #[test]
    fn a_window_that_mapped_or_went_is_forgotten() {
        let mut u = Unmapped::default();
        u.start(id(1), Duration::ZERO);
        u.start(id(2), Duration::ZERO);
        assert_eq!(u.due(FIRST, |e| e == id(2)), [id(2)]);
        assert!(u.due(FIRST * 2, |_| false).is_empty());
        assert_eq!(u.deadline(), None);
    }
}
