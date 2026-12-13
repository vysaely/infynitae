//! Pure Wayland drag-and-drop helpers: drop-target resolution, hover spring-load
//! timing, copy-vs-move decision by filesystem device, and no-op drop detection.
//! Carries no Wayland or Cairo types so every rule is unit-tested without a display.

use crate::manager::state::{ManagerPlaceTarget, ManagerState, PaneId, PaneLocation};
use crate::manager::ui::{ManagerHit, ManagerLayoutHits};
use crate::ui::Rect;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Delay before hovering a folder during drag-and-drop opens it.
pub const SPRING_LOAD_DELAY: Duration = Duration::from_millis(700);

/// Resolved destination folder and on-screen highlight rectangle for a drag hover.
#[derive(Clone, Debug, PartialEq)]
pub struct DropTarget {
    pub dest: PathBuf,
    pub rect: Rect,
}

/// Resolve the drop target under `(x, y)` from the latest rendered hit targets.
///
/// Checks `hits.targets` in reverse paint order:
/// - `FileRow` targeting a directory (outside Trash) -> that directory and row rect
/// - `FileRow` targeting a non-directory inside a directory pane -> pane directory and list rect
/// - `Place` targeting a folder or mounted drive -> that directory and place rect
/// - `Breadcrumb` with a non-empty path -> that directory and breadcrumb rect
/// - `PaneBackground` for a directory pane -> that directory and pane rect
///
/// Falls back to `left_list_rect` / `right_list_rect` when hovering inside a
/// directory pane without a matching hit entry.
pub fn resolve_drop_target(
    x: f64,
    y: f64,
    state: &ManagerState,
    hits: &ManagerLayoutHits,
) -> Option<DropTarget> {
    let tab = state.current_tab();
    for target in hits.targets.iter().rev() {
        if !target.rect.contains(x, y) {
            continue;
        }
        match &target.action {
            ManagerHit::ModalBackdrop
            | ManagerHit::PropertiesClose
            | ManagerHit::ContextBackdrop
            | ManagerHit::ContextMenuBg
            | ManagerHit::ContextItem(_, _) => return None,
            ManagerHit::FileRow(pane_id, vi) => {
                if let Some(pane) = tab.pane(*pane_id) {
                    if !pane.in_trash() {
                        if let Some(entry) = pane.visible_entry(*vi) {
                            if entry.is_dir {
                                return Some(DropTarget {
                                    dest: entry.path.clone(),
                                    rect: target.rect,
                                });
                            }
                        }
                    }
                    if let PaneLocation::Dir(ref dir) = pane.location {
                        let rect = match pane_id {
                            PaneId::Left => hits.left_list_rect,
                            PaneId::Right => hits.right_list_rect,
                        }
                        .unwrap_or(target.rect);
                        return Some(DropTarget {
                            dest: dir.clone(),
                            rect,
                        });
                    }
                }
                return None;
            }
            ManagerHit::Place(place_target) => {
                let dest = match place_target {
                    ManagerPlaceTarget::Folder(idx) => {
                        state.places.folders.get(*idx).map(|f| f.path.clone())
                    }
                    ManagerPlaceTarget::Drive(idx) => state
                        .places
                        .drives
                        .get(*idx)
                        .filter(|d| d.mounted)
                        .map(|d| d.mount_point.clone()),
                    ManagerPlaceTarget::Recent | ManagerPlaceTarget::Trash => None,
                };
                if let Some(dest) = dest {
                    return Some(DropTarget {
                        dest,
                        rect: target.rect,
                    });
                }
                return None;
            }
            ManagerHit::Breadcrumb(_, path) => {
                if !path.as_os_str().is_empty() {
                    return Some(DropTarget {
                        dest: path.clone(),
                        rect: target.rect,
                    });
                }
                return None;
            }
            ManagerHit::PaneBackground(pane_id) => {
                if let Some(pane) = tab.pane(*pane_id) {
                    if let PaneLocation::Dir(ref dir) = pane.location {
                        return Some(DropTarget {
                            dest: dir.clone(),
                            rect: target.rect,
                        });
                    }
                }
                return None;
            }
            _ => {}
        }
    }

    if let Some(rect) = hits.left_list_rect {
        if rect.contains(x, y) {
            if let PaneLocation::Dir(ref dir) = tab.left.location {
                return Some(DropTarget {
                    dest: dir.clone(),
                    rect,
                });
            }
        }
    }
    if let Some(rect) = hits.right_list_rect {
        if rect.contains(x, y) {
            if let Some(ref pane) = tab.right {
                if let PaneLocation::Dir(ref dir) = pane.location {
                    return Some(DropTarget {
                        dest: dir.clone(),
                        rect,
                    });
                }
            }
        }
    }

    None
}

/// Decide whether a drop should copy (`true`) or move (`false`).
///
/// Holding Ctrl always copies. Otherwise compares `st_dev` of the first source
/// (or its parent if the source cannot be stat'd) against `dest`: same
/// filesystem moves (`false`), different filesystem copies (`true`).
pub fn default_drop_is_copy(sources: &[PathBuf], dest: &Path, ctrl_held: bool) -> bool {
    if ctrl_held {
        return true;
    }
    let Some(first) = sources.first() else {
        return true;
    };
    let src_dev = std::fs::symlink_metadata(first)
        .or_else(|_| {
            first
                .parent()
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no parent"))
                .and_then(std::fs::metadata)
        })
        .ok()
        .map(|m| m.dev());
    let dst_dev = std::fs::metadata(dest).ok().map(|m| m.dev());
    match (src_dev, dst_dev) {
        (Some(s), Some(d)) => s != d,
        _ => true,
    }
}

/// Return `true` when dropping `sources` onto `dest` would do nothing:
/// `sources` is empty, or every source is already inside `dest` (or equals `dest`).
pub fn is_noop_drop(sources: &[PathBuf], dest: &Path) -> bool {
    if sources.is_empty() {
        return true;
    }
    sources
        .iter()
        .all(|src| src.as_path() == dest || src.parent() == Some(dest))
}

/// Resolve a spring-load navigation target under `(x, y)` from the latest rendered
/// hit targets.
///
/// Only navigable directories different from the active pane's current directory
/// arm spring-load:
/// - `FileRow` targeting a directory (outside Trash)
/// - `Place` targeting a folder or mounted drive
/// - `Breadcrumb` with a non-empty path
///
/// Hovering over `PaneBackground`, a non-directory `FileRow`, an already-open
/// directory, or anything else returns `None`.
pub fn resolve_spring_load_target(
    x: f64,
    y: f64,
    state: &ManagerState,
    hits: &ManagerLayoutHits,
) -> Option<PathBuf> {
    let tab = state.current_tab();
    let active_dir = match &state.active_pane().location {
        PaneLocation::Dir(dir) => Some(dir.as_path()),
        _ => None,
    };

    for target in hits.targets.iter().rev() {
        if !target.rect.contains(x, y) {
            continue;
        }
        match &target.action {
            ManagerHit::ModalBackdrop
            | ManagerHit::PropertiesClose
            | ManagerHit::ContextBackdrop
            | ManagerHit::ContextMenuBg
            | ManagerHit::ContextItem(_, _)
            | ManagerHit::PaneBackground(_) => return None,
            ManagerHit::FileRow(pane_id, vi) => {
                if let Some(pane) = tab.pane(*pane_id) {
                    if !pane.in_trash() {
                        if let Some(entry) = pane.visible_entry(*vi) {
                            if entry.is_dir && active_dir != Some(entry.path.as_path()) {
                                return Some(entry.path.clone());
                            }
                        }
                    }
                }
                return None;
            }
            ManagerHit::Place(place_target) => {
                let dest = match place_target {
                    ManagerPlaceTarget::Folder(idx) => {
                        state.places.folders.get(*idx).map(|f| f.path.clone())
                    }
                    ManagerPlaceTarget::Drive(idx) => state
                        .places
                        .drives
                        .get(*idx)
                        .filter(|d| d.mounted)
                        .map(|d| d.mount_point.clone()),
                    ManagerPlaceTarget::Recent | ManagerPlaceTarget::Trash => None,
                };
                return dest.filter(|d| active_dir != Some(d.as_path()));
            }
            ManagerHit::Breadcrumb(_, path) => {
                if !path.as_os_str().is_empty() && active_dir != Some(path.as_path()) {
                    return Some(path.clone());
                }
                return None;
            }
            _ => {}
        }
    }

    None
}

/// Tracks hover dwell time over a spring-loadable folder during drag-and-drop.
///
/// Once armed on a directory, it becomes ready after [`SPRING_LOAD_DELAY`].
/// Calling [`Self::take_ready`] returns the destination once and marks the
/// current hover as triggered so it does not re-fire in a loop while the pointer
/// remains on the same target.
#[derive(Clone, Debug, Default)]
pub struct SpringLoadTracker {
    target: Option<PathBuf>,
    since: Option<Instant>,
    triggered: bool,
}

impl SpringLoadTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Update the hovered spring-load target at `now`.
    ///
    /// Resets the timer if the target changed or became `None`. Returns `true`
    /// if already armed on `dest` (not yet taken) and at least
    /// [`SPRING_LOAD_DELAY`] has elapsed.
    pub fn update(&mut self, dest: Option<&Path>, now: Instant) -> bool {
        let Some(path) = dest else {
            self.reset();
            return false;
        };

        if self.target.as_deref() == Some(path) {
            if self.triggered {
                return false;
            }
            return self
                .since
                .is_some_and(|since| now.saturating_duration_since(since) >= SPRING_LOAD_DELAY);
        }

        self.target = Some(path.to_path_buf());
        self.since = Some(now);
        self.triggered = false;
        false
    }

    /// If armed and at least [`SPRING_LOAD_DELAY`] has elapsed by `now`, mark
    /// this hover triggered (so it does not re-fire) and return the destination.
    pub fn take_ready(&mut self, now: Instant) -> Option<PathBuf> {
        if self.triggered {
            return None;
        }
        let (Some(target), Some(since)) = (&self.target, self.since) else {
            return None;
        };
        if now.saturating_duration_since(since) >= SPRING_LOAD_DELAY {
            self.triggered = true;
            self.since = None;
            return Some(target.clone());
        }
        None
    }

    /// Time remaining until an armed target becomes ready, or `None` if idle or
    /// already triggered. Used to cap the event-loop poll timeout so spring-load
    /// fires even when the pointer stops moving.
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        if self.triggered || self.target.is_none() {
            return None;
        }
        let since = self.since?;
        let elapsed = now.saturating_duration_since(since);
        Some(SPRING_LOAD_DELAY.saturating_sub(elapsed))
    }

    /// Clear any armed or triggered spring-load state (on drag leave, drop, or cancel).
    pub fn reset(&mut self) {
        self.target = None;
        self.since = None;
        self.triggered = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_list::FileEntry;
    use crate::manager::ui::ManagerHitTarget;
    use crate::mime::MimeDb;
    use crate::places::{DrivePlace, FolderPlace, Places};
    use crate::ui::CursorKind;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_entry(path: PathBuf, is_dir: bool) -> FileEntry {
        let name = path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        let display_name = name.to_string_lossy().into_owned();
        FileEntry {
            name,
            display_name,
            path,
            subtitle: None,
            is_dir,
            is_symlink: false,
            size: 0,
            modified_secs: None,
            is_hidden: false,
            mime: String::new(),
        }
    }

    fn make_state(dir: PathBuf, places: Places) -> ManagerState {
        let (state, _) =
            ManagerState::new(dir, places, Arc::new(MimeDb::default()), None, vec![], None);
        state
    }

    fn make_state_with_entries(dir: PathBuf, entries: Vec<FileEntry>) -> ManagerState {
        let mut state = make_state(dir.clone(), Places::default());
        let pane = &mut state.tabs[0].left;
        pane.location = PaneLocation::Dir(dir.clone());
        pane.current_dir = dir;
        pane.raw_entries = entries;
        pane.rebuild_visible();
        state
    }

    fn push_hit(hits: &mut ManagerLayoutHits, rect: Rect, action: ManagerHit) {
        hits.targets.push(ManagerHitTarget {
            rect,
            action,
            cursor: CursorKind::Default,
        });
    }

    #[test]
    fn resolve_file_row_dir_and_regular_file_fallback() {
        let base = PathBuf::from("/tmp/dnd-test");
        let sub = base.join("folder");
        let file = base.join("note.txt");
        let state = make_state_with_entries(
            base.clone(),
            vec![make_entry(sub.clone(), true), make_entry(file, false)],
        );

        let list_r = Rect::new(200.0, 100.0, 600.0, 400.0);
        let dir_row = Rect::new(200.0, 104.0, 600.0, 34.0);
        let file_row = Rect::new(200.0, 138.0, 600.0, 34.0);

        let mut hits = ManagerLayoutHits {
            left_list_rect: Some(list_r),
            ..ManagerLayoutHits::default()
        };
        push_hit(&mut hits, list_r, ManagerHit::PaneBackground(PaneId::Left));
        push_hit(&mut hits, dir_row, ManagerHit::FileRow(PaneId::Left, 0));
        push_hit(&mut hits, file_row, ManagerHit::FileRow(PaneId::Left, 1));

        // Hovering directory row resolves to that subdirectory and its row rect.
        assert_eq!(
            resolve_drop_target(250.0, 120.0, &state, &hits),
            Some(DropTarget {
                dest: sub,
                rect: dir_row,
            })
        );

        // Hovering regular file row falls back to pane directory and list rect.
        assert_eq!(
            resolve_drop_target(250.0, 150.0, &state, &hits),
            Some(DropTarget {
                dest: base.clone(),
                rect: list_r,
            })
        );

        // Hovering empty pane background resolves to pane directory and list rect.
        assert_eq!(
            resolve_drop_target(250.0, 300.0, &state, &hits),
            Some(DropTarget {
                dest: base,
                rect: list_r,
            })
        );
    }

    #[test]
    fn resolve_places_and_breadcrumbs() {
        let base = PathBuf::from("/tmp/dnd-base");
        let docs = PathBuf::from("/home/u/Documents");
        let drive_mnt = PathBuf::from("/mnt/II");
        let unmounted = PathBuf::from("/mnt/usb");

        let places = Places {
            folders: vec![FolderPlace {
                name: "Documents".to_string(),
                path: docs.clone(),
                is_home: false,
                is_bookmark: false,
            }],
            drives: vec![
                DrivePlace {
                    name: "II".to_string(),
                    mount_point: drive_mnt.clone(),
                    device: "/dev/sdb1".to_string(),
                    removable: false,
                    mounted: true,
                    total_bytes: 100,
                    available_bytes: 100,
                },
                DrivePlace {
                    name: "USB".to_string(),
                    mount_point: unmounted,
                    device: "/dev/sdc1".to_string(),
                    removable: true,
                    mounted: false,
                    total_bytes: 100,
                    available_bytes: 100,
                },
            ],
        };
        let state = make_state(base, places);

        let folder_r = Rect::new(8.0, 100.0, 160.0, 28.0);
        let drive_r = Rect::new(8.0, 140.0, 160.0, 28.0);
        let unmounted_r = Rect::new(8.0, 180.0, 160.0, 28.0);
        let trash_r = Rect::new(8.0, 220.0, 160.0, 28.0);
        let crumb_r = Rect::new(220.0, 50.0, 80.0, 24.0);
        let empty_crumb_r = Rect::new(310.0, 50.0, 80.0, 24.0);

        let mut hits = ManagerLayoutHits::default();
        push_hit(
            &mut hits,
            folder_r,
            ManagerHit::Place(ManagerPlaceTarget::Folder(0)),
        );
        push_hit(
            &mut hits,
            drive_r,
            ManagerHit::Place(ManagerPlaceTarget::Drive(0)),
        );
        push_hit(
            &mut hits,
            unmounted_r,
            ManagerHit::Place(ManagerPlaceTarget::Drive(1)),
        );
        push_hit(
            &mut hits,
            trash_r,
            ManagerHit::Place(ManagerPlaceTarget::Trash),
        );
        push_hit(
            &mut hits,
            crumb_r,
            ManagerHit::Breadcrumb(PaneId::Left, PathBuf::from("/tmp")),
        );
        push_hit(
            &mut hits,
            empty_crumb_r,
            ManagerHit::Breadcrumb(PaneId::Left, PathBuf::new()),
        );

        assert_eq!(
            resolve_drop_target(20.0, 110.0, &state, &hits),
            Some(DropTarget {
                dest: docs,
                rect: folder_r,
            })
        );
        assert_eq!(
            resolve_drop_target(20.0, 150.0, &state, &hits),
            Some(DropTarget {
                dest: drive_mnt,
                rect: drive_r,
            })
        );
        assert_eq!(resolve_drop_target(20.0, 190.0, &state, &hits), None);
        assert_eq!(resolve_drop_target(20.0, 230.0, &state, &hits), None);
        assert_eq!(
            resolve_drop_target(240.0, 60.0, &state, &hits),
            Some(DropTarget {
                dest: PathBuf::from("/tmp"),
                rect: crumb_r,
            })
        );
        assert_eq!(resolve_drop_target(330.0, 60.0, &state, &hits), None);
    }

    #[test]
    fn resolve_returns_none_in_trash_and_recent() {
        let mut state = make_state(PathBuf::from("/tmp"), Places::default());
        state.tabs[0].left.location = PaneLocation::Trash;
        state.tabs[0].left.raw_entries = vec![make_entry(PathBuf::from("/tmp/trashed-dir"), true)];
        state.tabs[0].left.rebuild_visible();

        let list_r = Rect::new(200.0, 100.0, 600.0, 400.0);
        let row_r = Rect::new(200.0, 104.0, 600.0, 34.0);
        let mut hits = ManagerLayoutHits {
            left_list_rect: Some(list_r),
            ..ManagerLayoutHits::default()
        };
        push_hit(&mut hits, list_r, ManagerHit::PaneBackground(PaneId::Left));
        push_hit(&mut hits, row_r, ManagerHit::FileRow(PaneId::Left, 0));

        assert_eq!(resolve_drop_target(250.0, 120.0, &state, &hits), None);
        assert_eq!(resolve_drop_target(250.0, 300.0, &state, &hits), None);

        state.tabs[0].left.location = PaneLocation::Recent;
        state.tabs[0].left.raw_entries.clear();
        state.tabs[0].left.rebuild_visible();
        assert_eq!(resolve_drop_target(250.0, 300.0, &state, &hits), None);
    }

    #[test]
    fn default_drop_is_copy_respects_ctrl_and_same_fs() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("infynitae-dnd-test-{}-{stamp}", std::process::id()));
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let file = src_dir.join("a.txt");
        std::fs::write(&file, b"hi").unwrap();

        // Same filesystem without Ctrl -> Move (false).
        assert!(!default_drop_is_copy(
            std::slice::from_ref(&file),
            &dst_dir,
            false
        ));
        // Same filesystem with Ctrl -> Copy (true).
        assert!(default_drop_is_copy(
            std::slice::from_ref(&file),
            &dst_dir,
            true
        ));
        // Missing source falls back to parent directory on same filesystem -> Move (false).
        assert!(!default_drop_is_copy(
            &[src_dir.join("missing.txt")],
            &dst_dir,
            false
        ));
        // Empty sources -> Copy (true).
        assert!(default_drop_is_copy(&[], &dst_dir, false));

        // If /proc is on a different st_dev than temp_dir (always true on Linux),
        // cross-filesystem without Ctrl -> Copy (true).
        if let (Ok(m_src), Ok(m_proc)) = (std::fs::metadata(&file), std::fs::metadata("/proc")) {
            if m_src.dev() != m_proc.dev() {
                assert!(default_drop_is_copy(&[file], Path::new("/proc"), false));
            }
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn is_noop_drop_cases() {
        let dir = PathBuf::from("/tmp/work");
        assert!(is_noop_drop(&[], &dir));
        assert!(is_noop_drop(&[dir.join("a.txt")], &dir));
        assert!(is_noop_drop(&[dir.join("a.txt"), dir.join("b.txt")], &dir));
        assert!(is_noop_drop(std::slice::from_ref(&dir), &dir));
        assert!(!is_noop_drop(&[PathBuf::from("/tmp/other/a.txt")], &dir));
        assert!(!is_noop_drop(
            &[dir.join("a.txt"), PathBuf::from("/tmp/other/b.txt")],
            &dir
        ));
    }

    #[test]
    fn spring_load_arm_wait_fire_once_and_no_refire() {
        let mut tracker = SpringLoadTracker::new();
        let t0 = Instant::now();
        let folder = PathBuf::from("/tmp/folder");

        assert_eq!(tracker.remaining(t0), None);
        assert_eq!(tracker.take_ready(t0), None);

        // Arming starts the 700 ms countdown.
        assert!(!tracker.update(Some(&folder), t0));
        assert_eq!(tracker.remaining(t0), Some(SPRING_LOAD_DELAY));
        assert_eq!(tracker.take_ready(t0), None);

        // Staying under 700 ms stays armed and shrinks remaining time.
        let t_mid = t0 + Duration::from_millis(450);
        assert!(!tracker.update(Some(&folder), t_mid));
        assert_eq!(tracker.remaining(t_mid), Some(Duration::from_millis(250)));
        assert_eq!(tracker.take_ready(t_mid), None);

        // At 700 ms: ready to fire, remaining is zero.
        let t_ready = t0 + SPRING_LOAD_DELAY;
        assert!(tracker.update(Some(&folder), t_ready));
        assert_eq!(tracker.remaining(t_ready), Some(Duration::ZERO));
        assert_eq!(tracker.take_ready(t_ready), Some(folder.clone()));

        // Does not re-fire on the same target after taking.
        assert_eq!(tracker.remaining(t_ready), None);
        assert_eq!(tracker.take_ready(t_ready), None);
        let t_later = t_ready + Duration::from_secs(2);
        assert!(!tracker.update(Some(&folder), t_later));
        assert_eq!(tracker.take_ready(t_later), None);
        assert_eq!(tracker.remaining(t_later), None);
    }

    #[test]
    fn spring_load_resets_on_target_change_none_and_reset() {
        let mut tracker = SpringLoadTracker::new();
        let t0 = Instant::now();
        let a = PathBuf::from("/tmp/a");
        let b = PathBuf::from("/tmp/b");

        // Arm on `a`, then switch to `b` at 600 ms -> timer restarts from 600 ms.
        assert!(!tracker.update(Some(&a), t0));
        let t1 = t0 + Duration::from_millis(600);
        assert!(!tracker.update(Some(&b), t1));
        assert_eq!(tracker.remaining(t1), Some(SPRING_LOAD_DELAY));
        assert_eq!(tracker.take_ready(t0 + Duration::from_millis(900)), None);
        assert_eq!(tracker.take_ready(t1 + SPRING_LOAD_DELAY), Some(b.clone()));

        // Hovering `None` disarms so returning to `b` can arm fresh.
        let t2 = t1 + Duration::from_secs(1);
        assert!(!tracker.update(None, t2));
        assert_eq!(tracker.remaining(t2), None);
        assert!(!tracker.update(Some(&b), t2));
        assert_eq!(tracker.remaining(t2), Some(SPRING_LOAD_DELAY));

        // Explicit reset clears an armed tracker completely.
        tracker.reset();
        assert_eq!(tracker.remaining(t2), None);
        assert_eq!(tracker.take_ready(t2 + SPRING_LOAD_DELAY), None);
    }

    #[test]
    fn resolve_spring_load_target_filters_by_kind_and_active_dir() {
        let base = PathBuf::from("/tmp/spring-base");
        let sub = base.join("sub");
        let file = base.join("readme.txt");
        let docs = PathBuf::from("/home/u/Documents");
        let drive_mnt = PathBuf::from("/mnt/II");

        let places = Places {
            folders: vec![
                FolderPlace {
                    name: "Current".to_string(),
                    path: base.clone(),
                    is_home: false,
                    is_bookmark: false,
                },
                FolderPlace {
                    name: "Documents".to_string(),
                    path: docs.clone(),
                    is_home: false,
                    is_bookmark: false,
                },
            ],
            drives: vec![DrivePlace {
                name: "II".to_string(),
                mount_point: drive_mnt.clone(),
                device: "/dev/sdb1".to_string(),
                removable: false,
                mounted: true,
                total_bytes: 100,
                available_bytes: 100,
            }],
        };

        let mut state = make_state(base.clone(), places);
        state.tabs[0].left.location = PaneLocation::Dir(base.clone());
        state.tabs[0].left.current_dir = base.clone();
        state.tabs[0].left.raw_entries =
            vec![make_entry(sub.clone(), true), make_entry(file, false)];
        state.tabs[0].left.rebuild_visible();

        let list_r = Rect::new(200.0, 100.0, 600.0, 400.0);
        let dir_row = Rect::new(200.0, 104.0, 600.0, 34.0);
        let file_row = Rect::new(200.0, 138.0, 600.0, 34.0);
        let cur_place_r = Rect::new(8.0, 100.0, 160.0, 28.0);
        let docs_place_r = Rect::new(8.0, 140.0, 160.0, 28.0);
        let drive_place_r = Rect::new(8.0, 180.0, 160.0, 28.0);
        let cur_crumb_r = Rect::new(220.0, 50.0, 80.0, 24.0);
        let parent_crumb_r = Rect::new(310.0, 50.0, 80.0, 24.0);

        let mut hits = ManagerLayoutHits {
            left_list_rect: Some(list_r),
            ..ManagerLayoutHits::default()
        };
        push_hit(&mut hits, list_r, ManagerHit::PaneBackground(PaneId::Left));
        push_hit(&mut hits, dir_row, ManagerHit::FileRow(PaneId::Left, 0));
        push_hit(&mut hits, file_row, ManagerHit::FileRow(PaneId::Left, 1));
        push_hit(
            &mut hits,
            cur_place_r,
            ManagerHit::Place(ManagerPlaceTarget::Folder(0)),
        );
        push_hit(
            &mut hits,
            docs_place_r,
            ManagerHit::Place(ManagerPlaceTarget::Folder(1)),
        );
        push_hit(
            &mut hits,
            drive_place_r,
            ManagerHit::Place(ManagerPlaceTarget::Drive(0)),
        );
        push_hit(
            &mut hits,
            cur_crumb_r,
            ManagerHit::Breadcrumb(PaneId::Left, base),
        );
        push_hit(
            &mut hits,
            parent_crumb_r,
            ManagerHit::Breadcrumb(PaneId::Left, PathBuf::from("/tmp")),
        );

        // Directory row arms spring-load; regular file row and background do not.
        assert_eq!(
            resolve_spring_load_target(250.0, 120.0, &state, &hits),
            Some(sub)
        );
        assert_eq!(
            resolve_spring_load_target(250.0, 150.0, &state, &hits),
            None
        );
        assert_eq!(
            resolve_spring_load_target(250.0, 300.0, &state, &hits),
            None
        );

        // Place matching current dir does not arm; different folder and mounted drive do.
        assert_eq!(resolve_spring_load_target(20.0, 110.0, &state, &hits), None);
        assert_eq!(
            resolve_spring_load_target(20.0, 150.0, &state, &hits),
            Some(docs)
        );
        assert_eq!(
            resolve_spring_load_target(20.0, 190.0, &state, &hits),
            Some(drive_mnt)
        );

        // Breadcrumb matching current dir does not arm; parent breadcrumb does.
        assert_eq!(resolve_spring_load_target(240.0, 60.0, &state, &hits), None);
        assert_eq!(
            resolve_spring_load_target(330.0, 60.0, &state, &hits),
            Some(PathBuf::from("/tmp"))
        );
    }
}
