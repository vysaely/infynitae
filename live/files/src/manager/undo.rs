//! Bounded 50-entry in-memory undo stack for rename, move, trash, and empty new folder/file
//! operations. Permanent delete and copy are intentionally excluded so Ctrl+Z can never delete
//! edited copies or fabricate deleted data.

use crate::manager::ops::{
    fsync_dir, renameat2_noreplace, run_job_sync, ConflictChoice, ConflictPolicy, JobControl,
    JobKind, JobSpec, MovedRecord,
};
use crate::manager::trash::{restore_trashed_record, TrashedItem};
use crate::portal::protocol::path_exists_any;
use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

pub const MAX_UNDO_ENTRIES: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoEntry {
    Rename {
        from: PathBuf,
        to: PathBuf,
        dev: u64,
        ino: u64,
    },
    MoveBatch {
        items: Vec<MovedRecord>,
    },
    TrashBatch {
        items: Vec<TrashedItem>,
    },
    CreateDir {
        path: PathBuf,
    },
    CreateFile {
        path: PathBuf,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoOutcome {
    pub description: String,
    pub affected_dirs: Vec<PathBuf>,
    pub select_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Default)]
pub struct UndoStack {
    entries: VecDeque<UndoEntry>,
}

impl UndoStack {
    pub fn new() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }

    pub fn push(&mut self, entry: UndoEntry) {
        if self.entries.len() >= MAX_UNDO_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    /// What `undo_last` would undo.
    pub fn last(&self) -> Option<&UndoEntry> {
        self.entries.back()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Executes and removes the most recent undo entry. Refuses safely whenever target paths
    /// changed since the original operation so undo never overwrites user data.
    pub fn undo_last(&mut self) -> Result<UndoOutcome, String> {
        let Some(entry) = self.entries.pop_back() else {
            return Err("Nothing to undo".to_string());
        };
        apply_undo(entry)
    }
}

fn apply_undo(entry: UndoEntry) -> Result<UndoOutcome, String> {
    match entry {
        UndoEntry::Rename { from, to, dev, ino } => {
            let meta = fs::symlink_metadata(&to)
                .map_err(|_| format!("Cannot undo rename: {} no longer exists", to.display()))?;
            if meta.dev() != dev || meta.ino() != ino {
                return Err(format!("Cannot undo rename: {} was replaced", to.display()));
            }
            if path_exists_any(&from) {
                return Err(format!(
                    "Cannot undo rename: {} already exists",
                    from.display()
                ));
            }
            renameat2_noreplace(&to, &from).map_err(|e| format!("Cannot undo rename: {e}"))?;
            let mut dirs = Vec::new();
            if let Some(p) = from.parent() {
                let _ = fsync_dir(p);
                dirs.push(p.to_path_buf());
            }
            let name = from
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(UndoOutcome {
                description: format!("Restored name \"{name}\""),
                affected_dirs: dirs,
                select_path: Some(from),
            })
        }
        UndoEntry::MoveBatch { items } => {
            let mut dirs = Vec::new();
            let mut last_restored = None;
            let mut count = 0usize;
            for rec in items.iter().rev() {
                if !path_exists_any(&rec.moved_to) {
                    return Err(format!(
                        "Cannot undo move: {} no longer exists",
                        rec.moved_to.display()
                    ));
                }
                if path_exists_any(&rec.original) {
                    return Err(format!(
                        "Cannot undo move: {} already exists",
                        rec.original.display()
                    ));
                }
                if let Some(orig_parent) = rec.original.parent() {
                    if !orig_parent.is_dir() {
                        fs::create_dir_all(orig_parent).map_err(|e| {
                            format!("Cannot recreate {}: {e}", orig_parent.display())
                        })?;
                    }
                    match renameat2_noreplace(&rec.moved_to, &rec.original) {
                        Ok(()) => {
                            let _ = fsync_dir(orig_parent);
                        }
                        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                            let ctrl = JobControl::new();
                            let out = run_job_sync(
                                JobSpec {
                                    id: 0,
                                    kind: JobKind::Move,
                                    sources: vec![rec.moved_to.clone()],
                                    dest_dir: orig_parent.to_path_buf(),
                                    force_cross_fs: true,
                                    dest_fs_override: None,
                                },
                                &ctrl,
                                ConflictPolicy::Fixed(ConflictChoice::Skip),
                                |_| {},
                            );
                            if let Some(err) = out.error {
                                return Err(err);
                            }
                            if let Some(moved_back) = out.items.first() {
                                if moved_back.moved_to != rec.original {
                                    let _ =
                                        renameat2_noreplace(&moved_back.moved_to, &rec.original);
                                }
                            }
                        }
                        Err(e) => return Err(format!("Cannot undo move: {e}")),
                    }
                    dirs.push(orig_parent.to_path_buf());
                }
                if let Some(cur_parent) = rec.moved_to.parent() {
                    dirs.push(cur_parent.to_path_buf());
                }
                last_restored = Some(rec.original.clone());
                count += 1;
            }
            Ok(UndoOutcome {
                description: if count == 1 {
                    "Moved item back".to_string()
                } else {
                    format!("Moved {count} items back")
                },
                affected_dirs: dirs,
                select_path: last_restored,
            })
        }
        UndoEntry::TrashBatch { items } => {
            let mut dirs = Vec::new();
            let mut last_restored = None;
            let mut count = 0usize;
            for item in items.iter().rev() {
                let restored = restore_trashed_record(item)?;
                if let Some(parent) = restored.parent() {
                    dirs.push(parent.to_path_buf());
                }
                last_restored = Some(restored);
                count += 1;
            }
            Ok(UndoOutcome {
                description: if count == 1 {
                    "Restored item from Trash".to_string()
                } else {
                    format!("Restored {count} items from Trash")
                },
                affected_dirs: dirs,
                select_path: last_restored,
            })
        }
        UndoEntry::CreateDir { path } => {
            let meta = fs::symlink_metadata(&path).map_err(|_| {
                format!(
                    "Cannot undo new folder: {} no longer exists",
                    path.display()
                )
            })?;
            if !meta.file_type().is_dir() {
                return Err("Cannot undo new folder: path is no longer a folder".to_string());
            }
            fs::remove_dir(&path).map_err(|e| {
                if e.raw_os_error() == Some(libc::ENOTEMPTY)
                    || e.raw_os_error() == Some(libc::EEXIST)
                {
                    "Cannot undo new folder: folder is not empty".to_string()
                } else {
                    format!("Cannot undo new folder: {e}")
                }
            })?;
            let mut dirs = Vec::new();
            if let Some(parent) = path.parent() {
                let _ = fsync_dir(parent);
                dirs.push(parent.to_path_buf());
            }
            Ok(UndoOutcome {
                description: "Removed empty folder".to_string(),
                affected_dirs: dirs,
                select_path: None,
            })
        }
        UndoEntry::CreateFile { path } => {
            let meta = fs::symlink_metadata(&path).map_err(|_| {
                format!("Cannot undo new file: {} no longer exists", path.display())
            })?;
            if !meta.file_type().is_file() {
                return Err("Cannot undo new file: path is no longer a file".to_string());
            }
            if meta.len() > 0 {
                return Err("Cannot undo new file: file is no longer empty".to_string());
            }
            fs::remove_file(&path).map_err(|e| format!("Cannot undo new file: {e}"))?;
            let mut dirs = Vec::new();
            if let Some(parent) = path.parent() {
                let _ = fsync_dir(parent);
                dirs.push(parent.to_path_buf());
            }
            Ok(UndoOutcome {
                description: "Removed empty file".to_string(),
                affected_dirs: dirs,
                select_path: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::ops::{create_dir, create_empty_file, rename_entry};
    use crate::manager::trash::trash_item_in;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_ID: AtomicUsize = AtomicUsize::new(1);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "infynitae-files-undo-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn undo_rename_and_refuse_when_old_name_recreated() {
        let root = TestDir::new("rename");
        let a = root.path().join("draft.txt");
        fs::write(&a, b"v1").unwrap();

        let renamed = rename_entry(&a, "final.txt").unwrap();
        let mut stack = UndoStack::new();
        stack.push(UndoEntry::Rename {
            from: renamed.from.clone(),
            to: renamed.to.clone(),
            dev: renamed.dev,
            ino: renamed.ino,
        });

        let out = stack.undo_last().unwrap();
        assert!(a.exists());
        assert!(!renamed.to.exists());
        assert_eq!(out.select_path.as_deref(), Some(a.as_path()));

        // Rename again, then recreate original name -> undo must refuse without overwriting.
        let renamed2 = rename_entry(&a, "final2.txt").unwrap();
        fs::write(&a, b"new content").unwrap();
        stack.push(UndoEntry::Rename {
            from: renamed2.from.clone(),
            to: renamed2.to.clone(),
            dev: renamed2.dev,
            ino: renamed2.ino,
        });
        assert!(stack.undo_last().is_err());
        assert_eq!(fs::read(&a).unwrap(), b"new content");
        assert_eq!(fs::read(&renamed2.to).unwrap(), b"v1");
    }

    #[test]
    fn undo_move_batch_restores_all_items() {
        let root = TestDir::new("move");
        let src = root.path().join("src");
        let dst = root.path().join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();

        let f1 = src.join("one.txt");
        let f2 = src.join("two.txt");
        fs::write(&f1, b"1").unwrap();
        fs::write(&f2, b"2").unwrap();

        let ctrl = JobControl::new();
        let moved = run_job_sync(
            JobSpec {
                id: 1,
                kind: JobKind::Move,
                sources: vec![f1.clone(), f2.clone()],
                dest_dir: dst.clone(),
                force_cross_fs: false,
                dest_fs_override: None,
            },
            &ctrl,
            ConflictPolicy::Fixed(ConflictChoice::Skip),
            |_| {},
        );
        assert!(moved.error.is_none());
        assert!(!f1.exists() && !f2.exists());

        let mut stack = UndoStack::new();
        stack.push(UndoEntry::MoveBatch { items: moved.items });
        stack.undo_last().unwrap();

        assert_eq!(fs::read(&f1).unwrap(), b"1");
        assert_eq!(fs::read(&f2).unwrap(), b"2");
        assert!(!dst.join("one.txt").exists());
        assert!(!dst.join("two.txt").exists());
    }

    #[test]
    fn undo_trash_restores_files_from_temp_trash() {
        let root = TestDir::new("trash");
        let trash_dir = root.path().join("Trash");
        let doc = root.path().join("report.md");
        fs::write(&doc, b"# Report").unwrap();

        let trashed = trash_item_in(&doc, &trash_dir, None).unwrap();
        assert!(!doc.exists());

        let mut stack = UndoStack::new();
        stack.push(UndoEntry::TrashBatch {
            items: vec![trashed],
        });
        stack.undo_last().unwrap();

        assert_eq!(fs::read(&doc).unwrap(), b"# Report");
        assert!(fs::read_dir(trash_dir.join("info"))
            .unwrap()
            .next()
            .is_none());
    }

    #[test]
    fn undo_new_folder_and_file_refuse_once_non_empty() {
        let root = TestDir::new("create");
        let dir = create_dir(root.path(), "EmptyDir").unwrap();
        let mut stack = UndoStack::new();
        stack.push(UndoEntry::CreateDir { path: dir.clone() });
        stack.undo_last().unwrap();
        assert!(!dir.exists());

        // Non-empty directory must not be deleted on undo.
        let dir2 = create_dir(root.path(), "FilledDir").unwrap();
        fs::write(dir2.join("keep.txt"), b"keep").unwrap();
        stack.push(UndoEntry::CreateDir { path: dir2.clone() });
        assert!(stack.undo_last().is_err());
        assert!(dir2.join("keep.txt").exists());

        // Empty file removes cleanly, written file refuses.
        let f = create_empty_file(root.path(), "blank.txt").unwrap();
        stack.push(UndoEntry::CreateFile { path: f.clone() });
        stack.undo_last().unwrap();
        assert!(!f.exists());

        let f2 = create_empty_file(root.path(), "edited.txt").unwrap();
        fs::write(&f2, b"typed").unwrap();
        stack.push(UndoEntry::CreateFile { path: f2.clone() });
        assert!(stack.undo_last().is_err());
        assert!(f2.exists());
    }

    #[test]
    fn stack_caps_at_50_entries() {
        let mut stack = UndoStack::new();
        for i in 0..60 {
            stack.push(UndoEntry::CreateDir {
                path: PathBuf::from(format!("/tmp/nonexistent-{i}")),
            });
        }
        assert_eq!(stack.len(), MAX_UNDO_ENTRIES);
    }
}
