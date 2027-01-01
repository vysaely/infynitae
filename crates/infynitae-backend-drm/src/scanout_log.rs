//! Why a fullscreen window's frames do not go to the screen as they are (LATENCY_STATS). Smithay
//! says so only in `trace!` lines, one for each thing it tried, every frame. While a screen shows
//! a fullscreen window, each kind of refusal is printed once; the rest of the time nothing is.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use infynitae_wayland::log_line;

use tracing::callsite::Identifier;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

const TARGET: &str = "smithay::backend::drm::compositor";

static WATCHING: AtomicBool = AtomicBool::new(false);
static WATCH_EPOCH: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Per-thread O(1) callsite caches: `plain` persists across epochs (a callsite's wording is
    /// fixed), while `seen` resets whenever `WATCH_EPOCH` advances on a new fullscreen window.
    static LOCAL_CACHE: RefCell<(u64, HashSet<Identifier>, HashSet<Identifier>)> =
        RefCell::new((0, HashSet::new(), HashSet::new()));
}

/// Whether the next frames show a fullscreen window; a new fullscreen window reports afresh.
pub(crate) fn watch(on: bool) {
    if on && !WATCHING.swap(true, Ordering::Relaxed) {
        WATCH_EPOCH.fetch_add(1, Ordering::Relaxed);
    } else if !on {
        WATCHING.store(false, Ordering::Relaxed);
    }
}

/// Starts listening; a later call changes nothing.
pub(crate) fn install() {
    let installed = tracing::subscriber::set_global_default(Refusals).is_ok();
    // a silent log must say why: a build that compiled trace lines out can never explain a refusal
    log_line!(
        "[infynitae] Direct scanout log: listening {installed}, built with trace lines up to {}",
        tracing::level_filters::STATIC_MAX_LEVEL
    );
}

/// A refusal, as opposed to Smithay's other trace lines.
fn is_refusal(message: &str) -> bool {
    // Smithay says this of every element that is not the cursor when it tries the cursor plane,
    // every frame: not why a window was not shown directly (review 2026-11-12: 369 such lines
    // pointed at windows and popups that were never the cause)
    if message.contains("element kind not cursor") {
        return false;
    }
    ["skipping", "failed", "could not", "Can't obtain", "too big"]
        .iter()
        .any(|word| message.contains(word))
}

struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

struct Refusals;

impl Subscriber for Refusals {
    fn register_callsite(
        &self,
        metadata: &'static Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        if metadata.target().starts_with(TARGET) {
            tracing::subscriber::Interest::sometimes()
        } else {
            tracing::subscriber::Interest::never()
        }
    }

    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        WATCHING.load(Ordering::Relaxed) && metadata.target().starts_with(TARGET)
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        if !WATCHING.load(Ordering::Relaxed) {
            return;
        }
        let callsite = event.metadata().callsite();
        let epoch = WATCH_EPOCH.load(Ordering::Relaxed);
        let already_known = LOCAL_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            if cache.0 != epoch {
                cache.0 = epoch;
                cache.2.clear();
            }
            cache.1.contains(&callsite) || cache.2.contains(&callsite)
        });
        if already_known {
            return;
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        if !is_refusal(&message.0) {
            // a callsite's words are fixed, only its values change: it never becomes a refusal
            LOCAL_CACHE.with(|cell| {
                cell.borrow_mut().1.insert(callsite);
            });
            return;
        }
        let newly_seen = LOCAL_CACHE.with(|cell| cell.borrow_mut().2.insert(callsite));
        if newly_seen {
            log_line!("[infynitae] Not shown directly: {}", message.0);
        }
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_refusals_are_reported() {
        assert!(super::is_refusal(
            "skipping direct scan-out on plane, test failed"
        ));
        assert!(super::is_refusal("failed to assign element to primary"));
        assert!(!super::is_refusal("testing direct scan-out for element"));
        assert!(super::is_refusal("failed to add framebuffer: Unsupported"));
        assert!(super::is_refusal(
            "could not import framebuffer for element"
        ));
        assert!(super::is_refusal(
            "Can't obtain cursor's underlying storage"
        ));
        assert!(super::is_refusal(
            "element 3 too big for cursor plane(s), skipping"
        ));
        assert!(!super::is_refusal("assigned element 3 to primary"));
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::is_refusal;

    #[test]
    fn the_cursor_plane_note_on_other_elements_is_no_refusal() {
        assert!(!is_refusal(
            "skipping element Id(1) on cursor plane(s), element kind not cursor"
        ));
        assert!(is_refusal("skipping primary plane, no damage"));
    }
}
