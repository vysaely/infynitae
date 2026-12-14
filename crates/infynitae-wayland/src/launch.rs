//! Which new windows the user opened (owner, 2026-10-24): with FOCUS_ON_OPEN / TELEPORT_ON_OPEN
//! set to "user", only those take the focus and move the camera; a window an app opens by itself
//! (a popup window, a second app window, a link opened in a running browser) appears quietly.
//!
//! A window is the user's when
//! 1. its process carries the `INFYNITAE_LAUNCH` tag of a launch from a shortcut (Super+Q/W/E,
//!    the launcher, a config `EXEC_` binding) that started or ended (a launcher exits as it
//!    starts the app) less than [`TAGGED`] ago: the tag is inherited, so the app a launcher
//!    starts has it too, even after the launcher is gone;
//! 2. any such launch started or ended less than [`ANY_LAUNCH`] ago: a single-instance app
//!    (an open browser, file manager) shows the new window from its old process, and X11
//!    windows all belong to xwayland-satellite;
//! 3. the user typed or clicked less than [`TYPED`] ago and the window is a child window
//!    (`xdg_toplevel` parent) of the focused one, or its process descends from the focused
//!    window's (a command run in the focused terminal);
//! 4. it opens fullscreen or as large as a screen: a game, started from a launcher (Steam, a
//!    Roblox launcher) long enough ago that no rule above still traces it, and often shown through
//!    xwayland-satellite. It takes the screen whoever opened it, so it takes the keys and the
//!    camera with it (owner's report, 2026-11-19: games opened unfocused, wherever the free space was);
//! 5. it follows the focused window of the same app (process and app id), which closed less than
//!    [`REPLACED`] ago: each page of a Windows installer (.msi) is a window of its own, and from
//!    the second on, keys went nowhere (found in the VM, 2026-12-14).

use std::process::{Child, Command};
use std::time::{Duration, Instant};

use infynitae_core::stage::ElementId;
use smithay::reexports::wayland_server::Resource;

use crate::WaylandState;

/// A tagged window counts when its launch is this recent.
pub const TAGGED: Duration = Duration::from_secs(15);
/// Any window counts when a launch is this recent.
pub const ANY_LAUNCH: Duration = Duration::from_secs(3);
/// A window of a child of the focused window counts when the user acted this recently.
pub const TYPED: Duration = Duration::from_secs(5);
/// A window of the app whose focused window closed this recently takes its place.
pub const REPLACED: Duration = Duration::from_secs(1);
/// The environment variable a launch's processes carry.
const TAG: &str = "INFYNITAE_LAUNCH";

/// One launch from a shortcut: its process, when it started, when it ended.
struct Launch {
    id: u64,
    child: Child,
    started: Instant,
    ended: Option<Instant>,
}

impl Launch {
    /// Notes the end of the launch's process once it exited. `now` stands for the exit time:
    /// [`Launches::poll`] runs at every dispatch, so it is at most one loop iteration late. A
    /// process the orphan reaper took first (`ECHILD`) ended when it was reaped.
    fn poll(&mut self, now: Instant) {
        if self.ended.is_some() {
            return;
        }
        match self.child.try_wait() {
            Ok(None) => {}
            Ok(Some(_)) => self.ended = Some(now),
            Err(_) => {
                self.ended = Some(
                    crate::ownership::reaped_at(self.child.id())
                        .unwrap_or(now)
                        .min(now),
                );
            }
        }
    }

    /// The launch's latest moment: its start, or its end once its process exited (a launcher
    /// exits as it starts the app). Not "now while running": a terminal started from Super+Q
    /// runs for hours, and everything run in it would count as just launched.
    fn moment(&mut self, now: Instant) -> Instant {
        self.poll(now);
        self.ended.unwrap_or(self.started).max(self.started)
    }
}

#[derive(Default)]
pub(crate) struct Launches {
    next: u64,
    list: Vec<Launch>,
    /// The process and app id of the last window that closed with the focus, and when.
    closed_focused: Option<(u32, String, Instant)>,
}

impl Launches {
    /// Starts `cmd` as a launch from a shortcut, tagged.
    pub(crate) fn spawn(&mut self, cmd: &mut Command) -> std::io::Result<()> {
        self.next += 1;
        let id = self.next;
        let child = cmd.env(TAG, id.to_string()).spawn()?;
        self.list.push(Launch {
            id,
            child,
            started: Instant::now(),
            ended: None,
        });
        Ok(())
    }

    /// Notes the launches whose process exited since the last call (every dispatch), so an
    /// end is dated when it happened, not when a window next asks.
    pub(crate) fn poll(&mut self) {
        let now = Instant::now();
        for l in &mut self.list {
            l.poll(now);
        }
        self.prune(now);
    }

    /// Ended launches older than any rule are forgotten.
    fn prune(&mut self, now: Instant) {
        self.list
            .retain_mut(|l| now.duration_since(l.moment(now)) < TAGGED);
    }
}

/// A process's environment holds exactly this `KEY=value` entry.
fn env_has(pid: u32, entry: &[u8]) -> bool {
    std::fs::read(format!("/proc/{pid}/environ"))
        .is_ok_and(|env| env.split(|b| *b == 0).any(|kv| kv == entry))
}

/// The `INFYNITAE_LAUNCH` tag in a process's environment.
fn tag_of(pid: u32) -> Option<u64> {
    tag_in(&std::fs::read(format!("/proc/{pid}/environ")).ok()?)
}

/// The tag in an environment block (`/proc/<pid>/environ`: NUL-separated `KEY=value`). Pure.
fn tag_in(env: &[u8]) -> Option<u64> {
    env.split(|b| *b == 0)
        .find_map(|kv| kv.strip_prefix(format!("{TAG}=").as_bytes()))
        .and_then(|v| std::str::from_utf8(v).ok()?.parse().ok())
}

/// A process's parent.
fn parent_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // pid (comm) state ppid …: comm may hold spaces and parentheses
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// `pid` is `ancestor` or one of its descendants.
fn descends_from(mut pid: u32, ancestor: u32) -> bool {
    for _ in 0..64 {
        if pid == ancestor {
            return true;
        }
        match parent_of(pid) {
            Some(p) if p > 1 => pid = p,
            _ => return false,
        }
    }
    false
}

impl WaylandState {
    /// The process of the client that shows `element`.
    pub(crate) fn client_pid(&self, element: ElementId) -> Option<u32> {
        let surface = self.window_surface(element)?;
        let creds = surface.client()?.get_credentials(&self.dh).ok()?;
        u32::try_from(creds.pid).ok()
    }

    /// Whether the new window `a` comes from a process that the process of `b` started: how an
    /// app runs a helper with its own connection, such as the captcha window a game opens. Two
    /// windows of one connection do not count (another app's window in the tests, every X11
    /// window through xwayland-satellite).
    pub fn started_by_app_of(&self, a: ElementId, b: ElementId) -> bool {
        self.client_pid(a)
            .zip(self.client_pid(b))
            .is_some_and(|(child, parent)| {
                child_of(child, parent, |pid| {
                    crate::ownership::stat_of(pid).map(|(_, ppid)| ppid)
                })
            })
    }

    /// `element` is about to go: when it has the focus, its app's next window may take it (rule 5).
    pub(crate) fn note_focused_closing(&mut self, element: ElementId) {
        if self.core.focus().target() == Some(element) {
            self.launches.closed_focused = self
                .process_and_app_id(element)
                .map(|(pid, app_id)| (pid, app_id, Instant::now()));
        }
    }

    fn process_and_app_id(&self, element: ElementId) -> Option<(u32, String)> {
        let app_id = self.core.stage().meta(element)?.app_id.clone()?;
        Some((self.client_pid(element)?, app_id))
    }

    /// Rule 5: `element` follows its app's focused window, which just closed.
    fn replaces_focused(&self, element: ElementId, now: Instant) -> bool {
        self.launches
            .closed_focused
            .as_ref()
            .filter(|(_, _, at)| now.duration_since(*at) < REPLACED)
            .zip(self.process_and_app_id(element))
            .is_some_and(|((pid, app_id, _), new)| new == (*pid, app_id.clone()))
    }

    /// Whether the user opened the new window `element` (module docs), given when they last
    /// typed or clicked.
    pub fn opened_by_user(&mut self, element: ElementId, last_input: Instant) -> bool {
        let now = Instant::now();
        self.launches.prune(now);
        if self.core.fullscreen_of(element).is_some() || self.core.fills_a_screen(element) {
            return true;
        }
        let typed = now.duration_since(last_input) < TYPED;
        // a dialog or child window of the focused window, right after the user acted on it
        let focused = self.core.focus().target().filter(|f| *f != element);
        if typed && focused.is_some() && self.core.toplevel_parent(element) == focused {
            return true;
        }
        let Some(pid) = self.client_pid(element) else {
            return false;
        };
        // a program that asks never to take the focus (agy-task's watch window, other background
        // tools started from the focused terminal)
        if env_has(pid, b"INFYNITAE_NO_FOCUS=1") {
            return false;
        }
        if self.replaces_focused(element, now) {
            return true;
        }
        let tag = tag_of(pid);
        for l in &mut self.launches.list {
            let age = now.duration_since(l.moment(now));
            if age < ANY_LAUNCH || (tag == Some(l.id) && age < TAGGED) {
                return true;
            }
        }
        typed
            && focused
                .and_then(|f| self.client_pid(f))
                .is_some_and(|focused| focused != pid && descends_from(pid, focused))
    }

    /// `pid` belongs to a launch from a shortcut (rule 1): a launcher started from Super+W, or
    /// what it started.
    pub(crate) fn is_launch_process(&mut self, pid: u32) -> bool {
        let now = Instant::now();
        let Some(tag) = tag_of(pid) else {
            return false;
        };
        self.launches
            .list
            .iter_mut()
            .any(|l| l.id == tag && now.duration_since(l.moment(now)) < TAGGED)
    }

    /// FOCUS_ON_OPEN / TELEPORT_ON_OPEN = "user": only windows the user opened.
    pub fn open_policy_user_only(&self) -> (bool, bool) {
        (self.focus_open_user_only, self.teleport_open_user_only)
    }

    /// FOCUS_ON_OPEN = "priority" (owner, 2026-10-29): a new window takes the focus unless the
    /// focus is busy with something it must not be pulled from. In rank order:
    /// 1. a window the user opened always takes it (`opened_by_user`);
    /// 2. Do Not Disturb on (the control menu's switch, [`WaylandState::do_not_disturb`]): no
    ///    other window does;
    /// 3. a fullscreen window keeps it (a game, a video): only its own child windows (a dialog of
    ///    that app) take it;
    /// 4. otherwise the new window takes it.
    ///
    /// A held window opens without the focus and asks for attention (as a link opened from
    /// another app does), so Super+Tab or a click reaches it.
    pub fn open_focus_held(&self, element: ElementId, by_user: bool) -> bool {
        if by_user {
            return false;
        }
        if self.do_not_disturb() {
            return true;
        }
        let focused = self.core.focus().target().filter(|f| *f != element);
        focused.is_some_and(|f| {
            self.core.fullscreen_of(f).is_some()
                && self.core.toplevel_parent(element) != Some(f)
                && !self.started_by_app_of(element, f)
        })
    }

    /// Whether FOCUS_ON_OPEN is "priority" ([`Self::open_focus_held`]).
    pub fn open_policy_priority(&self) -> bool {
        self.focus_open_priority
    }

    /// The control menu's Do Not Disturb: its flag file exists
    /// (`$XDG_RUNTIME_DIR/infynitae/do-not-disturb`, `live/control-menu`).
    pub fn do_not_disturb(&self) -> bool {
        self.dnd_flag.as_ref().is_some_and(|p| p.exists())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tag is found in an environment block, and descent through the parent chain. No
    /// process is started: this binary's ownership tests end every child of the process.
    #[test]
    fn the_tag_is_read_and_descent_is_followed() {
        assert_eq!(tag_in(b"A=1\0INFYNITAE_LAUNCH=7\0B=2\0"), Some(7));
        assert_eq!(
            tag_in(b"INFYNITAE_LAUNCHER=7\0"),
            None,
            "a longer name is another variable"
        );
        assert_eq!(tag_in(b"INFYNITAE_LAUNCH=x\0"), None);
        let me = std::process::id();
        let parent = parent_of(me).expect("the test has a parent");
        assert!(descends_from(me, parent));
        assert!(descends_from(me, me));
        assert!(!descends_from(parent, me));
        // the tag of this process is whatever its environment says (a test run from a terminal
        // started by a shortcut inherits one)
        let expected = std::env::var("INFYNITAE_LAUNCH")
            .ok()
            .and_then(|v| v.parse().ok());
        assert_eq!(tag_of(me), expected);
    }
}

/// Whether `child`'s parent process is `parent`, by `ppid_of`.
fn child_of(child: u32, parent: u32, ppid_of: impl Fn(i32) -> Option<i32>) -> bool {
    child != parent
        && i32::try_from(child)
            .ok()
            .and_then(ppid_of)
            .is_some_and(|ppid| u32::try_from(ppid) == Ok(parent))
}

#[cfg(test)]
mod child_of_tests {
    use super::child_of;

    #[test]
    fn only_a_direct_child_counts() {
        let ppid = |pid: i32| match pid {
            200 => Some(100),
            300 => Some(200),
            _ => None,
        };
        assert!(child_of(200, 100, ppid));
        assert!(!child_of(300, 100, ppid), "a grandchild");
        assert!(!child_of(100, 100, ppid), "the same process");
        assert!(!child_of(400, 100, ppid), "unknown");
    }
}
