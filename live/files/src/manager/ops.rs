//! Safe file operations engine (copy, same-FS and cross-FS move, rename, create folder/file,
//! permanent delete, properties inspection) with pre-flight self-descendant and free-space checks,
//! hidden temp-file atomic publish, fsync, SHA-256 read-back verification on cross-FS move,
//! conflict resolution, pause/cancel support, and background job progress reporting.
//! Carries no Wayland or Cairo dependency.

use crate::mime::{plain_type_name, MimeDb};
use crate::portal::protocol::{collision_rename, path_exists_any};
use std::collections::HashSet;
use std::ffi::{CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

const COPY_CHUNK_BYTES: usize = 256 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);
const RENAME_NOREPLACE: libc::c_uint = 1;
const MAX_PROPERTIES_WALK: usize = 50_000;

/// Linux `<linux/magic.h>` filesystem type magic numbers for FAT32 (`vfat`/`msdos`) and `exfat`.
pub const MSDOS_SUPER_MAGIC: u64 = 0x4d44;
pub const EXFAT_SUPER_MAGIC: u64 = 0x2011_bab0;
/// Files at or above 4 GiB (`2^32` bytes) cannot be stored on FAT32 (max file size is `2^32 - 1`).
pub const FAT32_SIZE_LIMIT_BYTES: u64 = 1u64 << 32;

static PART_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DestFsKind {
    Fat32,
    ExFat,
    Other,
}

impl DestFsKind {
    pub fn from_fs_magic(magic: u64) -> Self {
        match magic & 0xffff_ffff {
            MSDOS_SUPER_MAGIC => Self::Fat32,
            EXFAT_SUPER_MAGIC => Self::ExFat,
            _ => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fat32 => "FAT32",
            Self::ExFat => "exFAT",
            Self::Other => "filesystem",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Copy,
    Move,
}

#[derive(Clone, Debug)]
pub struct JobSpec {
    pub id: u64,
    pub kind: JobKind,
    pub sources: Vec<PathBuf>,
    pub dest_dir: PathBuf,
    /// Forces the copy-to-temp + fsync + SHA-256 verify + atomic rename + source unlink path
    /// even when source and destination share a filesystem (used to verify cross-FS safety).
    pub force_cross_fs: bool,
    /// Optional destination filesystem override (used by offline tests to exercise FAT32/exFAT
    /// pre-flight checks without mounting a loopback image).
    pub dest_fs_override: Option<DestFsKind>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobProgress {
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub files_done: usize,
    pub files_total: usize,
    pub current_item: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    Overwrite,
    KeepBoth,
    Skip,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConflictAnswer {
    pub choice: ConflictChoice,
    pub apply_to_all: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictInfo {
    pub source: PathBuf,
    pub destination: PathBuf,
    pub source_is_dir: bool,
    pub dest_is_dir: bool,
    pub source_size: u64,
    pub dest_size: u64,
    pub source_mtime: Option<i64>,
    pub dest_mtime: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MovedRecord {
    pub original: PathBuf,
    pub moved_to: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobOutcome {
    pub id: u64,
    pub kind: JobKind,
    pub dest_dir: PathBuf,
    pub items: Vec<MovedRecord>,
    pub files_done: usize,
    pub skipped: usize,
    pub skipped_special: usize,
    pub cancelled: bool,
    pub error: Option<String>,
}

#[derive(Debug)]
pub enum JobEvent {
    Progress {
        id: u64,
        progress: JobProgress,
    },
    Conflict {
        id: u64,
        info: ConflictInfo,
        reply: mpsc::Sender<ConflictAnswer>,
    },
    Finished(JobOutcome),
}

#[derive(Clone)]
pub struct JobControl {
    cancelled: Arc<AtomicBool>,
    pause: Arc<(Mutex<bool>, Condvar)>,
}

impl Default for JobControl {
    fn default() -> Self {
        Self::new()
    }
}

impl JobControl {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            pause: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let (lock, cvar) = &*self.pause;
        if let Ok(mut paused) = lock.lock() {
            *paused = false;
            cvar.notify_all();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn set_paused(&self, paused: bool) {
        let (lock, cvar) = &*self.pause;
        if let Ok(mut guard) = lock.lock() {
            *guard = paused;
            cvar.notify_all();
        }
    }

    /// Blocks while paused; returns `true` if cancelled.
    fn wait_if_paused_or_cancelled(&self) -> bool {
        if self.is_cancelled() {
            return true;
        }
        let (lock, cvar) = &*self.pause;
        let Ok(mut paused) = lock.lock() else {
            return self.is_cancelled();
        };
        while *paused && !self.is_cancelled() {
            match cvar.wait(paused) {
                Ok(g) => paused = g,
                Err(_) => break,
            }
        }
        self.is_cancelled()
    }
}

pub enum ConflictPolicy {
    Fixed(ConflictChoice),
    Interactive(Box<dyn FnMut(ConflictInfo) -> ConflictAnswer>),
}

struct ConflictState {
    policy: ConflictPolicy,
    remembered: Option<ConflictChoice>,
}

impl ConflictState {
    fn new(policy: ConflictPolicy) -> Self {
        Self {
            policy,
            remembered: None,
        }
    }

    fn resolve(&mut self, info: ConflictInfo) -> ConflictChoice {
        if let Some(choice) = self.remembered {
            return choice;
        }
        match &mut self.policy {
            ConflictPolicy::Fixed(choice) => *choice,
            ConflictPolicy::Interactive(cb) => {
                let ans = cb(info);
                if ans.apply_to_all && ans.choice != ConflictChoice::Cancel {
                    self.remembered = Some(ans.choice);
                }
                ans.choice
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameResult {
    pub from: PathBuf,
    pub to: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertiesInfo {
    pub name: String,
    pub path: PathBuf,
    pub parent: String,
    pub type_label: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub symlink_target: Option<PathBuf>,
    pub size_bytes: u64,
    pub item_count: Option<(usize, bool)>,
    pub modified_secs: Option<i64>,
    pub permissions_mode: u32,
    pub permissions_text: String,
    pub executable: bool,
}

/// Spawns a background copy/move job sending progress, conflict prompts, and final outcome to
/// `notify`.
pub fn spawn_job(spec: JobSpec, notify: impl Fn(JobEvent) + Send + 'static) -> JobControl {
    let control = JobControl::new();
    let worker_control = control.clone();
    let job_id = spec.id;

    thread::spawn(move || {
        let notify = std::rc::Rc::new(notify);
        let notify_conflict = std::rc::Rc::clone(&notify);
        let conflict_ctrl = worker_control.clone();
        let policy = ConflictPolicy::Interactive(Box::new(move |info| {
            if conflict_ctrl.is_cancelled() {
                return ConflictAnswer {
                    choice: ConflictChoice::Cancel,
                    apply_to_all: false,
                };
            }
            let (tx, rx) = mpsc::channel();
            notify_conflict(JobEvent::Conflict {
                id: job_id,
                info,
                reply: tx,
            });
            rx.recv().unwrap_or(ConflictAnswer {
                choice: ConflictChoice::Cancel,
                apply_to_all: false,
            })
        }));

        let notify_prog = std::rc::Rc::clone(&notify);
        let mut last_emit = Instant::now()
            .checked_sub(PROGRESS_INTERVAL)
            .unwrap_or_else(Instant::now);
        let outcome = run_job_sync(spec, &worker_control, policy, move |progress| {
            let now = Instant::now();
            let finished_bytes =
                progress.bytes_total > 0 && progress.bytes_done >= progress.bytes_total;
            if finished_bytes || now.duration_since(last_emit) >= PROGRESS_INTERVAL {
                last_emit = now;
                notify_prog(JobEvent::Progress {
                    id: job_id,
                    progress,
                });
            }
        });
        notify(JobEvent::Finished(outcome));
    });

    control
}

/// Executes a copy or move job synchronously on the current thread. Used directly by `spawn_job`
/// and by offline unit tests.
pub fn run_job_sync(
    spec: JobSpec,
    control: &JobControl,
    policy: ConflictPolicy,
    mut on_progress: impl FnMut(JobProgress),
) -> JobOutcome {
    let mut outcome = JobOutcome {
        id: spec.id,
        kind: spec.kind,
        dest_dir: spec.dest_dir.clone(),
        items: Vec::new(),
        files_done: 0,
        skipped: 0,
        skipped_special: 0,
        cancelled: false,
        error: None,
    };

    if spec.sources.is_empty() {
        return outcome;
    }

    let dest_meta = match fs::metadata(&spec.dest_dir) {
        Ok(m) if m.is_dir() => m,
        Ok(_) => {
            outcome.error = Some(format!("{} is not a folder", spec.dest_dir.display()));
            return outcome;
        }
        Err(e) => {
            outcome.error = Some(format!("Cannot access {}: {e}", spec.dest_dir.display()));
            return outcome;
        }
    };
    let dest_dev = dest_meta.dev();

    // Pre-flight 1: reject copying or moving any folder into itself or a descendant.
    for src in &spec.sources {
        let Ok(sym) = fs::symlink_metadata(src) else {
            outcome.error = Some(format!("Source not found: {}", src.display()));
            return outcome;
        };
        if sym.is_dir() {
            match is_same_or_descendant(src, &spec.dest_dir) {
                Ok(true) => {
                    let name = src
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| src.display().to_string());
                    let verb = match spec.kind {
                        JobKind::Copy => "copy",
                        JobKind::Move => "move",
                    };
                    outcome.error = Some(format!("Cannot {verb} \"{name}\" into itself"));
                    return outcome;
                }
                Ok(false) => {}
                Err(e) => {
                    outcome.error = Some(format!("Cannot inspect {}: {e}", src.display()));
                    return outcome;
                }
            }
        }
    }

    // Pre-flight 2: FAT32 4 GiB size limit and FAT32/exFAT forbidden filename characters before
    // writing a byte.
    let dest_fs = spec
        .dest_fs_override
        .unwrap_or_else(|| detect_dest_fs_kind(&spec.dest_dir));
    if let Err(e) = preflight_dest_fs(&spec.sources, spec.kind, dest_fs) {
        outcome.error = Some(e);
        return outcome;
    }

    // Pre-flight 3: determine whether this is a pure same-FS move (zero data copied) or requires
    // scanning bytes and checking free space.
    let all_same_fs_move = spec.kind == JobKind::Move
        && !spec.force_cross_fs
        && spec.sources.iter().all(|s| {
            s.parent()
                .and_then(|p| fs::metadata(p).ok())
                .is_some_and(|m| m.dev() == dest_dev)
        });

    let mut progress = JobProgress::default();
    if all_same_fs_move {
        progress.files_total = spec.sources.len();
    } else {
        let (frsize, avail_bytes) = statvfs_info(&spec.dest_dir).unwrap_or((4096, u64::MAX));
        let scan = match scan_sources(&spec.sources, frsize) {
            Ok(s) => s,
            Err(e) => {
                outcome.error = Some(e);
                return outcome;
            }
        };
        outcome.skipped_special = scan.skipped_special;
        progress.files_total = scan.files_total;
        progress.bytes_total = scan.bytes_total;

        // Pre-flight 3: free space check before writing a byte.
        if avail_bytes != u64::MAX && scan.cluster_bytes > avail_bytes {
            outcome.error = Some(format!(
                "Not enough space in {}: need {}, {} available",
                spec.dest_dir.display(),
                crate::fs_list::format_size(scan.cluster_bytes),
                crate::fs_list::format_size(avail_bytes)
            ));
            return outcome;
        }
    }

    on_progress(progress.clone());

    let mut ctx = TransferCtx {
        kind: spec.kind,
        dest_dev,
        force_cross_fs: spec.force_cross_fs,
        control,
        conflicts: ConflictState::new(policy),
        progress,
        on_progress: &mut on_progress,
        outcome: &mut outcome,
    };

    for src in &spec.sources {
        if ctx.control.wait_if_paused_or_cancelled() {
            ctx.outcome.cancelled = true;
            break;
        }
        let Some(name) = src.file_name() else {
            ctx.outcome.error = Some(format!("Invalid source path: {}", src.display()));
            break;
        };
        let target = spec.dest_dir.join(name);
        if let Err(e) = transfer_top_level(&mut ctx, src, &target) {
            if ctx.control.is_cancelled() {
                ctx.outcome.cancelled = true;
            } else {
                ctx.outcome.error = Some(e);
            }
            break;
        }
    }

    let final_progress = ctx.progress.clone();
    (ctx.on_progress)(final_progress);
    outcome
}

struct TreeScan {
    files_total: usize,
    bytes_total: u64,
    cluster_bytes: u64,
    skipped_special: usize,
}

fn scan_sources(sources: &[PathBuf], frsize: u64) -> Result<TreeScan, String> {
    let mut scan = TreeScan {
        files_total: 0,
        bytes_total: 0,
        cluster_bytes: 0,
        skipped_special: 0,
    };
    let block = frsize.max(1);
    for src in sources {
        scan_path(src, block, &mut scan)?;
    }
    Ok(scan)
}

fn scan_path(path: &Path, block: u64, scan: &mut TreeScan) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        scan.files_total += 1;
        return Ok(());
    }
    if ft.is_file() {
        let len = meta.len();
        scan.files_total += 1;
        scan.bytes_total = scan.bytes_total.saturating_add(len);
        let rounded = len.div_ceil(block).saturating_mul(block);
        scan.cluster_bytes = scan.cluster_bytes.saturating_add(rounded);
        return Ok(());
    }
    if ft.is_dir() {
        let rd = fs::read_dir(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        for entry in rd {
            let entry = entry.map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
            scan_path(&entry.path(), block, scan)?;
        }
        return Ok(());
    }
    // FIFO, socket, or device node: never open or copy.
    scan.skipped_special += 1;
    Ok(())
}

struct TransferCtx<'a, F: FnMut(JobProgress)> {
    kind: JobKind,
    dest_dev: u64,
    force_cross_fs: bool,
    control: &'a JobControl,
    conflicts: ConflictState,
    progress: JobProgress,
    on_progress: &'a mut F,
    outcome: &'a mut JobOutcome,
}

impl<F: FnMut(JobProgress)> TransferCtx<'_, F> {
    fn emit_progress(&mut self) {
        (self.on_progress)(self.progress.clone());
    }
}

fn transfer_top_level<F: FnMut(JobProgress)>(
    ctx: &mut TransferCtx<'_, F>,
    src: &Path,
    initial_dst: &Path,
) -> Result<(), String> {
    let src_sym =
        fs::symlink_metadata(src).map_err(|e| format!("Cannot read {}: {e}", src.display()))?;

    // Same path in same directory: on Move it is a no-op; on Copy it triggers KeepBoth or conflict.
    if ctx.kind == JobKind::Move && same_inode_path(src, initial_dst) {
        ctx.outcome.skipped += 1;
        return Ok(());
    }

    // Fast path: same-filesystem atomic move.
    let src_parent_dev = src
        .parent()
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| m.dev());
    if ctx.kind == JobKind::Move && !ctx.force_cross_fs && src_parent_dev == Some(ctx.dest_dev) {
        match try_same_fs_move(ctx, src, initial_dst, &src_sym)? {
            SameFsOutcome::Done(final_dst) => {
                ctx.outcome.files_done += 1;
                ctx.progress.files_done += 1;
                ctx.progress.current_item = src
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                ctx.outcome.items.push(MovedRecord {
                    original: src.to_path_buf(),
                    moved_to: final_dst,
                });
                ctx.emit_progress();
                return Ok(());
            }
            SameFsOutcome::Skipped => {
                ctx.outcome.skipped += 1;
                return Ok(());
            }
            SameFsOutcome::FallbackCrossFs => {
                // EXDEV (e.g., separate btrfs subvolumes or bind mounts): fall through.
            }
        }
    }

    // Copy or cross-filesystem move pipeline.
    let (completed_all, final_dst) = copy_or_cross_move_node(ctx, src, initial_dst, true)?;
    if let Some(dst) = final_dst {
        if completed_all || ctx.kind == JobKind::Copy {
            ctx.outcome.items.push(MovedRecord {
                original: src.to_path_buf(),
                moved_to: dst,
            });
        }
    }
    Ok(())
}

enum SameFsOutcome {
    Done(PathBuf),
    Skipped,
    FallbackCrossFs,
}

fn try_same_fs_move<F: FnMut(JobProgress)>(
    ctx: &mut TransferCtx<'_, F>,
    src: &Path,
    initial_dst: &Path,
    src_sym: &fs::Metadata,
) -> Result<SameFsOutcome, String> {
    match renameat2_noreplace(src, initial_dst) {
        Ok(()) => return Ok(SameFsOutcome::Done(initial_dst.to_path_buf())),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            return Ok(SameFsOutcome::FallbackCrossFs);
        }
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) || path_exists_any(initial_dst) => {
            // Route through conflict resolver below.
        }
        Err(e) => {
            return Err(format!("Cannot move {}: {e}", src.display()));
        }
    }

    let info = build_conflict_info(src, initial_dst, src_sym);
    let dest_is_dir = info.dest_is_dir;
    let src_is_dir = info.source_is_dir;
    match ctx.conflicts.resolve(info) {
        ConflictChoice::Cancel => {
            ctx.control.cancel();
            Err("Cancelled".to_string())
        }
        ConflictChoice::Skip => Ok(SameFsOutcome::Skipped),
        ConflictChoice::KeepBoth => {
            let parent = initial_dst
                .parent()
                .ok_or_else(|| "Destination has no parent folder".to_string())?;
            let name = initial_dst
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "item".to_string());
            let unique = parent.join(collision_rename(parent, &name));
            match renameat2_noreplace(src, &unique) {
                Ok(()) => Ok(SameFsOutcome::Done(unique)),
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                    Ok(SameFsOutcome::FallbackCrossFs)
                }
                Err(e) => Err(format!(
                    "Cannot move {} to {}: {e}",
                    src.display(),
                    unique.display()
                )),
            }
        }
        ConflictChoice::Overwrite => {
            if src_is_dir && dest_is_dir {
                // Merge directory into existing directory preserving unrelated children.
                let all_moved = merge_same_fs_dir(ctx, src, initial_dst)?;
                if all_moved {
                    let _ = fs::remove_dir(src);
                }
                Ok(SameFsOutcome::Done(initial_dst.to_path_buf()))
            } else if src_is_dir != dest_is_dir {
                Err(format!(
                    "Cannot replace {} with {} (file/folder mismatch)",
                    initial_dst.display(),
                    src.display()
                ))
            } else {
                fs::rename(src, initial_dst)
                    .map_err(|e| format!("Cannot replace {}: {e}", initial_dst.display()))?;
                Ok(SameFsOutcome::Done(initial_dst.to_path_buf()))
            }
        }
    }
}

fn merge_same_fs_dir<F: FnMut(JobProgress)>(
    ctx: &mut TransferCtx<'_, F>,
    src_dir: &Path,
    dst_dir: &Path,
) -> Result<bool, String> {
    let mut all_moved = true;
    let rd =
        fs::read_dir(src_dir).map_err(|e| format!("Cannot read {}: {e}", src_dir.display()))?;
    for entry in rd {
        if ctx.control.wait_if_paused_or_cancelled() {
            ctx.outcome.cancelled = true;
            return Ok(false);
        }
        let entry = entry.map_err(|e| format!("Cannot read {}: {e}", src_dir.display()))?;
        let child_src = entry.path();
        let child_dst = dst_dir.join(entry.file_name());
        let child_sym = fs::symlink_metadata(&child_src)
            .map_err(|e| format!("Cannot read {}: {e}", child_src.display()))?;
        match try_same_fs_move(ctx, &child_src, &child_dst, &child_sym)? {
            SameFsOutcome::Done(_) => {}
            SameFsOutcome::Skipped => all_moved = false,
            SameFsOutcome::FallbackCrossFs => {
                let (ok, _) = copy_or_cross_move_node(ctx, &child_src, &child_dst, false)?;
                if !ok {
                    all_moved = false;
                }
            }
        }
    }
    Ok(all_moved)
}

/// Copies (or cross-FS moves) a single node (file, symlink, or directory tree).
/// Returns `(all_children_moved_cleanly, optional_final_dst_path)`.
fn copy_or_cross_move_node<F: FnMut(JobProgress)>(
    ctx: &mut TransferCtx<'_, F>,
    src: &Path,
    initial_dst: &Path,
    is_top_level: bool,
) -> Result<(bool, Option<PathBuf>), String> {
    if ctx.control.wait_if_paused_or_cancelled() {
        ctx.outcome.cancelled = true;
        return Ok((false, None));
    }

    let src_sym =
        fs::symlink_metadata(src).map_err(|e| format!("Cannot read {}: {e}", src.display()))?;
    let ft = src_sym.file_type();

    // Skip special files (FIFO, Unix socket, char/block device) safely.
    if !ft.is_file() && !ft.is_dir() && !ft.is_symlink() {
        return Ok((false, None));
    }

    let mut dst = initial_dst.to_path_buf();
    let mut replace_existing = false;

    if path_exists_any(&dst) {
        let info = build_conflict_info(src, &dst, &src_sym);
        let dest_is_dir = info.dest_is_dir;
        match ctx.conflicts.resolve(info) {
            ConflictChoice::Cancel => {
                ctx.control.cancel();
                ctx.outcome.cancelled = true;
                return Ok((false, None));
            }
            ConflictChoice::Skip => {
                ctx.outcome.skipped += 1;
                return Ok((false, None));
            }
            ConflictChoice::KeepBoth => {
                let parent = dst
                    .parent()
                    .ok_or_else(|| "Destination has no parent folder".to_string())?;
                let name = dst
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "item".to_string());
                dst = parent.join(collision_rename(parent, &name));
            }
            ConflictChoice::Overwrite => {
                if ft.is_dir() != dest_is_dir {
                    return Err(format!(
                        "Cannot replace {} with {} (file/folder mismatch)",
                        dst.display(),
                        src.display()
                    ));
                }
                replace_existing = true;
            }
        }
    }

    if ft.is_symlink() {
        copy_symlink_atomic(src, &dst, replace_existing)?;
        if ctx.kind == JobKind::Move {
            fs::remove_file(src).map_err(|e| {
                format!("Copied symlink but failed to remove {}: {e}", src.display())
            })?;
        }
        ctx.outcome.files_done += 1;
        ctx.progress.files_done += 1;
        ctx.progress.current_item = dst
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        ctx.emit_progress();
        return Ok((true, Some(dst)));
    }

    if ft.is_file() {
        let verify_readback = ctx.kind == JobKind::Move;
        copy_file_safe(ctx, src, &dst, replace_existing, verify_readback)?;
        if ctx.control.is_cancelled() {
            ctx.outcome.cancelled = true;
            return Ok((false, None));
        }
        if ctx.kind == JobKind::Move {
            fs::remove_file(src).map_err(|e| {
                format!(
                    "Copied and verified {}, but could not remove source {}: {e}",
                    dst.display(),
                    src.display()
                )
            })?;
        }
        ctx.outcome.files_done += 1;
        ctx.progress.files_done += 1;
        ctx.emit_progress();
        return Ok((true, Some(dst)));
    }

    // Directory: create destination dir if needed, recurse into children, and remove source
    // directory bottom-up only when moving and every child moved cleanly.
    if !dst.is_dir() {
        fs::create_dir(&dst).map_err(|e| format!("Cannot create folder {}: {e}", dst.display()))?;
        let mode = src_sym.mode() & 0o7777;
        let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(mode | 0o700));
    }

    let mut all_ok = true;
    let rd = fs::read_dir(src).map_err(|e| format!("Cannot read {}: {e}", src.display()))?;
    for entry in rd {
        if ctx.control.wait_if_paused_or_cancelled() {
            ctx.outcome.cancelled = true;
            all_ok = false;
            break;
        }
        let entry = entry.map_err(|e| format!("Cannot read {}: {e}", src.display()))?;
        let child_src = entry.path();
        let child_dst = dst.join(entry.file_name());
        let (child_ok, _) = copy_or_cross_move_node(ctx, &child_src, &child_dst, false)?;
        if !child_ok {
            all_ok = false;
        }
        if ctx.control.is_cancelled() {
            break;
        }
    }

    // Preserve directory permissions (best-effort for non-POSIX mounts).
    let mode = src_sym.mode() & 0o7777;
    let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(mode));
    let _ = fsync_dir(&dst);

    if ctx.kind == JobKind::Move && all_ok && !ctx.control.is_cancelled() {
        // Bottom-up rmdir only succeeds if every child inside was moved out.
        if let Err(e) = fs::remove_dir(src) {
            if is_top_level {
                return Err(format!(
                    "Moved contents of {}, but could not remove empty folder: {e}",
                    src.display()
                ));
            }
            all_ok = false;
        }
    }

    Ok((all_ok, Some(dst)))
}

struct PartFileGuard {
    path: PathBuf,
    armed: bool,
}

impl PartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Safe single-file copy pipeline:
/// 1. Open source with `O_NOFOLLOW`, record `(size, mtime)`.
/// 2. Create hidden temp file `.infynitae-part-<pid>-<seq>` in destination folder (`O_CREAT|O_EXCL`).
/// 3. Copy in 256 KiB chunks with cancel/pause checks and streaming SHA-256 digest.
/// 4. On cross-FS move: re-fstat source to verify it was not modified mid-read.
/// 5. Preserve timestamps (`futimens`) and mode (`fchmod`), tolerating non-POSIX mount errors.
/// 6. `fsync()` the temp file.
/// 7. On cross-FS move: `POSIX_FADV_DONTNEED` + read back temp file and verify SHA-256 matches.
/// 8. Atomic publish (`renameat2(..., RENAME_NOREPLACE)` or `rename` when overwriting) + `fsync(dir)`.
/// 9. Any error or cancel before step 8 unlinks `.infynitae-part-*` via `PartFileGuard`.
fn copy_file_safe<F: FnMut(JobProgress)>(
    ctx: &mut TransferCtx<'_, F>,
    src: &Path,
    dst: &Path,
    replace_existing: bool,
    verify_readback: bool,
) -> Result<(), String> {
    let item_name = src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| src.display().to_string());
    ctx.progress.current_item = item_name;
    ctx.emit_progress();

    let mut src_file =
        open_readonly_nofollow(src).map_err(|e| format!("Cannot open {}: {e}", src.display()))?;
    let src_meta = src_file
        .metadata()
        .map_err(|e| format!("Cannot inspect {}: {e}", src.display()))?;
    let initial_size = src_meta.len();
    let initial_mtime = (src_meta.mtime(), src_meta.mtime_nsec());

    let dst_parent = dst
        .parent()
        .ok_or_else(|| format!("Invalid destination path: {}", dst.display()))?;
    let (part_path, mut dst_file) = create_part_file(dst_parent).map_err(|e| {
        format!(
            "Cannot create temporary file in {}: {e}",
            dst_parent.display()
        )
    })?;
    let mut guard = PartFileGuard::new(part_path.clone());

    let mut buf = vec![0u8; COPY_CHUNK_BYTES];
    let mut src_hasher = Sha256::new();
    let mut total_written: u64 = 0;

    loop {
        if ctx.control.wait_if_paused_or_cancelled() {
            return Ok(());
        }
        let n = src_file
            .read(&mut buf)
            .map_err(|e| format!("Read error on {}: {e}", src.display()))?;
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        if verify_readback {
            src_hasher.update(slice);
        }
        dst_file
            .write_all(slice)
            .map_err(|e| format!("Write error on {}: {e}", dst.display()))?;
        total_written = total_written.saturating_add(n as u64);
        ctx.progress.bytes_done = ctx.progress.bytes_done.saturating_add(n as u64);
        ctx.emit_progress();
    }

    // For cross-FS moves, refuse to proceed if the source changed while being copied.
    if verify_readback {
        let after_meta = src_file
            .metadata()
            .map_err(|e| format!("Cannot re-stat {}: {e}", src.display()))?;
        if total_written != initial_size
            || after_meta.len() != initial_size
            || (after_meta.mtime(), after_meta.mtime_nsec()) != initial_mtime
        {
            return Err(format!(
                "Source {} changed while moving; original kept untouched",
                src.display()
            ));
        }
    }

    // Preserve mode and timestamps (best-effort on FAT/exFAT/NTFS mounts).
    preserve_fd_metadata(dst_file.as_raw_fd(), &src_meta);

    // Flush data and metadata to storage before publish or source unlink.
    dst_file
        .sync_all()
        .map_err(|e| format!("Failed to flush {}: {e}", dst.display()))?;

    // Cross-drive move read-back SHA-256 verification.
    if verify_readback {
        let expected = src_hasher.finalize();
        // Ask the kernel to drop page cache so verification reads back from storage.
        unsafe {
            libc::posix_fadvise(dst_file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
        }
        dst_file
            .seek(SeekFrom::Start(0))
            .map_err(|e| format!("Verify seek failed on {}: {e}", dst.display()))?;
        let mut verify_hasher = Sha256::new();
        let mut read_back: u64 = 0;
        loop {
            if ctx.control.wait_if_paused_or_cancelled() {
                return Ok(());
            }
            let n = dst_file
                .read(&mut buf)
                .map_err(|e| format!("Verify read failed on {}: {e}", dst.display()))?;
            if n == 0 {
                break;
            }
            verify_hasher.update(&buf[..n]);
            read_back = read_back.saturating_add(n as u64);
        }
        let actual = verify_hasher.finalize();
        if read_back != total_written || actual != expected {
            return Err(format!(
                "Verification mismatch on {}; original {} kept untouched",
                dst.display(),
                src.display()
            ));
        }
    }

    drop(dst_file);

    // Atomic publish into final name.
    if replace_existing {
        fs::rename(&part_path, dst)
            .map_err(|e| format!("Cannot replace {}: {e}", dst.display()))?;
    } else {
        renameat2_noreplace(&part_path, dst)
            .map_err(|e| format!("Cannot publish {}: {e}", dst.display()))?;
    }
    guard.disarm();
    let _ = fsync_dir(dst_parent);
    Ok(())
}

fn copy_symlink_atomic(src: &Path, dst: &Path, replace_existing: bool) -> Result<(), String> {
    let target =
        fs::read_link(src).map_err(|e| format!("Cannot read symlink {}: {e}", src.display()))?;
    let parent = dst
        .parent()
        .ok_or_else(|| format!("Invalid destination path: {}", dst.display()))?;
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".infynitae-part-{}-{seq}", std::process::id()));
    std::os::unix::fs::symlink(&target, &tmp)
        .map_err(|e| format!("Cannot create symlink at {}: {e}", dst.display()))?;
    let mut guard = PartFileGuard::new(tmp.clone());
    let res = if replace_existing {
        fs::rename(&tmp, dst)
    } else {
        renameat2_noreplace(&tmp, dst)
    };
    res.map_err(|e| format!("Cannot publish symlink {}: {e}", dst.display()))?;
    guard.disarm();
    let _ = fsync_dir(parent);
    Ok(())
}

fn build_conflict_info(src: &Path, dst: &Path, src_sym: &fs::Metadata) -> ConflictInfo {
    let dst_sym = fs::symlink_metadata(dst).ok();
    let src_mtime = src_sym
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);
    let dst_mtime = dst_sym
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);
    ConflictInfo {
        source: src.to_path_buf(),
        destination: dst.to_path_buf(),
        source_is_dir: src_sym.is_dir(),
        dest_is_dir: dst_sym.as_ref().is_some_and(|m| m.is_dir()),
        source_size: if src_sym.is_dir() { 0 } else { src_sym.len() },
        dest_size: dst_sym
            .as_ref()
            .map_or(0, |m| if m.is_dir() { 0 } else { m.len() }),
        source_mtime: src_mtime,
        dest_mtime: dst_mtime,
    }
}

/// Returns `true` when `dst_dir` is the same directory as `src` or lies inside `src` (including
/// via symlinks or bind mounts) by walking `(st_dev, st_ino)` ancestors up to `/`.
pub fn is_same_or_descendant(src: &Path, dst_dir: &Path) -> io::Result<bool> {
    let src_meta = fs::metadata(src)?;
    let target_id = (src_meta.dev(), src_meta.ino());

    // Walk both the lexical path and the canonical path so symlinked ancestors are caught.
    for start in [Some(dst_dir.to_path_buf()), fs::canonicalize(dst_dir).ok()]
        .into_iter()
        .flatten()
    {
        let mut cur: Option<&Path> = Some(start.as_path());
        let mut depth = 0usize;
        while let Some(p) = cur {
            if let Ok(m) = fs::metadata(p) {
                if (m.dev(), m.ino()) == target_id {
                    return Ok(true);
                }
            }
            depth += 1;
            if depth > 4096 {
                break;
            }
            cur = p.parent();
        }
    }
    Ok(false)
}

fn same_inode_path(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::symlink_metadata(a), fs::symlink_metadata(b)) else {
        return false;
    };
    ma.dev() == mb.dev() && ma.ino() == mb.ino()
}

/// Detects whether `path` resides on FAT32 (`MSDOS_SUPER_MAGIC`) or exFAT (`EXFAT_SUPER_MAGIC`)
/// via Linux `statfs`.
pub fn detect_dest_fs_kind(path: &Path) -> DestFsKind {
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return DestFsKind::Other;
    };
    let mut stat = MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::statfs(c_path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return DestFsKind::Other;
    }
    let stat = unsafe { stat.assume_init() };
    DestFsKind::from_fs_magic(stat.f_type as u64)
}

pub fn is_fat_forbidden_char(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\') || (c as u32) < 0x20
}

/// Returns the deduplicated list of FAT32/exFAT-forbidden characters present in `name`.
pub fn fat_forbidden_chars(name: &str) -> Vec<char> {
    let mut found = Vec::new();
    for c in name.chars() {
        if is_fat_forbidden_char(c) && !found.contains(&c) {
            found.push(c);
        }
    }
    found
}

/// Produces a FAT32/exFAT-safe filename suggestion by replacing forbidden characters with `_`
/// and stripping trailing spaces/dots.
pub fn sanitize_fat_filename(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| if is_fat_forbidden_char(c) { '_' } else { c })
        .collect();
    while out.ends_with(' ') || out.ends_with('.') {
        out.pop();
    }
    if out.is_empty() {
        "_".to_string()
    } else {
        out
    }
}

/// Checks one filename against FAT32/exFAT restrictions and returns an actionable error with a
/// sanitised suggestion if forbidden characters or trailing dots/spaces are present.
pub fn check_fat_entry_name(name: &str, fs_kind: DestFsKind) -> Result<(), String> {
    if fs_kind == DestFsKind::Other {
        return Ok(());
    }
    let bad = fat_forbidden_chars(name);
    if !bad.is_empty() {
        let listed = bad
            .iter()
            .map(|&c| {
                if (c as u32) < 0x20 {
                    format!("0x{:02x}", c as u32)
                } else {
                    c.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let noun = if bad.len() == 1 {
            "character"
        } else {
            "characters"
        };
        let suggested = sanitize_fat_filename(name);
        return Err(format!(
            "Cannot write \"{name}\" to {}: filename contains forbidden {noun} ({listed}). Rename it to \"{suggested}\" first.",
            fs_kind.label()
        ));
    }
    if name.ends_with(' ') || name.ends_with('.') {
        let suggested = sanitize_fat_filename(name);
        return Err(format!(
            "Cannot write \"{name}\" to {}: filename cannot end with a space or dot. Rename it to \"{suggested}\" first.",
            fs_kind.label()
        ));
    }
    Ok(())
}

/// Rejects files `>= 4 GiB` onto FAT32 before writing a byte.
pub fn check_fat32_file_size(
    name: &str,
    size_bytes: u64,
    kind: JobKind,
    fs_kind: DestFsKind,
) -> Result<(), String> {
    if fs_kind == DestFsKind::Fat32 && size_bytes >= FAT32_SIZE_LIMIT_BYTES {
        let verb = match kind {
            JobKind::Copy => "copy",
            JobKind::Move => "move",
        };
        return Err(format!(
            "Cannot {verb} \"{name}\" ({}) to a FAT32 drive (4 GB file size limit). Format the drive as exFAT or split the file.",
            crate::fs_list::format_size(size_bytes)
        ));
    }
    Ok(())
}

/// Walks source trees without following symlinks to validate FAT32 file sizes and FAT32/exFAT
/// filenames before writing any bytes to the destination.
pub fn preflight_dest_fs(
    sources: &[PathBuf],
    kind: JobKind,
    fs_kind: DestFsKind,
) -> Result<(), String> {
    if fs_kind == DestFsKind::Other {
        return Ok(());
    }
    for src in sources {
        preflight_dest_fs_node(src, kind, fs_kind)?;
    }
    Ok(())
}

fn preflight_dest_fs_node(path: &Path, kind: JobKind, fs_kind: DestFsKind) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !name.is_empty() {
        check_fat_entry_name(&name, fs_kind)?;
    }
    let ft = meta.file_type();
    if ft.is_file() {
        check_fat32_file_size(&name, meta.len(), kind, fs_kind)?;
        return Ok(());
    }
    if ft.is_dir() {
        let rd = fs::read_dir(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        for entry in rd {
            let entry = entry.map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
            preflight_dest_fs_node(&entry.path(), kind, fs_kind)?;
        }
    }
    Ok(())
}

/// Validates a single entry name (non-empty, not `.` or `..`, no `/` or NUL).
pub fn validate_entry_name(raw: &str) -> Result<&str, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("Enter a name".to_string());
    }
    if name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err("Name cannot contain '/' or be '.' / '..'".to_string());
    }
    Ok(name)
}

/// Atomically renames `src` to `new_name` in its parent directory without overwriting an existing
/// sibling.
pub fn rename_entry(src: &Path, new_name: &str) -> Result<RenameResult, String> {
    let name = validate_entry_name(new_name)?;
    let parent = src
        .parent()
        .ok_or_else(|| "Cannot rename root directory".to_string())?;
    check_fat_entry_name(name, detect_dest_fs_kind(parent))?;
    let dst = parent.join(name);
    if src == dst {
        let meta = fs::symlink_metadata(src)
            .map_err(|e| format!("Cannot inspect {}: {e}", src.display()))?;
        return Ok(RenameResult {
            from: src.to_path_buf(),
            to: dst,
            dev: meta.dev(),
            ino: meta.ino(),
        });
    }
    let meta =
        fs::symlink_metadata(src).map_err(|e| format!("Cannot inspect {}: {e}", src.display()))?;
    match renameat2_noreplace(src, &dst) {
        Ok(()) => {
            let _ = fsync_dir(parent);
            Ok(RenameResult {
                from: src.to_path_buf(),
                to: dst,
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) || path_exists_any(&dst) => {
            Err(format!("\"{name}\" already exists"))
        }
        Err(e) => Err(format!("Cannot rename: {e}")),
    }
}

pub fn create_dir(parent: &Path, raw_name: &str) -> Result<PathBuf, String> {
    let name = validate_entry_name(raw_name)?;
    check_fat_entry_name(name, detect_dest_fs_kind(parent))?;
    let target = parent.join(name);
    fs::create_dir(&target).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            format!("\"{name}\" already exists")
        } else {
            format!("Cannot create folder: {e}")
        }
    })?;
    let _ = fsync_dir(parent);
    Ok(target)
}

pub fn create_empty_file(parent: &Path, raw_name: &str) -> Result<PathBuf, String> {
    let name = validate_entry_name(raw_name)?;
    check_fat_entry_name(name, detect_dest_fs_kind(parent))?;
    let target = parent.join(name);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                format!("\"{name}\" already exists")
            } else {
                format!("Cannot create file: {e}")
            }
        })?;
    let _ = fsync_dir(parent);
    Ok(target)
}

pub fn delete_permanently(paths: &[PathBuf]) -> Result<usize, String> {
    let mut removed = 0usize;
    for path in paths {
        let meta = fs::symlink_metadata(path)
            .map_err(|e| format!("Cannot delete {}: {e}", path.display()))?;
        if meta.file_type().is_dir() {
            fs::remove_dir_all(path)
                .map_err(|e| format!("Cannot delete folder {}: {e}", path.display()))?;
        } else {
            fs::remove_file(path).map_err(|e| format!("Cannot delete {}: {e}", path.display()))?;
        }
        removed += 1;
    }
    Ok(removed)
}

/// Inspects metadata and recursive hardlink-deduplicated size for the Properties summary card.
pub fn inspect_properties(path: &Path, mime_db: &MimeDb) -> Result<PropertiesInfo, String> {
    let sym = fs::symlink_metadata(path)
        .map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
    let is_symlink = sym.file_type().is_symlink();
    let symlink_target = if is_symlink {
        fs::read_link(path).ok()
    } else {
        None
    };
    let meta = if is_symlink {
        fs::metadata(path).unwrap_or(sym)
    } else {
        sym
    };
    let is_dir = meta.is_dir();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let parent = path
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "/".to_string());
    let mime = if is_dir {
        "inode/directory".to_string()
    } else {
        mime_db.guess_mime(&name)
    };
    let type_label = if is_symlink && symlink_target.is_some() {
        format!("Link to {}", plain_type_name(&mime, is_dir))
    } else {
        plain_type_name(&mime, is_dir)
    };
    let modified_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);
    let mode = meta.mode() & 0o7777;
    let executable = !is_dir && (mode & 0o111) != 0;

    let (size_bytes, item_count) = if is_dir && !is_symlink {
        let (sz, count, capped) = dir_size_dedup(path, MAX_PROPERTIES_WALK);
        (sz, Some((count, capped)))
    } else {
        (meta.len(), None)
    };

    Ok(PropertiesInfo {
        name,
        path: path.to_path_buf(),
        parent,
        type_label,
        is_dir,
        is_symlink,
        symlink_target,
        size_bytes,
        item_count,
        modified_secs,
        permissions_mode: mode,
        permissions_text: format_permissions(mode),
        executable,
    })
}

fn dir_size_dedup(root: &Path, cap: usize) -> (u64, usize, bool) {
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();
    let mut stack = vec![root.to_path_buf()];
    let mut total_bytes = 0u64;
    let mut count = 0usize;
    let mut capped = false;

    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for item in rd.flatten() {
            count += 1;
            if count > cap {
                capped = true;
                return (total_bytes, cap, capped);
            }
            let p = item.path();
            let Ok(m) = fs::symlink_metadata(&p) else {
                continue;
            };
            if m.file_type().is_dir() {
                stack.push(p);
            } else if m.file_type().is_file() {
                if seen_inodes.insert((m.dev(), m.ino())) {
                    total_bytes = total_bytes.saturating_add(m.len());
                }
            } else {
                total_bytes = total_bytes.saturating_add(m.len());
            }
        }
    }
    (total_bytes, count, capped)
}

pub fn format_permissions(mode: u32) -> String {
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    let mut s = String::with_capacity(16);
    for (mask, ch) in bits {
        s.push(if (mode & mask) != 0 { ch } else { '-' });
    }
    s.push_str(&format!(" ({:03o})", mode & 0o777));
    s
}

/* ---- Linux syscall helpers ---- */

pub fn renameat2_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    let c_from = path_to_cstring(from)?;
    let c_to = path_to_cstring(to)?;
    let res = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            c_from.as_ptr(),
            libc::AT_FDCWD,
            c_to.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if res == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL)) {
        if path_exists_any(to) {
            return Err(io::Error::from_raw_os_error(libc::EEXIST));
        }
        return fs::rename(from, to);
    }
    Err(err)
}

pub fn fsync_dir(dir: &Path) -> io::Result<()> {
    let c_dir = path_to_cstring(dir)?;
    let fd = unsafe {
        libc::open(
            c_dir.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let res = unsafe { libc::fsync(fd) };
    let err = if res < 0 {
        Some(io::Error::last_os_error())
    } else {
        None
    };
    unsafe {
        libc::close(fd);
    }
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn open_readonly_nofollow(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

fn create_part_file(dest_dir: &Path) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dest_dir.join(format!(".infynitae-part-{pid}-{seq}"));
        let c_path = path_to_cstring(&path)?;
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd >= 0 {
            let file = unsafe { File::from_raw_fd(fd) };
            return Ok((path, file));
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EEXIST) {
            return Err(err);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate temporary file name",
    ))
}

fn preserve_fd_metadata(fd: libc::c_int, src_meta: &fs::Metadata) {
    let mode = (src_meta.mode() & 0o7777) as libc::mode_t;
    unsafe {
        // Best-effort: FAT/exFAT/NTFS return EPERM/EINVAL/ENOTSUP and do not store POSIX mode bits.
        let _ = libc::fchmod(fd, mode);
        let times = [
            libc::timespec {
                tv_sec: src_meta.atime(),
                tv_nsec: src_meta.atime_nsec(),
            },
            libc::timespec {
                tv_sec: src_meta.mtime(),
                tv_nsec: src_meta.mtime_nsec(),
            },
        ];
        let _ = libc::futimens(fd, times.as_ptr());
    }
}

fn statvfs_info(path: &Path) -> Option<(u64, u64)> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    let stat = unsafe { stat.assume_init() };
    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize
    } else {
        stat.f_bsize
    };
    let avail = stat.f_bavail.saturating_mul(frsize);
    Some((frsize, avail))
}

fn path_to_cstring(p: &Path) -> io::Result<CString> {
    let bytes = OsStr::as_bytes(p.as_os_str());
    CString::new(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))
}

/* ---- Pure-Rust FIPS 180-4 SHA-256 (avoids pulling an extra crate for move verification) ---- */

pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];

        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static TEST_ID: AtomicUsize = AtomicUsize::new(1);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "infynitae-files-ops-{label}-{}-{id}",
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

    fn hex(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        let empty = Sha256::new().finalize();
        assert_eq!(
            hex(&empty),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let mut h = Sha256::new();
        h.update(b"abc");
        assert_eq!(
            hex(&h.finalize()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let mut h2 = Sha256::new();
        h2.update(b"abcdbcdecdefdefgefghfghighijhijk");
        h2.update(b"ijkljklmklmnlmnomnopnopq");
        assert_eq!(
            hex(&h2.finalize()),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn copy_single_file_and_recursive_dir_preserving_symlinks() {
        let root = TestDir::new("copy-tree");
        let src = root.path().join("src");
        let dst = root.path().join("dst");
        fs::create_dir_all(src.join("nested/empty")).unwrap();
        fs::create_dir_all(&dst).unwrap();

        let single = src.join("hello.txt");
        fs::write(&single, b"hello world").unwrap();
        fs::write(src.join("nested/data.bin"), vec![42u8; 4096]).unwrap();
        std::os::unix::fs::symlink("/nonexistent/target", src.join("nested/dangling")).unwrap();

        // Single file copy.
        let ctrl = JobControl::new();
        let mut updates = 0usize;
        let out = run_job_sync(
            JobSpec {
                id: 1,
                kind: JobKind::Copy,
                sources: vec![single.clone()],
                dest_dir: dst.clone(),
                force_cross_fs: false,
                dest_fs_override: None,
            },
            &ctrl,
            ConflictPolicy::Fixed(ConflictChoice::Skip),
            |_| updates += 1,
        );
        assert!(out.error.is_none());
        assert!(!out.cancelled);
        assert_eq!(out.files_done, 1);
        assert!(updates >= 2);
        assert_eq!(fs::read(dst.join("hello.txt")).unwrap(), b"hello world");
        assert!(single.exists());

        // Recursive directory copy with symlink and empty subfolder.
        let out2 = run_job_sync(
            JobSpec {
                id: 2,
                kind: JobKind::Copy,
                sources: vec![src.join("nested")],
                dest_dir: dst.clone(),
                force_cross_fs: false,
                dest_fs_override: None,
            },
            &ctrl,
            ConflictPolicy::Fixed(ConflictChoice::Skip),
            |_| {},
        );
        assert!(out2.error.is_none());
        assert_eq!(out2.files_done, 2); // data.bin + dangling symlink
        assert!(dst.join("nested/empty").is_dir());
        assert_eq!(
            fs::read(dst.join("nested/data.bin")).unwrap(),
            vec![42u8; 4096]
        );
        let link_meta = fs::symlink_metadata(dst.join("nested/dangling")).unwrap();
        assert!(link_meta.file_type().is_symlink());
        assert_eq!(
            fs::read_link(dst.join("nested/dangling")).unwrap(),
            PathBuf::from("/nonexistent/target")
        );
    }

    #[test]
    fn rejects_copy_or_move_into_self_or_descendant_including_symlink() {
        let root = TestDir::new("self-desc");
        let a = root.path().join("a");
        let sub = a.join("sub");
        let link = root.path().join("link_to_a");
        fs::create_dir_all(&sub).unwrap();
        std::os::unix::fs::symlink(&a, &link).unwrap();

        let ctrl = JobControl::new();
        for (kind, dest) in [
            (JobKind::Copy, a.clone()),
            (JobKind::Copy, sub.clone()),
            (JobKind::Move, sub.clone()),
            (JobKind::Copy, link.join("sub")),
        ] {
            let out = run_job_sync(
                JobSpec {
                    id: 1,
                    kind,
                    sources: vec![a.clone()],
                    dest_dir: dest,
                    force_cross_fs: false,
                    dest_fs_override: None,
                },
                &ctrl,
                ConflictPolicy::Fixed(ConflictChoice::KeepBoth),
                |_| {},
            );
            assert!(
                out.error
                    .as_deref()
                    .is_some_and(|e| e.contains("into itself")),
                "expected self-descendant rejection, got: {:?}",
                out.error
            );
        }
    }

    #[test]
    fn conflict_policies_keep_both_overwrite_and_skip() {
        let root = TestDir::new("conflicts");
        let src_dir = root.path().join("src");
        let dst_dir = root.path().join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        let src_file = src_dir.join("note.txt");
        let dst_file = dst_dir.join("note.txt");
        fs::write(&src_file, b"incoming").unwrap();
        fs::write(&dst_file, b"existing").unwrap();

        let ctrl = JobControl::new();

        // Skip keeps existing untouched.
        let out_skip = run_job_sync(
            JobSpec {
                id: 1,
                kind: JobKind::Copy,
                sources: vec![src_file.clone()],
                dest_dir: dst_dir.clone(),
                force_cross_fs: false,
                dest_fs_override: None,
            },
            &ctrl,
            ConflictPolicy::Fixed(ConflictChoice::Skip),
            |_| {},
        );
        assert!(out_skip.error.is_none());
        assert_eq!(out_skip.skipped, 1);
        assert_eq!(fs::read(&dst_file).unwrap(), b"existing");

        // KeepBoth writes "note (2).txt" and preserves original.
        let out_both = run_job_sync(
            JobSpec {
                id: 2,
                kind: JobKind::Copy,
                sources: vec![src_file.clone()],
                dest_dir: dst_dir.clone(),
                force_cross_fs: false,
                dest_fs_override: None,
            },
            &ctrl,
            ConflictPolicy::Fixed(ConflictChoice::KeepBoth),
            |_| {},
        );
        assert!(out_both.error.is_none());
        assert_eq!(fs::read(&dst_file).unwrap(), b"existing");
        assert_eq!(fs::read(dst_dir.join("note (2).txt")).unwrap(), b"incoming");

        // Overwrite atomically replaces existing content.
        let out_over = run_job_sync(
            JobSpec {
                id: 3,
                kind: JobKind::Copy,
                sources: vec![src_file.clone()],
                dest_dir: dst_dir.clone(),
                force_cross_fs: false,
                dest_fs_override: None,
            },
            &ctrl,
            ConflictPolicy::Fixed(ConflictChoice::Overwrite),
            |_| {},
        );
        assert!(out_over.error.is_none());
        assert_eq!(fs::read(&dst_file).unwrap(), b"incoming");
    }

    #[test]
    fn cancellation_mid_copy_cleans_up_part_file_and_keeps_source() {
        let root = TestDir::new("cancel");
        let src_dir = root.path().join("src");
        let dst_dir = root.path().join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        let big = src_dir.join("big.bin");
        // Multiple chunks (> 256 KiB * 4 = 1 MiB) so cancel fires mid-transfer.
        fs::write(&big, vec![0xABu8; COPY_CHUNK_BYTES * 5]).unwrap();

        let ctrl = JobControl::new();
        let ctrl_cb = ctrl.clone();
        let out = run_job_sync(
            JobSpec {
                id: 1,
                kind: JobKind::Copy,
                sources: vec![big.clone()],
                dest_dir: dst_dir.clone(),
                force_cross_fs: false,
                dest_fs_override: None,
            },
            &ctrl,
            ConflictPolicy::Fixed(ConflictChoice::Overwrite),
            move |p| {
                if p.bytes_done >= COPY_CHUNK_BYTES as u64 {
                    ctrl_cb.cancel();
                }
            },
        );
        assert!(out.cancelled);
        assert!(big.exists());
        assert!(!dst_dir.join("big.bin").exists());
        // No leftover .infynitae-part-* file in dst_dir.
        let leftovers: Vec<_> = fs::read_dir(&dst_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    #[test]
    fn same_fs_move_preserves_inode_and_cross_dir_rename_works() {
        let root = TestDir::new("same-fs-move");
        let a = root.path().join("a");
        let b = root.path().join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();

        let f = a.join("track.flac");
        fs::write(&f, b"audio-bytes").unwrap();
        let orig_ino = fs::symlink_metadata(&f).unwrap().ino();

        // Rename inside same directory refuses collision and updates name.
        fs::write(a.join("taken.flac"), b"other").unwrap();
        assert!(rename_entry(&f, "taken.flac").is_err());
        let renamed = rename_entry(&f, "song.flac").unwrap();
        assert_eq!(renamed.ino, orig_ino);
        assert!(!f.exists());
        assert!(renamed.to.exists());

        // Same-FS move across directories preserves inode (atomic rename, zero copy).
        let ctrl = JobControl::new();
        let out = run_job_sync(
            JobSpec {
                id: 1,
                kind: JobKind::Move,
                sources: vec![renamed.to.clone()],
                dest_dir: b.clone(),
                force_cross_fs: false,
                dest_fs_override: None,
            },
            &ctrl,
            ConflictPolicy::Fixed(ConflictChoice::Skip),
            |_| {},
        );
        assert!(out.error.is_none());
        assert_eq!(out.items.len(), 1);
        let moved = b.join("song.flac");
        assert!(!renamed.to.exists());
        assert_eq!(fs::symlink_metadata(&moved).unwrap().ino(), orig_ino);
    }

    #[test]
    fn forced_cross_fs_move_verifies_sha256_and_removes_source_tree() {
        let root = TestDir::new("cross-fs-move");
        let src_folder = root.path().join("album");
        let dst = root.path().join("dest");
        fs::create_dir_all(src_folder.join("cd1")).unwrap();
        fs::create_dir_all(&dst).unwrap();

        let payload = vec![0x5Au8; COPY_CHUNK_BYTES + 1234];
        fs::write(src_folder.join("cd1/01.flac"), &payload).unwrap();

        let ctrl = JobControl::new();
        let out = run_job_sync(
            JobSpec {
                id: 9,
                kind: JobKind::Move,
                sources: vec![src_folder.clone()],
                dest_dir: dst.clone(),
                force_cross_fs: true,
                dest_fs_override: None,
            },
            &ctrl,
            ConflictPolicy::Fixed(ConflictChoice::Overwrite),
            |_| {},
        );
        assert!(out.error.is_none(), "unexpected error: {:?}", out.error);
        assert!(
            !src_folder.exists(),
            "source folder should be removed after verified cross-FS move"
        );
        assert_eq!(fs::read(dst.join("album/cd1/01.flac")).unwrap(), payload);
        // No leftover part files.
        let has_part = fs::read_dir(dst.join("album/cd1"))
            .unwrap()
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".infynitae-part-")
            });
        assert!(!has_part);
    }

    #[test]
    fn create_dir_empty_file_and_properties_inspect() {
        let root = TestDir::new("props");
        let sub = create_dir(root.path(), "Docs").unwrap();
        assert!(sub.is_dir());
        assert!(create_dir(root.path(), "Docs").is_err());

        let file = create_empty_file(&sub, "notes.txt").unwrap();
        assert!(file.is_file());
        assert_eq!(fs::metadata(&file).unwrap().len(), 0);
        assert!(create_empty_file(&sub, "notes.txt").is_err());
        fs::write(&file, b"hello").unwrap();

        let db = MimeDb::default();
        let info = inspect_properties(&sub, &db).unwrap();
        assert!(info.is_dir);
        assert_eq!(info.size_bytes, 5);
        assert_eq!(info.item_count, Some((1, false)));

        let finfo = inspect_properties(&file, &db).unwrap();
        assert!(!finfo.is_dir);
        assert_eq!(finfo.size_bytes, 5);
        assert_eq!(finfo.type_label, "Plain text");
    }

    #[test]
    fn spawn_job_handles_interactive_conflict_with_apply_to_all() {
        let root = TestDir::new("spawn-conflict");
        let src = root.path().join("src");
        let dst = root.path().join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();

        let s1 = src.join("a.txt");
        let s2 = src.join("b.txt");
        fs::write(&s1, b"new-a").unwrap();
        fs::write(&s2, b"new-b").unwrap();
        fs::write(dst.join("a.txt"), b"old-a").unwrap();
        fs::write(dst.join("b.txt"), b"old-b").unwrap();

        let (tx, rx) = mpsc::channel();
        let _ctrl = spawn_job(
            JobSpec {
                id: 7,
                kind: JobKind::Copy,
                sources: vec![s1, s2],
                dest_dir: dst.clone(),
                force_cross_fs: false,
                dest_fs_override: None,
            },
            move |ev| {
                let _ = tx.send(ev);
            },
        );

        let mut conflict_prompts = 0usize;
        let mut finished = None;
        while let Ok(ev) = rx.recv() {
            match ev {
                JobEvent::Conflict { reply, .. } => {
                    conflict_prompts += 1;
                    let _ = reply.send(ConflictAnswer {
                        choice: ConflictChoice::KeepBoth,
                        apply_to_all: true,
                    });
                }
                JobEvent::Progress { .. } => {}
                JobEvent::Finished(out) => {
                    finished = Some(out);
                    break;
                }
            }
        }
        let out = finished.expect("job finished");
        assert!(out.error.is_none());
        // Apply-to-all answers both collisions with a single prompt.
        assert_eq!(conflict_prompts, 1);
        assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"old-a");
        assert_eq!(fs::read(dst.join("a (2).txt")).unwrap(), b"new-a");
        assert_eq!(fs::read(dst.join("b.txt")).unwrap(), b"old-b");
        assert_eq!(fs::read(dst.join("b (2).txt")).unwrap(), b"new-b");
    }

    #[test]
    fn fat32_preflight_rejects_4gib_files_before_writing_and_allows_exfat() {
        assert_eq!(
            DestFsKind::from_fs_magic(MSDOS_SUPER_MAGIC),
            DestFsKind::Fat32
        );
        assert_eq!(
            DestFsKind::from_fs_magic(EXFAT_SUPER_MAGIC),
            DestFsKind::ExFat
        );
        assert_eq!(DestFsKind::from_fs_magic(0xef53), DestFsKind::Other);

        // Exact boundary: 4 GiB - 1 is valid on FAT32; 4 GiB is rejected on FAT32 and allowed on exFAT.
        assert!(check_fat32_file_size(
            "ok.bin",
            FAT32_SIZE_LIMIT_BYTES - 1,
            JobKind::Copy,
            DestFsKind::Fat32
        )
        .is_ok());
        let err = check_fat32_file_size(
            "huge.iso",
            FAT32_SIZE_LIMIT_BYTES,
            JobKind::Copy,
            DestFsKind::Fat32,
        )
        .unwrap_err();
        assert!(err.contains("FAT32"), "missing FAT32 in: {err}");
        assert!(err.contains("4 GB"), "missing 4 GB limit in: {err}");
        assert!(
            err.contains("exFAT"),
            "missing actionable exFAT advice in: {err}"
        );
        assert!(check_fat32_file_size(
            "huge.iso",
            FAT32_SIZE_LIMIT_BYTES,
            JobKind::Copy,
            DestFsKind::ExFat
        )
        .is_ok());

        // Real sparse 4 GiB file inside a folder with a sibling small file: run_job_sync must fail
        // before creating any folder or writing a single byte to dst.
        let root = TestDir::new("fat32-4gib");
        let src_dir = root.path().join("bundle");
        let dst_dir = root.path().join("usb_fat32");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(src_dir.join("readme.txt"), b"hello").unwrap();
        let big = src_dir.join("movie.mkv");
        let f = File::create(&big).unwrap();
        f.set_len(FAT32_SIZE_LIMIT_BYTES).unwrap();
        drop(f);

        let ctrl = JobControl::new();
        let out = run_job_sync(
            JobSpec {
                id: 1,
                kind: JobKind::Copy,
                sources: vec![src_dir],
                dest_dir: dst_dir.clone(),
                force_cross_fs: false,
                dest_fs_override: Some(DestFsKind::Fat32),
            },
            &ctrl,
            ConflictPolicy::Fixed(ConflictChoice::Overwrite),
            |_| {},
        );
        let msg = out.error.expect("expected FAT32 4 GiB pre-flight error");
        assert!(msg.contains("movie.mkv"));
        assert!(msg.contains("FAT32"));
        assert_eq!(out.files_done, 0);
        // Zero bytes or entries created in destination.
        assert_eq!(fs::read_dir(&dst_dir).unwrap().count(), 0);
    }

    #[test]
    fn fat32_and_exfat_preflight_detect_forbidden_chars_and_suggest_sanitized_name() {
        let all_forbidden = "a<b>c:d\"e|f?g*h.txt";
        assert_eq!(
            fat_forbidden_chars(all_forbidden),
            vec!['<', '>', ':', '"', '|', '?', '*']
        );
        assert_eq!(sanitize_fat_filename(all_forbidden), "a_b_c_d_e_f_g_h.txt");
        assert_eq!(sanitize_fat_filename("trailing. "), "trailing");

        let root = TestDir::new("fat-chars");
        let src_dir = root.path().join("src");
        let dst_dir = root.path().join("dst");
        fs::create_dir_all(src_dir.join("sub")).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();
        fs::write(src_dir.join("sub/report:2026?.txt"), b"data").unwrap();

        let ctrl = JobControl::new();
        for fs_kind in [DestFsKind::Fat32, DestFsKind::ExFat] {
            let out = run_job_sync(
                JobSpec {
                    id: 1,
                    kind: JobKind::Copy,
                    sources: vec![src_dir.join("sub")],
                    dest_dir: dst_dir.clone(),
                    force_cross_fs: false,
                    dest_fs_override: Some(fs_kind),
                },
                &ctrl,
                ConflictPolicy::Fixed(ConflictChoice::Overwrite),
                |_| {},
            );
            let msg = out.error.expect("expected forbidden-char error");
            assert!(msg.contains("report:2026?.txt"), "msg: {msg}");
            assert!(
                msg.contains("report_2026_.txt"),
                "missing suggestion in: {msg}"
            );
            assert!(msg.contains(fs_kind.label()), "missing fs label in: {msg}");
            assert_eq!(out.files_done, 0);
            assert_eq!(fs::read_dir(&dst_dir).unwrap().count(), 0);
        }

        // Same file copies cleanly on POSIX filesystems (DestFsKind::Other).
        let out_ok = run_job_sync(
            JobSpec {
                id: 2,
                kind: JobKind::Copy,
                sources: vec![src_dir.join("sub")],
                dest_dir: dst_dir.clone(),
                force_cross_fs: false,
                dest_fs_override: Some(DestFsKind::Other),
            },
            &ctrl,
            ConflictPolicy::Fixed(ConflictChoice::Overwrite),
            |_| {},
        );
        assert!(out_ok.error.is_none());
        assert_eq!(
            fs::read(dst_dir.join("sub/report:2026?.txt")).unwrap(),
            b"data"
        );
        // Live statfs call on temp dir completes without error.
        let _ = detect_dest_fs_kind(root.path());
    }
}
