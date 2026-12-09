//! Freedesktop Trash Specification 1.0 implementation (`files/` + `info/*.trashinfo`, percent
//! encoding of raw path bytes, per-device trash discovery, restore, and safe deletion order).
//! Carries no Wayland or Cairo dependency.

use crate::manager::ops::{
    fsync_dir, renameat2_noreplace, run_job_sync, ConflictChoice, ConflictPolicy, JobControl,
    JobKind, JobSpec,
};
use crate::places::{percent_decode_bytes, unescape_octal};
use crate::portal::protocol::{collision_rename, path_exists_any};
use chrono::Local;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Record of a single item moved into Trash (used for undo and confirmation summaries).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashedItem {
    pub trash_dir: PathBuf,
    pub entry_name: String,
    pub original_path: PathBuf,
}

/// Entry displayed when browsing Trash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashEntry {
    pub trash_dir: PathBuf,
    pub entry_name: String,
    pub files_path: PathBuf,
    pub info_path: PathBuf,
    pub original_path: PathBuf,
    pub deletion_date: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_secs: Option<i64>,
}

/// Resolves the user's home Trash directory (`$XDG_DATA_HOME/Trash`, else `$HOME/.local/share/Trash`).
/// When `data_home_override` is `Some`, uses `<override>/Trash` without reading process env vars.
pub fn home_trash_dir(data_home_override: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = data_home_override {
        return Ok(dir.join("Trash"));
    }
    resolve_home_trash_from(
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

pub fn resolve_home_trash_from(
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, String> {
    if let Some(xdg) = xdg_data_home.filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(xdg).join("Trash"));
    }
    if let Some(h) = home.filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(h).join(".local/share/Trash"));
    }
    Err("Cannot locate Trash: neither XDG_DATA_HOME nor HOME is set".to_string())
}

/// Resolves the Freedesktop Trash directory and optional mount topdir for `src`.
/// Same filesystem as `$XDG_DATA_HOME/Trash` uses home Trash; other mounts use
/// `$topdir/.Trash/<uid>` (when `.Trash` is a real sticky-bit directory) or `$topdir/.Trash-<uid>`.
pub fn resolve_trash_for_path(
    src: &Path,
    data_home_override: Option<&Path>,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let home_trash = home_trash_dir(data_home_override)?;
    let src_parent = src.parent().unwrap_or_else(|| Path::new("/"));
    let src_dev = fs::metadata(src_parent)
        .map_err(|e| format!("Cannot inspect {}: {e}", src_parent.display()))?
        .dev();

    // Ensure the parent of home_trash exists so we can compare its st_dev.
    if let Some(parent) = home_trash.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let home_dev = existing_ancestor_dev(&home_trash);
    if home_dev == Some(src_dev) {
        return Ok((home_trash, None));
    }

    // Different filesystem: locate mount topdir from /proc/self/mountinfo.
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    if let Some(topdir) = find_mount_topdir(src, src_dev, &mountinfo) {
        let uid = unsafe { libc::geteuid() };
        let mount_trash = select_mount_trash_dir(&topdir, uid);
        return Ok((mount_trash, Some(topdir)));
    }

    // Fallback: return home trash; atomic rename will detect EXDEV cleanly rather than copying.
    Ok((home_trash, None))
}

/// Per Trash Spec 1.0: use `$topdir/.Trash/$uid` only when `$topdir/.Trash` exists, is not a
/// symlink, is a directory, and has the sticky bit (`0o1000`) set; otherwise `$topdir/.Trash-$uid`.
pub fn select_mount_trash_dir(topdir: &Path, uid: u32) -> PathBuf {
    let shared = topdir.join(".Trash");
    if let Ok(meta) = fs::symlink_metadata(&shared) {
        if !meta.file_type().is_symlink() && meta.is_dir() && (meta.mode() & 0o1000) != 0 {
            return shared.join(uid.to_string());
        }
    }
    topdir.join(format!(".Trash-{uid}"))
}

fn existing_ancestor_dev(path: &Path) -> Option<u64> {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if let Ok(m) = fs::metadata(p) {
            return Some(m.dev());
        }
        cur = p.parent();
    }
    None
}

fn find_mount_topdir(src: &Path, src_dev: u64, mountinfo: &str) -> Option<PathBuf> {
    let canon_parent = src
        .parent()
        .and_then(|p| fs::canonicalize(p).ok())
        .unwrap_or_else(|| src.parent().unwrap_or_else(|| Path::new("/")).to_path_buf());
    let mut best: Option<PathBuf> = None;

    for line in mountinfo.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 5 {
            continue;
        }
        let mp = PathBuf::from(unescape_octal(tokens[4]));
        if !canon_parent.starts_with(&mp) {
            continue;
        }
        let Ok(m) = fs::metadata(&mp) else { continue };
        if m.dev() != src_dev {
            continue;
        }
        if best
            .as_ref()
            .is_none_or(|b| mp.as_os_str().len() > b.as_os_str().len())
        {
            best = Some(mp);
        }
    }
    best
}

/// Percent-encodes raw path bytes for the `.trashinfo` `Path=` field, preserving `/` and unreserved
/// ASCII characters while keeping non-UTF-8 bytes lossless.
pub fn percent_encode_trash_path(raw_bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw_bytes.len());
    for &b in raw_bytes {
        let keep = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/');
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Ensures `trash_dir`, `trash_dir/files`, and `trash_dir/info` exist with mode `0700`.
pub fn ensure_trash_layout(trash_dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    let files_dir = trash_dir.join("files");
    let info_dir = trash_dir.join("info");
    for d in [trash_dir, &files_dir, &info_dir] {
        if !d.is_dir() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(d)
                .map_err(|e| format!("Cannot create Trash folder {}: {e}", d.display()))?;
        }
    }
    Ok((files_dir, info_dir))
}

/// Moves a single path into `trash_dir` atomically according to Freedesktop Trash Spec 1.0.
pub fn trash_item_in(
    src: &Path,
    trash_dir: &Path,
    topdir: Option<&Path>,
) -> Result<TrashedItem, String> {
    if !path_exists_any(src) {
        return Err(format!("Item not found: {}", src.display()));
    }
    let abs_src = if src.is_absolute() {
        src.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("Cannot resolve current directory: {e}"))?
            .join(src)
    };
    let base_name = abs_src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty() && n != "." && n != "..")
        .ok_or_else(|| format!("Cannot trash {}", abs_src.display()))?;

    let (files_dir, info_dir) = ensure_trash_layout(trash_dir)?;

    let encoded_path = if let Some(td) = topdir {
        if let Ok(rel) = abs_src.strip_prefix(td) {
            percent_encode_trash_path(rel.as_os_str().as_bytes())
        } else {
            percent_encode_trash_path(abs_src.as_os_str().as_bytes())
        }
    } else {
        percent_encode_trash_path(abs_src.as_os_str().as_bytes())
    };
    let deletion_date = Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let info_content = format!("[Trash Info]\nPath={encoded_path}\nDeletionDate={deletion_date}\n");

    // Reserve a unique entry name atomically via O_CREAT | O_EXCL on info/<entry>.trashinfo.
    let mut chosen: Option<(String, PathBuf, PathBuf, fs::File)> = None;
    for attempt in 1u32..100_000 {
        let candidate = if attempt == 1 {
            base_name.clone()
        } else {
            format!("{base_name}.{attempt}")
        };
        let files_dst = files_dir.join(&candidate);
        if path_exists_any(&files_dst) {
            continue;
        }
        let info_dst = info_dir.join(format!("{candidate}.trashinfo"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&info_dst)
        {
            Ok(f) => {
                chosen = Some((candidate, files_dst, info_dst, f));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!("Cannot create trash metadata: {e}"));
            }
        }
    }

    let (entry_name, files_dst, info_dst, mut info_file) =
        chosen.ok_or_else(|| "Could not allocate a unique Trash entry name".to_string())?;

    if let Err(e) = info_file
        .write_all(info_content.as_bytes())
        .and_then(|()| info_file.sync_all())
    {
        drop(info_file);
        let _ = fs::remove_file(&info_dst);
        return Err(format!("Cannot write trash metadata: {e}"));
    }
    drop(info_file);

    // Atomically move the item into files/<entry>; if rename fails (e.g. EXDEV or EACCES),
    // clean up the .trashinfo file so no orphan remains.
    if let Err(e) = renameat2_noreplace(&abs_src, &files_dst) {
        let _ = fs::remove_file(&info_dst);
        if e.raw_os_error() == Some(libc::EXDEV) {
            return Err(format!(
                "Cannot move {} to Trash on a different filesystem; use permanent delete or check drive permissions",
                abs_src.display()
            ));
        }
        return Err(format!("Cannot move {} to Trash: {e}", abs_src.display()));
    }

    let _ = fsync_dir(&files_dir);
    let _ = fsync_dir(&info_dir);

    Ok(TrashedItem {
        trash_dir: trash_dir.to_path_buf(),
        entry_name,
        original_path: abs_src,
    })
}

/// Moves one or more paths into Trash, resolving the right Trash folder per filesystem.
pub fn trash_items(
    paths: &[PathBuf],
    data_home_override: Option<&Path>,
) -> Result<Vec<TrashedItem>, String> {
    let mut trashed = Vec::with_capacity(paths.len());
    for p in paths {
        let (trash_dir, topdir) = resolve_trash_for_path(p, data_home_override)?;
        let item = trash_item_in(p, &trash_dir, topdir.as_deref())?;
        trashed.push(item);
    }
    Ok(trashed)
}

/// Parses a `.trashinfo` file's raw bytes into `(original_path, deletion_date)`, rejecting
/// missing headers, NUL bytes, and `..` path traversal components.
pub fn parse_trashinfo(raw: &[u8], topdir: Option<&Path>) -> Result<(PathBuf, String), String> {
    let text = String::from_utf8_lossy(raw);
    let mut in_section = false;
    let mut raw_path: Option<String> = None;
    let mut deletion_date = String::new();

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_section = trimmed == "[Trash Info]";
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some(val) = trimmed.strip_prefix("Path=") {
            raw_path = Some(val.to_string());
        } else if let Some(val) = trimmed.strip_prefix("DeletionDate=") {
            deletion_date = val.to_string();
        }
    }

    let encoded = raw_path.ok_or_else(|| "Missing Path= in .trashinfo".to_string())?;
    let decoded_bytes = percent_decode_bytes(encoded.as_bytes());
    if decoded_bytes.is_empty() || decoded_bytes.contains(&0) {
        return Err("Invalid Path= in .trashinfo".to_string());
    }
    let decoded_path = PathBuf::from(OsString::from_vec(decoded_bytes));

    for comp in decoded_path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err("Rejected '..' traversal in .trashinfo Path=".to_string());
        }
    }

    let full_path = if decoded_path.is_absolute() {
        decoded_path
    } else if let Some(td) = topdir {
        td.join(decoded_path)
    } else {
        return Err("Relative Path= in home .trashinfo".to_string());
    };

    Ok((full_path, deletion_date))
}

/// Lists all valid Trash entries in a single Trash directory, newest deletion first.
pub fn list_trash_in(trash_dir: &Path, topdir: Option<&Path>) -> Vec<TrashEntry> {
    let files_dir = trash_dir.join("files");
    let info_dir = trash_dir.join("info");
    let Ok(rd) = fs::read_dir(&info_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in rd.flatten() {
        let info_path = item.path();
        let fname = item.file_name();
        let fname_str = fname.to_string_lossy();
        let Some(entry_name) = fname_str.strip_suffix(".trashinfo") else {
            continue;
        };
        let files_path = files_dir.join(entry_name);
        let Ok(meta) = fs::symlink_metadata(&files_path) else {
            continue;
        };
        let Ok(raw) = fs::read(&info_path) else {
            continue;
        };
        let Ok((original_path, deletion_date)) = parse_trashinfo(&raw, topdir) else {
            continue;
        };
        let is_dir = meta.file_type().is_dir();
        let size = if is_dir { 0 } else { meta.len() };
        let modified_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64);
        out.push(TrashEntry {
            trash_dir: trash_dir.to_path_buf(),
            entry_name: entry_name.to_string(),
            files_path,
            info_path,
            original_path,
            deletion_date,
            is_dir,
            size,
            modified_secs,
        });
    }
    out.sort_by(|a, b| {
        b.deletion_date
            .cmp(&a.deletion_date)
            .then_with(|| a.entry_name.cmp(&b.entry_name))
    });
    out
}

/// Lists Trash entries across the user's home Trash (and existing mounted drive trashes when not
/// overridden for isolated tests).
pub fn list_trash(data_home_override: Option<&Path>) -> Vec<TrashEntry> {
    let mut entries = Vec::new();
    if let Ok(home_trash) = home_trash_dir(data_home_override) {
        entries.extend(list_trash_in(&home_trash, None));
    }
    if data_home_override.is_none() {
        for (trash_dir, topdir) in discover_existing_mount_trashes() {
            entries.extend(list_trash_in(&trash_dir, Some(&topdir)));
        }
    }
    entries.sort_by(|a, b| {
        b.deletion_date
            .cmp(&a.deletion_date)
            .then_with(|| a.entry_name.cmp(&b.entry_name))
    });
    entries
}

/// Restores a single trashed item back to its original path (recreating missing parent folders if
/// needed) and removes `.trashinfo` only after the move succeeds.
pub fn restore_trash_entry(
    entry: &TrashEntry,
    conflict_policy: ConflictChoice,
) -> Result<PathBuf, String> {
    if !path_exists_any(&entry.files_path) {
        return Err(format!(
            "Trashed item {} is missing from Trash",
            entry.entry_name
        ));
    }
    let parent = entry
        .original_path
        .parent()
        .ok_or_else(|| "Cannot restore to root path".to_string())?;
    if !parent.is_dir() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Cannot recreate folder {}: {e}", parent.display()))?;
    }

    let mut target = entry.original_path.clone();
    let mut replace = false;

    if path_exists_any(&target) {
        match conflict_policy {
            ConflictChoice::Skip | ConflictChoice::Cancel => {
                return Err(format!(
                    "Cannot restore: {} already exists",
                    target.display()
                ));
            }
            ConflictChoice::KeepBoth => {
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| entry.entry_name.clone());
                target = parent.join(collision_rename(parent, &name));
            }
            ConflictChoice::Overwrite => {
                let target_is_dir = fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir());
                if target_is_dir != entry.is_dir {
                    return Err(format!(
                        "Cannot replace {} (file/folder mismatch)",
                        target.display()
                    ));
                }
                replace = true;
            }
        }
    }

    let rename_res = if replace {
        fs::rename(&entry.files_path, &target)
    } else {
        renameat2_noreplace(&entry.files_path, &target)
    };

    match rename_res {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            // Stage into a unique empty directory inside `parent` so a collision-suffixed trash
            // entry (e.g. `foo.2` restoring to `foo`) can never overwrite or collide with an
            // unrelated `parent/foo.2`.
            let stage_dir = parent.join(format!(
                ".infynitae-restore-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            fs::create_dir(&stage_dir)
                .map_err(|err| format!("Cannot create restore staging dir: {err}"))?;
            let ctrl = JobControl::new();
            let out = run_job_sync(
                JobSpec {
                    id: 0,
                    kind: JobKind::Move,
                    sources: vec![entry.files_path.clone()],
                    dest_dir: stage_dir.clone(),
                    force_cross_fs: true,
                    dest_fs_override: None,
                },
                &ctrl,
                ConflictPolicy::Fixed(ConflictChoice::Overwrite),
                |_| {},
            );
            if let Some(err) = out.error {
                let _ = fs::remove_dir_all(&stage_dir);
                return Err(err);
            }
            let Some(rec) = out.items.first() else {
                let _ = fs::remove_dir_all(&stage_dir);
                return Err(format!(
                    "Cannot restore {}: cross-filesystem move produced no item",
                    entry.original_path.display()
                ));
            };
            let place_res = if replace {
                fs::rename(&rec.moved_to, &target)
            } else {
                renameat2_noreplace(&rec.moved_to, &target)
            };
            if let Err(err) = place_res {
                // Move payload back to Trash/files if final placement failed (e.g. race with target).
                let _ = fs::rename(&rec.moved_to, &entry.files_path);
                let _ = fs::remove_dir_all(&stage_dir);
                return Err(format!(
                    "Cannot restore {}: {err}",
                    entry.original_path.display()
                ));
            }
            let _ = fs::remove_dir(&stage_dir);
        }
        Err(e) => {
            return Err(format!(
                "Cannot restore {}: {e}",
                entry.original_path.display()
            ));
        }
    }

    // Remove .trashinfo ONLY after the item itself moved back cleanly.
    let _ = fs::remove_file(&entry.info_path);
    let _ = fsync_dir(parent);
    Ok(target)
}

/// Restores a previously recorded `TrashedItem` (used by `Ctrl+Z` undo). Refuses to overwrite if
/// the original path now exists.
pub fn restore_trashed_record(item: &TrashedItem) -> Result<PathBuf, String> {
    let files_path = item.trash_dir.join("files").join(&item.entry_name);
    let info_path = item
        .trash_dir
        .join("info")
        .join(format!("{}.trashinfo", item.entry_name));
    let is_dir = fs::symlink_metadata(&files_path).is_ok_and(|m| m.is_dir());
    let entry = TrashEntry {
        trash_dir: item.trash_dir.clone(),
        entry_name: item.entry_name.clone(),
        files_path,
        info_path,
        original_path: item.original_path.clone(),
        deletion_date: String::new(),
        is_dir,
        size: 0,
        modified_secs: None,
    };
    restore_trash_entry(&entry, ConflictChoice::Skip)
}

/// Permanently deletes a single entry from Trash (`files/` before `info/`).
pub fn delete_trash_entry_permanently(entry: &TrashEntry) -> Result<(), String> {
    remove_trash_payload(&entry.files_path)?;
    if entry.info_path.exists() {
        fs::remove_file(&entry.info_path).map_err(|e| {
            format!(
                "Cannot remove trash metadata {}: {e}",
                entry.info_path.display()
            )
        })?;
    }
    Ok(())
}

/// Empties a single Trash directory, deleting every `files/<entry>` completely BEFORE removing
/// its `info/<entry>.trashinfo` so an interrupted Empty never leaves invisible orphans.
pub fn empty_trash_in(trash_dir: &Path) -> Result<usize, String> {
    let files_dir = trash_dir.join("files");
    let info_dir = trash_dir.join("info");
    let mut removed = 0usize;

    if let Ok(rd) = fs::read_dir(&info_dir) {
        for item in rd.flatten() {
            let info_path = item.path();
            let fname = item.file_name();
            let fname_str = fname.to_string_lossy();
            if let Some(entry_name) = fname_str.strip_suffix(".trashinfo") {
                let payload = files_dir.join(entry_name);
                if path_exists_any(&payload) {
                    remove_trash_payload(&payload)?;
                    removed += 1;
                }
                fs::remove_file(&info_path)
                    .map_err(|e| format!("Cannot remove {}: {e}", info_path.display()))?;
            }
        }
    }

    // Remove any remaining unindexed payload files under files/.
    if let Ok(rd) = fs::read_dir(&files_dir) {
        for item in rd.flatten() {
            remove_trash_payload(&item.path())?;
            removed += 1;
        }
    }

    let dirsizes = trash_dir.join("directorysizes");
    if dirsizes.exists() {
        let _ = fs::remove_file(&dirsizes);
    }

    Ok(removed)
}

/// Empties the user's home Trash (and existing mounted drive trashes when not overridden).
pub fn empty_trash(data_home_override: Option<&Path>) -> Result<usize, String> {
    let mut total = 0usize;
    if let Ok(home_trash) = home_trash_dir(data_home_override) {
        if home_trash.is_dir() {
            total += empty_trash_in(&home_trash)?;
        }
    }
    if data_home_override.is_none() {
        for (trash_dir, _) in discover_existing_mount_trashes() {
            total += empty_trash_in(&trash_dir)?;
        }
    }
    Ok(total)
}

fn remove_trash_payload(path: &Path) -> Result<(), String> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if meta.file_type().is_dir() {
        fs::remove_dir_all(path)
            .map_err(|e| format!("Cannot remove trashed folder {}: {e}", path.display()))?;
    } else {
        fs::remove_file(path)
            .map_err(|e| format!("Cannot remove trashed file {}: {e}", path.display()))?;
    }
    Ok(())
}

fn discover_existing_mount_trashes() -> Vec<(PathBuf, PathBuf)> {
    let uid = unsafe { libc::geteuid() };
    let Ok(mountinfo) = fs::read_to_string("/proc/self/mountinfo") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in mountinfo.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 5 {
            continue;
        }
        let mp = PathBuf::from(unescape_octal(tokens[4]));
        if mp == Path::new("/") || !seen.insert(mp.clone()) {
            continue;
        }
        let candidate = select_mount_trash_dir(&mp, uid);
        if candidate.join("info").is_dir() {
            out.push((candidate, mp));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    static TEST_ID: AtomicUsize = AtomicUsize::new(1);
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "infynitae-files-trash-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct EnvGuard {
        key: &'static str,
        prev: Option<OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, val: &Path) -> Self {
            let prev = std::env::var_os(key);
            std::env::set_var(key, val);
            Self { key, prev }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn xdg_data_home_trash_roundtrip_format_url_encoding_restore_and_empty() {
        let _lock = ENV_LOCK.lock().unwrap();
        let root = TestDir::new("xdg-roundtrip");
        let data_home = root.path().join("xdg_data");
        let work = root.path().join("work");
        fs::create_dir_all(&data_home).unwrap();
        fs::create_dir_all(&work).unwrap();

        let _guard = EnvGuard::set("XDG_DATA_HOME", &data_home);
        assert_eq!(home_trash_dir(None).unwrap(), data_home.join("Trash"));

        // File with spaces, hash, question mark, and percent in its name.
        let tricky = work.join("my #1 report? 100%.txt");
        fs::write(&tricky, b"important notes").unwrap();

        let trashed = trash_items(std::slice::from_ref(&tricky), None).unwrap();
        assert_eq!(trashed.len(), 1);
        assert!(!tricky.exists());
        assert_eq!(trashed[0].trash_dir, data_home.join("Trash"));

        // Verify .trashinfo exact Freedesktop 1.0 format and URL encoding.
        let info_path = data_home
            .join("Trash/info")
            .join(format!("{}.trashinfo", trashed[0].entry_name));
        let info_text = fs::read_to_string(&info_path).unwrap();
        assert!(info_text.starts_with("[Trash Info]\n"));
        assert!(info_text.contains("my%20%231%20report%3F%20100%25.txt\n"));
        let date_line = info_text
            .lines()
            .find(|l| l.starts_with("DeletionDate="))
            .expect("DeletionDate line");
        assert_eq!(date_line.len(), "DeletionDate=YYYY-MM-DDTHH:MM:SS".len());

        // List trash sees the item with original path.
        let listed = list_trash_in(&data_home.join("Trash"), None);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].original_path, tricky);

        // Remove parent folder before restore to verify missing parent recreation.
        fs::remove_dir_all(&work).unwrap();
        let restored = restore_trash_entry(&listed[0], ConflictChoice::Skip).unwrap();
        assert_eq!(restored, tricky);
        assert_eq!(fs::read(&tricky).unwrap(), b"important notes");
        assert!(!info_path.exists());
        assert!(list_trash_in(&data_home.join("Trash"), None).is_empty());

        // Trash two items with the same name (collision numbering) plus a folder, then empty.
        let dup = work.join("dup.txt");
        fs::write(&dup, b"first").unwrap();
        let t1 = trash_item_in(&dup, &data_home.join("Trash"), None).unwrap();
        fs::write(&dup, b"second").unwrap();
        let t2 = trash_item_in(&dup, &data_home.join("Trash"), None).unwrap();
        assert_eq!(t1.entry_name, "dup.txt");
        assert_eq!(t2.entry_name, "dup.txt.2");

        let sub = work.join("folder");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("inside.txt"), b"x").unwrap();
        trash_item_in(&sub, &data_home.join("Trash"), None).unwrap();

        let count = empty_trash_in(&data_home.join("Trash")).unwrap();
        assert_eq!(count, 3);
        assert!(fs::read_dir(data_home.join("Trash/files"))
            .unwrap()
            .next()
            .is_none());
        assert!(fs::read_dir(data_home.join("Trash/info"))
            .unwrap()
            .next()
            .is_none());
    }

    #[test]
    fn rejects_dotdot_traversal_and_handles_non_utf8_bytes() {
        let bad =
            b"[Trash Info]\nPath=/home/alice/../../etc/passwd\nDeletionDate=2026-12-01T10:00:00\n";
        assert!(parse_trashinfo(bad, None).is_err());

        let raw = b"/tmp/caf\xff/file #2.txt";
        let encoded = percent_encode_trash_path(raw);
        assert_eq!(encoded, "/tmp/caf%FF/file%20%232.txt");
        let trashinfo = format!("[Trash Info]\nPath={encoded}\nDeletionDate=2026-12-01T10:00:00\n");
        let (decoded, date) = parse_trashinfo(trashinfo.as_bytes(), None).unwrap();
        assert_eq!(decoded.as_os_str().as_bytes(), raw);
        assert_eq!(date, "2026-12-01T10:00:00");
    }

    #[test]
    fn mount_trash_checks_sticky_bit_and_rejects_symlink_dot_trash() {
        let root = TestDir::new("mount-trash");
        // No .Trash -> .Trash-<uid>
        assert_eq!(
            select_mount_trash_dir(root.path(), 1000),
            root.path().join(".Trash-1000")
        );

        // .Trash without sticky bit -> .Trash-<uid>
        let dot_trash = root.path().join(".Trash");
        fs::create_dir(&dot_trash).unwrap();
        fs::set_permissions(&dot_trash, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            select_mount_trash_dir(root.path(), 1000),
            root.path().join(".Trash-1000")
        );

        // .Trash with sticky bit -> .Trash/<uid>
        fs::set_permissions(&dot_trash, fs::Permissions::from_mode(0o1777)).unwrap();
        assert_eq!(
            select_mount_trash_dir(root.path(), 1000),
            root.path().join(".Trash/1000")
        );

        // Symlinked .Trash -> rejected, falls back to .Trash-<uid>
        fs::remove_dir(&dot_trash).unwrap();
        let decoy = root.path().join("decoy");
        fs::create_dir(&decoy).unwrap();
        fs::set_permissions(&decoy, fs::Permissions::from_mode(0o1777)).unwrap();
        std::os::unix::fs::symlink(&decoy, &dot_trash).unwrap();
        assert_eq!(
            select_mount_trash_dir(root.path(), 1000),
            root.path().join(".Trash-1000")
        );
    }
}
