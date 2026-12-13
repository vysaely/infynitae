//! Who may use the privileged protocols (owner decision 2026-10-31, `docs/SECURITY.md`).
//!
//! A privileged global (screen capture, clipboard management, virtual input, input method, the
//! window list, the session lock, display control, layer-shell) is advertised to a client only
//! when the policy allows that client the global's capability. A client that is not allowed never
//! sees the global, and a bind to it fails like a bind to a global that does not exist.
//!
//! - A **sandboxed** client (connected through a security-context-v1 listener, as Flatpak does)
//!   is allowed a capability only when its sandbox app id is on that capability's list.
//! - A **native** client is known by its real executable: the device and inode of the file
//!   `/proc/<pid>/exe` points to, never its file name. It is allowed when the list has the word
//!   `native`, or names its program (looked up in `PATH`, `~/.local/bin`, `/usr/lib`,
//!   `/usr/libexec`) or its absolute path.
//! - Infynitae's own helpers are always allowed what they need.
//! - The compositor's own connections (an internal socket pair, the tests) are trusted.
//!
//! A native app already runs with the user's rights, so for native apps the lists guard against
//! accidents more than against attacks; the boundary that matters is the sandbox.

use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use smithay::reexports::wayland_server::Client;

use crate::ClientState;

/// A group of privileged globals that is allowed or denied as one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Capability {
    /// wlr-screencopy, ext-image-copy-capture (screens and windows).
    Capture,
    /// wlr- and ext-data-control: reading and setting the clipboard without focus.
    Clipboard,
    /// Virtual keyboard and virtual pointer.
    Input,
    /// zwp-input-method (it may grab the keyboard).
    InputMethod,
    /// wlr-foreign-toplevel (list, focus, close windows) and ext-foreign-toplevel-list.
    Windows,
    /// ext-session-lock.
    Lock,
    /// Gamma, output power and output management.
    Display,
    /// wlr-layer-shell: panels, overlays and backgrounds above or below every window.
    Layers,
}

impl Capability {
    pub const ALL: [Capability; 8] = [
        Capability::Capture,
        Capability::Clipboard,
        Capability::Input,
        Capability::InputMethod,
        Capability::Windows,
        Capability::Lock,
        Capability::Display,
        Capability::Layers,
    ];

    /// The config key of its list.
    pub fn key(self) -> &'static str {
        match self {
            Capability::Capture => "ALLOW_CAPTURE",
            Capability::Clipboard => "ALLOW_CLIPBOARD",
            Capability::Input => "ALLOW_INPUT",
            Capability::InputMethod => "ALLOW_INPUT_METHOD",
            Capability::Windows => "ALLOW_WINDOWS",
            Capability::Lock => "ALLOW_LOCK",
            Capability::Display => "ALLOW_DISPLAY",
            Capability::Layers => "ALLOW_LAYERS",
        }
    }

    pub fn from_key(key: &str) -> Option<Capability> {
        Capability::ALL.into_iter().find(|c| c.key() == key)
    }

    /// The list when the config has none (the same as `config/config`): every native app, plus
    /// the usual tools by name so that removing `native` keeps them working. The lock is only
    /// Infynitae's own (M4).
    pub fn default_list(self) -> &'static str {
        match self {
            Capability::Capture => "native grim wf-recorder obs xdg-desktop-portal-wlr",
            Capability::Clipboard => "native wl-copy wl-paste cliphist wl-clip-persist",
            Capability::Input => "native wtype ydotool",
            Capability::InputMethod => "native fcitx5",
            Capability::Windows => "native",
            Capability::Lock => "",
            Capability::Display => "native wlr-randr kanshi wlsunset gammastep",
            Capability::Layers => "native slurp mako swaync fuzzel",
        }
    }

    /// What its globals let a client do, for the journal.
    fn words(self) -> &'static str {
        match self {
            Capability::Capture => "screen and window capture",
            Capability::Clipboard => "clipboard reading without focus",
            Capability::Input => "virtual keyboard and pointer",
            Capability::InputMethod => "input method",
            Capability::Windows => "window list",
            Capability::Lock => "session lock",
            Capability::Display => "display control",
            Capability::Layers => "panels and overlays (layer shell)",
        }
    }

    /// Infynitae's own helpers that always have this capability, by installed name.
    fn helpers(self) -> &'static [&'static str] {
        match self {
            // the portal makes screen shares' streams itself (2026-11-25), from the screens and
            // the windows of the list; infynitae-shot is the built-in screenshot helper.
            Capability::Capture => &[
                "infynitae-record-stream",
                "infynitae-portal",
                "infynitae-shot",
            ],
            Capability::Clipboard => &["xwayland-satellite", "infynitae-shot"],
            Capability::Input => &["infynitae-portal"],
            Capability::InputMethod => &[],
            Capability::Windows => &["infynitae-edge", "infynitae-island", "infynitae-portal"],
            Capability::Lock => &["infynitae-lock"],
            Capability::Display => &[],
            Capability::Layers => &[
                "infynitae-edge",
                "infynitae-island",
                "infynitae-lock",
                "infynitae-wallpaper",
                "infynitae-shot",
            ],
        }
    }
}

/// A file, by device and inode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
}

impl FileId {
    /// The file a path names, following links.
    pub fn of(path: &Path) -> Option<FileId> {
        let m = std::fs::metadata(path).ok()?;
        m.is_file().then(|| FileId {
            dev: m.dev(),
            ino: m.ino(),
        })
    }
}

/// Who a client is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Identity {
    /// Connected through a security-context listener; the metadata is the sandbox's, which the
    /// app inside cannot change.
    Sandboxed {
        engine: Option<String>,
        app_id: Option<String>,
    },
    /// Connected to the ordinary socket: its executable, when it could be read.
    Native {
        exe: Option<FileId>,
        path: Option<PathBuf>,
    },
}

impl Identity {
    /// A native process, by the executable `/proc/<pid>/exe` points to.
    pub fn of_pid(pid: i32) -> Identity {
        let link = PathBuf::from(format!("/proc/{pid}/exe"));
        Identity::Native {
            exe: FileId::of(&link),
            path: std::fs::read_link(&link).ok(),
        }
    }

    /// The program's name as people know it: the sandbox app id, or the executable's file name.
    pub fn app_name(&self) -> String {
        match self {
            Identity::Sandboxed { app_id, .. } => {
                app_id.clone().unwrap_or_else(|| "A sandboxed app".into())
            }
            Identity::Native { path, .. } => path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "An app".into()),
        }
    }

    /// A short name for logs and the consent store: the sandbox app id or the executable's path.
    pub fn describe(&self) -> String {
        match self {
            Identity::Sandboxed { engine, app_id } => format!(
                "{} (sandboxed by {})",
                app_id.as_deref().unwrap_or("unknown app"),
                engine.as_deref().unwrap_or("unknown")
            ),
            Identity::Native { path, .. } => path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "unknown program".into()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Rule {
    native: bool,
    apps: HashSet<String>,
    exes: HashSet<FileId>,
}

/// The lists, resolved to app ids and files; and what they were resolved from, to resolve them again
/// (`resolved_again`).
#[derive(Clone, Debug, PartialEq)]
pub struct Policy {
    rules: Vec<Rule>,
    home: Option<PathBuf>,
    lists: Vec<(Capability, String)>,
}

impl Policy {
    /// The policy from the config's `ALLOW_*` values (a missing key keeps its default), with the
    /// helpers under `home`.
    pub fn from_lists<'a>(
        home: Option<&Path>,
        lists: impl IntoIterator<Item = (Capability, &'a str)>,
    ) -> Policy {
        let lists: Vec<(Capability, String)> =
            lists.into_iter().map(|(c, l)| (c, l.to_string())).collect();
        let mut given: Vec<Option<&str>> = vec![None; Capability::ALL.len()];
        for (cap, list) in &lists {
            given[*cap as usize] = Some(list.as_str());
        }
        let dirs = search_dirs(home);
        let rules = Capability::ALL
            .into_iter()
            .map(|cap| {
                let mut rule = Rule::default();
                for word in given[cap as usize]
                    .unwrap_or(cap.default_list())
                    .split([' ', ',', '\t'])
                    .filter(|w| !w.is_empty())
                {
                    if word == "native" {
                        rule.native = true;
                    } else if word.starts_with('/') {
                        rule.exes.extend(FileId::of(Path::new(word)));
                    } else if word.contains('/') {
                        // a relative path names nothing (`config-check` says so)
                    } else {
                        rule.apps.insert(word.to_string());
                        rule.exes
                            .extend(dirs.iter().filter_map(|d| FileId::of(&d.join(word))));
                    }
                }
                for name in cap.helpers() {
                    rule.exes.extend(
                        helper_paths(home, name)
                            .iter()
                            .filter_map(|p| FileId::of(p)),
                    );
                }
                rule
            })
            .collect();
        Policy {
            rules,
            home: home.map(Path::to_path_buf),
            lists,
        }
    }

    /// Whether the list for `cap` names the program at `path`: one of Infynitae's helpers for it, a
    /// program name given, or its absolute path.
    fn names(&self, path: &Path, cap: Capability) -> bool {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let given = self
            .lists
            .iter()
            .find(|(c, _)| *c == cap)
            .map(|(_, l)| l.as_str())
            .unwrap_or(cap.default_list());
        cap.helpers().contains(&name)
            || given
                .split([' ', ',', '\t'])
                .any(|w| !w.is_empty() && (w == name || Path::new(w) == path))
    }

    /// The same lists resolved again. A program is known by its file, and an update replaces the
    /// files (a new file renamed into place: another inode), so a helper updated while the session
    /// runs is no longer the file this policy knows (owner's PC and the test VM, 2026-11-08: after
    /// a helper rebuild the lock screen was refused the session lock and could not start).
    pub fn resolved_again(&self) -> Policy {
        Policy::from_lists(
            self.home.as_deref(),
            self.lists.iter().map(|(c, l)| (*c, l.as_str())),
        )
    }

    /// Whether `identity` has `cap`.
    pub fn allows(&self, identity: &Identity, cap: Capability) -> bool {
        let rule = &self.rules[cap as usize];
        match identity {
            Identity::Sandboxed { app_id, .. } => {
                app_id.as_ref().is_some_and(|a| rule.apps.contains(a))
            }
            Identity::Native { exe, .. } => {
                rule.native || exe.as_ref().is_some_and(|e| rule.exes.contains(e))
            }
        }
    }
}

impl Default for Policy {
    fn default() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Policy::from_lists(home.as_deref(), [])
    }
}

/// Where a program name is looked up.
fn search_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| {
            std::env::split_paths(&p)
                .filter(|d| d.is_absolute())
                .collect()
        })
        .unwrap_or_default();
    if let Some(home) = home {
        dirs.push(home.join(".local/bin"));
    }
    for d in ["/usr/local/bin", "/usr/bin", "/usr/lib", "/usr/libexec"] {
        dirs.push(PathBuf::from(d));
    }
    dirs
}

/// A helper as installed (`~/.local/bin`) and as built in the [checkout](crate::checkout_dir)
/// (`live`).
fn helper_paths(home: Option<&Path>, name: &str) -> Vec<PathBuf> {
    let Some(home) = home else {
        return Vec::new();
    };
    let dir = match name {
        "infynitae-record-stream" => "record",
        n => n.strip_prefix("infynitae-").unwrap_or(n),
    };
    let mut paths = vec![
        home.join(".local/bin").join(name),
        crate::checkout_dir(home).join("live").join(dir).join(name),
    ];
    if name == "xwayland-satellite" {
        paths.push(PathBuf::from("/usr/bin/xwayland-satellite"));
    }
    paths
}

/// Minimum gap between filesystem re-scans triggered by a refused native app.
const RECHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// The policy, shared by every gate; a config reload replaces it for the clients that bind after.
/// A refusal is written to the journal, once per program and capability.
#[derive(Clone, Default)]
pub struct SharedPolicy(
    Arc<RwLock<Policy>>,
    crate::journal::Journal,
    Arc<std::sync::Mutex<Option<std::time::Instant>>>,
);

impl SharedPolicy {
    pub fn set(&self, policy: Policy) {
        if let Ok(mut p) = self.0.write() {
            *p = policy;
        }
        *crate::lock_unpoisoned(&self.2) = None;
    }

    /// The journal refusals are written to.
    pub fn with_journal(journal: crate::journal::Journal) -> SharedPolicy {
        SharedPolicy(Arc::default(), journal, Arc::default())
    }

    pub fn gate(&self, cap: Capability) -> Gate {
        Gate {
            cap,
            policy: self.clone(),
        }
    }

    /// Whether `client` has `cap` (its identity from its `ClientState`).
    pub fn allows(&self, client: &Client, cap: Capability) -> bool {
        let Some(state) = client.get_data::<ClientState>() else {
            return false;
        };
        // the replay recorder Infynitae started captures through its own socket
        if state.is_recorder() && cap == Capability::Capture {
            return true;
        }
        let Some(identity) = state.identity() else {
            // the compositor's own connection
            return true;
        };
        let allowed = self.allows_identity(identity, cap);
        if !allowed {
            // the client is never told: the global is hidden from it (module docs)
            self.1.refused_once(
                crate::journal::Entry {
                    event: "global-refused",
                    program: identity.describe(),
                    pid: state.pid(),
                    detail: format!("{}: not on {}, hidden from it", cap.words(), cap.key()),
                    outcome: "refused",
                },
                cap.key(),
            );
        }
        allowed
    }

    /// Whether `identity` has `cap`. A native program refused is checked once more against the
    /// files as they are now (`Policy::resolved_again`): one updated since it was resolved is known
    /// again, and the policy keeps the new resolution. Anything else refused stays refused.
    pub fn allows_identity(&self, identity: &Identity, cap: Capability) -> bool {
        let Ok(current) = self.0.read().map(|p| p.clone()) else {
            return false;
        };
        if current.allows(identity, cap) {
            return true;
        }
        // only a program the lists name (a helper, a program or a path given): another refused app
        // costs nothing more
        let Identity::Native {
            path: Some(path), ..
        } = identity
        else {
            return false;
        };
        if !current.names(path, cap) {
            return false;
        }
        let now = std::time::Instant::now();
        {
            let mut last = crate::lock_unpoisoned(&self.2);
            if last.is_some_and(|t| now.duration_since(t) < RECHECK_INTERVAL) {
                return false;
            }
            *last = Some(now);
        }
        let fresh = current.resolved_again();
        if fresh == current {
            return false;
        }
        let allowed = fresh.allows(identity, cap);
        self.set(fresh);
        allowed
    }

    /// The globals that only native, unsandboxed clients may see: security-context-v1 itself.
    pub fn unsandboxed(client: &Client) -> bool {
        client
            .get_data::<ClientState>()
            .is_some_and(|s| !matches!(s.identity(), Some(Identity::Sandboxed { .. })))
    }
}

/// A privileged global's data: its capability and the policy that decides it (`can_view`).
#[derive(Clone)]
pub struct Gate {
    cap: Capability,
    policy: SharedPolicy,
}

impl Gate {
    pub fn allows(&self, client: &Client) -> bool {
        self.policy.allows(client, self.cap)
    }

    /// A filter for Smithay's `new::<_, F>` constructors.
    pub fn filter(self) -> impl Fn(&Client) -> bool + Send + Sync + 'static {
        move |c| self.allows(c)
    }
}

impl smithay::wayland::security_context::SecurityContextHandler for crate::WaylandState {
    /// A sandbox made a listener for its app: the session loop serves it, and every client that
    /// connects through it is sandboxed with this context's metadata (`Session::dispatch`).
    fn context_created(
        &mut self,
        source: smithay::wayland::security_context::SecurityContextListenerSource,
        context: smithay::wayland::security_context::SecurityContext,
    ) {
        self.security_listeners.push((source, context));
    }
}
smithay::delegate_security_context!(crate::WaylandState);

/// The identity of a client that connected through a sandbox's listener.
pub fn sandboxed(context: &smithay::wayland::security_context::SecurityContext) -> Identity {
    Identity::Sandboxed {
        engine: context.sandbox_engine.clone(),
        app_id: context.app_id.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> Identity {
        Identity::of_pid(std::process::id() as i32)
    }

    fn sandboxed(app: &str) -> Identity {
        Identity::Sandboxed {
            engine: Some("flatpak".into()),
            app_id: Some(app.into()),
        }
    }

    #[test]
    fn a_sandboxed_app_needs_its_app_id_on_the_list() {
        let p = Policy::from_lists(None, [(Capability::Capture, "native org.obs.Studio")]);
        assert!(p.allows(&sandboxed("org.obs.Studio"), Capability::Capture));
        assert!(!p.allows(&sandboxed("org.other.App"), Capability::Capture));
        // the defaults name no sandboxed app
        for cap in Capability::ALL {
            if cap != Capability::Capture {
                assert!(!p.allows(&sandboxed("org.obs.Studio"), cap), "{cap:?}");
            }
        }
        let anon = Identity::Sandboxed {
            engine: None,
            app_id: None,
        };
        assert!(!p.allows(&anon, Capability::Capture));
    }

    #[test]
    fn a_native_app_is_known_by_its_file_not_its_name() {
        let exe = std::fs::read_link("/proc/self/exe").unwrap();
        let path = exe.to_str().unwrap();
        let p = Policy::from_lists(None, [(Capability::Capture, path)]);
        assert!(p.allows(&me(), Capability::Capture));
        // the same name with another file is someone else
        let other = Identity::Native {
            exe: FileId::of(Path::new("/bin/sh")),
            path: Some(exe.clone()),
        };
        assert!(!p.allows(&other, Capability::Capture));
        // the default lock list has no native app
        assert!(!p.allows(&me(), Capability::Lock));
        // `native` allows every native app
        assert!(p.allows(&me(), Capability::Clipboard));
        let tight = Policy::from_lists(None, [(Capability::Clipboard, "wl-copy")]);
        assert!(!tight.allows(&me(), Capability::Clipboard));
    }

    /// The edge draws panels and lists windows under the name everything starts it by
    /// (`infynitae-edge`, a link to `infynitae-edge-apps`). The two older edges' names were deleted
    /// with them: a copy still installed gains no rights by its name.
    #[test]
    fn the_edge_is_one_of_the_helpers() {
        let p = Policy::from_lists(None, [(Capability::Layers, ""), (Capability::Windows, "")]);
        let path = Path::new("/home/someone/.local/bin/infynitae-edge");
        assert!(p.names(path, Capability::Layers), "layers");
        assert!(p.names(path, Capability::Windows), "windows");
        assert!(!p.names(path, Capability::Lock), "lock");
        for name in [
            "infynitae-edge-rs",
            "infynitae-edge-c",
            "infynitae-edge-rs2",
        ] {
            let path = Path::new("/home/someone/.local/bin").join(name);
            assert!(!p.names(&path, Capability::Layers), "{name} layers");
            assert!(!p.names(&path, Capability::Windows), "{name} windows");
        }
    }

    /// The portal shares a screen or a window itself (`live/portal/screencast.c`): it captures
    /// and lists the windows even when `native` is taken out of both lists.
    #[test]
    fn the_portal_may_share_screens_and_windows() {
        let p = Policy::from_lists(None, [(Capability::Capture, ""), (Capability::Windows, "")]);
        let path = Path::new("/home/someone/.local/bin/infynitae-portal");
        assert!(p.names(path, Capability::Capture), "capture");
        assert!(p.names(path, Capability::Windows), "windows");
        assert!(!p.names(path, Capability::Lock), "lock");
    }

    /// The built-in screenshot helper (`live/shot-rs`, installed as `infynitae-shot`) captures
    /// outputs, draws its region overlay on layer-shell, and copies to the clipboard even when
    /// `native` is removed from those capability lists.
    #[test]
    fn the_screenshot_helper_keeps_its_rights_without_native() {
        let p = Policy::from_lists(
            None,
            [
                (Capability::Capture, ""),
                (Capability::Layers, ""),
                (Capability::Clipboard, ""),
            ],
        );
        let path = Path::new("/home/someone/.local/bin/infynitae-shot");
        assert!(p.names(path, Capability::Capture), "capture");
        assert!(p.names(path, Capability::Layers), "layers");
        assert!(p.names(path, Capability::Clipboard), "clipboard");
        assert!(!p.names(path, Capability::Lock), "lock");
    }

    /// An update writes each helper anew and renames it into place (`live/build-helpers.sh`): the
    /// file the policy knew is gone. The lock screen as updated must still be allowed the lock, and
    /// a program that is not a helper must still be refused.
    #[test]
    fn a_helper_replaced_by_an_update_is_still_known() {
        let home = std::env::temp_dir().join(format!("infynitae-trust-{}", std::process::id()));
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let lock = bin.join("infynitae-lock");
        std::fs::write(&lock, b"old").unwrap();
        let shared = SharedPolicy::default();
        shared.set(Policy::from_lists(Some(&home), []));
        let old = Identity::Native {
            exe: FileId::of(&lock),
            path: Some(lock.clone()),
        };
        assert!(shared.allows_identity(&old, Capability::Lock));
        // the update: a new file, renamed over the old one
        let new_file = bin.join("infynitae-lock.new");
        std::fs::write(&new_file, b"new").unwrap();
        std::fs::rename(&new_file, &lock).unwrap();
        let new = Identity::Native {
            exe: FileId::of(&lock),
            path: Some(lock.clone()),
        };
        assert_ne!(old, new, "the rename gave the file another inode");
        let stale = shared.0.read().unwrap().clone();
        assert!(
            !stale.allows(&new, Capability::Lock),
            "the policy as it was refuses it (the bug)"
        );
        assert!(
            shared.allows_identity(&new, Capability::Lock),
            "resolved again, it is allowed"
        );
        // a program that is no helper is still refused, also when named like one
        let stranger = Identity::Native {
            exe: FileId::of(Path::new("/bin/sh")),
            path: Some("/bin/sh".into()),
        };
        assert!(!shared.allows_identity(&stranger, Capability::Lock));
        let impostor = Identity::Native {
            exe: FileId::of(Path::new("/bin/sh")),
            path: Some(lock.clone()),
        };
        assert!(!shared.allows_identity(&impostor, Capability::Lock));
        std::fs::remove_dir_all(&home).ok();
    }

    #[test]
    fn refused_recheck_is_throttled_within_interval() {
        let home =
            std::env::temp_dir().join(format!("infynitae-trust-throttle-{}", std::process::id()));
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let lock = bin.join("infynitae-lock");
        std::fs::write(&lock, b"old").unwrap();

        let shared = SharedPolicy::default();
        shared.set(Policy::from_lists(Some(&home), []));

        // First refusal triggers a re-scan and records the timestamp.
        let impostor = Identity::Native {
            exe: FileId::of(Path::new("/bin/sh")),
            path: Some(lock.clone()),
        };
        assert!(!shared.allows_identity(&impostor, Capability::Lock));

        // Immediately replacing the helper on disk is NOT re-scanned while inside RECHECK_INTERVAL.
        let new_file = bin.join("infynitae-lock.new");
        std::fs::write(&new_file, b"new").unwrap();
        std::fs::rename(&new_file, &lock).unwrap();
        let updated = Identity::Native {
            exe: FileId::of(&lock),
            path: Some(lock.clone()),
        };
        assert!(
            !shared.allows_identity(&updated, Capability::Lock),
            "throttled within RECHECK_INTERVAL"
        );

        // Once the throttle window elapses, re-resolution runs and allows the updated binary.
        *crate::lock_unpoisoned(&shared.2) = Some(
            std::time::Instant::now() - RECHECK_INTERVAL - std::time::Duration::from_millis(10),
        );
        assert!(
            shared.allows_identity(&updated, Capability::Lock),
            "re-resolved after RECHECK_INTERVAL"
        );
        std::fs::remove_dir_all(&home).ok();
    }
}
