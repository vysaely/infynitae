//! Global `plocate` search worker for standalone file manager mode: bounded NUL-delimited
//! result parsing, immediate cancellation of in-flight `plocate` child processes on new keystrokes,
//! and graceful reporting when `plocate` is absent or its database is unavailable.
//! Carries no Wayland or Cairo dependency.

use crate::fs_list::{shorten_home, FileEntry};
use crate::manager::launch::{find_executable, system_search_dirs};
use crate::mime::MimeDb;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::UNIX_EPOCH;

pub const DEFAULT_SEARCH_LIMIT: usize = 200;
const MAX_PLOCATE_STDOUT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PLOCATE_STDERR_BYTES: u64 = 16 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchScope {
    #[default]
    Folder,
    All,
}

#[derive(Clone, Debug)]
pub struct SearchResult {
    pub entries: Vec<FileEntry>,
    pub truncated: bool,
}

pub struct SearchLoaded {
    pub generation: u64,
    pub query: String,
    pub result: Result<SearchResult, String>,
}

/// Resolves the `plocate` binary from `search_dirs`.
pub fn resolve_plocate_bin(search_dirs: &[PathBuf]) -> Option<PathBuf> {
    find_executable("plocate", search_dirs)
}

/// Builds bounded, case-insensitive, NUL-delimited arguments for `plocate`.
/// Requests `limit + 1` matches so callers can tell when output was truncated.
pub fn build_plocate_args(query: &str, limit: usize) -> Vec<String> {
    let cap = limit.max(1).saturating_add(1);
    vec![
        "-0".to_string(),
        "-i".to_string(),
        "-l".to_string(),
        cap.to_string(),
        "--".to_string(),
        query.to_string(),
    ]
}

/// Parses NUL-delimited `plocate -0` output into at most `limit` paths, preserving raw non-UTF-8
/// path bytes. Returns `(paths, truncated)`.
pub fn parse_plocate_nul_output(bytes: &[u8], limit: usize) -> (Vec<PathBuf>, bool) {
    let cap = limit.max(1);
    let mut paths = Vec::new();
    let mut truncated = false;

    for chunk in bytes.split(|&b| b == 0) {
        if chunk.is_empty() {
            continue;
        }
        if paths.len() >= cap {
            truncated = true;
            break;
        }
        paths.push(PathBuf::from(OsString::from_vec(chunk.to_vec())));
    }
    (paths, truncated)
}

/// Converts a matched path into a `FileEntry` with its shortened parent folder as subtitle.
/// Returns `None` if the indexed path no longer exists on disk.
pub fn entry_from_search_path(
    path: PathBuf,
    home: Option<&Path>,
    mime_db: &MimeDb,
) -> Option<FileEntry> {
    let sym_meta = fs::symlink_metadata(&path).ok()?;
    let is_symlink = sym_meta.file_type().is_symlink();
    let meta = if is_symlink {
        fs::metadata(&path).ok().unwrap_or(sym_meta)
    } else {
        sym_meta
    };
    let is_dir = meta.is_dir();
    let name = path.file_name()?.to_os_string();
    let display_name = name.to_string_lossy().into_owned();
    let subtitle = path.parent().map(|p| shorten_home(p, home));
    let modified_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);
    let is_hidden = display_name.starts_with('.');
    let mime = if is_dir {
        "inode/directory".to_string()
    } else {
        mime_db.guess_mime(&display_name)
    };
    Some(FileEntry {
        name,
        display_name,
        path,
        subtitle,
        is_dir,
        is_symlink,
        size: if is_dir { 0 } else { meta.len() },
        modified_secs,
        is_hidden,
        mime,
    })
}

struct ActivePidGuard<'a>(&'a Mutex<Option<u32>>);

impl Drop for ActivePidGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = None;
        }
    }
}

/// Runs a single bounded `plocate` query, recording the child PID in `active_pid` so a newer
/// keystroke can terminate it promptly. When a Cyrillic query finds nothing, retries once with
/// its QWERTY-layout Latin equivalent (e.g. `щыг` -> `osu`).
pub fn run_plocate_query(
    plocate_bin: &Path,
    query: &str,
    limit: usize,
    home: Option<&Path>,
    mime_db: &MimeDb,
    active_pid: Option<&Mutex<Option<u32>>>,
    is_cancelled: impl Fn() -> bool,
) -> Result<SearchResult, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(SearchResult {
            entries: Vec::new(),
            truncated: false,
        });
    }
    let res = run_plocate_once(
        plocate_bin,
        trimmed,
        limit,
        home,
        mime_db,
        active_pid,
        &is_cancelled,
    )?;
    if res.entries.is_empty() && !is_cancelled() {
        if let Some(mapped) = infynitae_ui::search::cyrillic_to_latin(trimmed) {
            return run_plocate_once(
                plocate_bin,
                &mapped,
                limit,
                home,
                mime_db,
                active_pid,
                &is_cancelled,
            );
        }
    }
    Ok(res)
}

fn run_plocate_once(
    plocate_bin: &Path,
    trimmed: &str,
    limit: usize,
    home: Option<&Path>,
    mime_db: &MimeDb,
    active_pid: Option<&Mutex<Option<u32>>>,
    is_cancelled: &impl Fn() -> bool,
) -> Result<SearchResult, String> {
    let mut child = Command::new(plocate_bin)
        .args(build_plocate_args(trimmed, limit))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Own process group so cancelling kills the search process and any helper children,
        // closing stdout/stderr immediately.
        .process_group(0)
        .spawn()
        .map_err(|e| format!("Cannot run plocate: {e}"))?;

    let _pid_guard = active_pid.map(|slot| {
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(child.id());
        }
        ActivePidGuard(slot)
    });

    // If cancelled right as we spawned, terminate immediately.
    if is_cancelled() {
        let _ = child.kill();
        let _ = child.wait();
        return Ok(SearchResult {
            entries: Vec::new(),
            truncated: false,
        });
    }

    // Drain stderr on a small helper or after stdout: stderr from plocate is tiny (at most one
    // diagnostic line), while stdout can be bounded up to 4 MiB.
    let mut stdout_buf = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = (&mut out)
            .take(MAX_PLOCATE_STDOUT_BYTES)
            .read_to_end(&mut stdout_buf);
    }

    let mut stderr_buf = Vec::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = (&mut err)
            .take(MAX_PLOCATE_STDERR_BYTES)
            .read_to_end(&mut stderr_buf);
    }

    let status = child
        .wait()
        .map_err(|e| format!("plocate wait failed: {e}"))?;
    // Clear active_pid immediately after reaping so a later cancellation during the stat loop
    // can never signal a reused PID.
    drop(_pid_guard);

    if is_cancelled() {
        return Ok(SearchResult {
            entries: Vec::new(),
            truncated: false,
        });
    }

    if !status.success() {
        // plocate exits with status 1 when zero paths match and stderr is empty.
        let err_text = String::from_utf8_lossy(&stderr_buf);
        let detail = err_text
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(str::trim);
        if status.code() == Some(1) && stdout_buf.is_empty() && detail.is_none() {
            return Ok(SearchResult {
                entries: Vec::new(),
                truncated: false,
            });
        }
        return Err(match detail {
            Some(msg) => format!("Search failed: {msg}"),
            None => format!("plocate exited with status {status}"),
        });
    }

    let (paths, truncated) = parse_plocate_nul_output(&stdout_buf, limit);
    let mut entries = Vec::with_capacity(paths.len());
    for p in paths {
        if is_cancelled() {
            return Ok(SearchResult {
                entries: Vec::new(),
                truncated: false,
            });
        }
        if let Some(entry) = entry_from_search_path(p, home, mime_db) {
            entries.push(entry);
        }
    }
    Ok(SearchResult { entries, truncated })
}

fn kill_active_pid(active_pid: &Mutex<Option<u32>>) {
    if let Ok(guard) = active_pid.lock() {
        if let Some(pid) = *guard {
            unsafe {
                // Signal the child's process group so read-only search workers terminate at once.
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
        }
    }
}

/// Background worker running `plocate` queries off the UI thread. Newer keystrokes increment the
/// generation counter and signal any in-flight `plocate` child so stale searches stop immediately.
pub struct SearchWorker {
    tx: mpsc::Sender<(u64, String)>,
    gen: Arc<AtomicU64>,
    active_pid: Arc<Mutex<Option<u32>>>,
}

impl SearchWorker {
    pub fn spawn(
        mime_db: Arc<MimeDb>,
        home: Option<PathBuf>,
        notify: impl Fn(SearchLoaded) + Send + 'static,
    ) -> Self {
        let bin = resolve_plocate_bin(&system_search_dirs());
        Self::spawn_with_bin(bin, DEFAULT_SEARCH_LIMIT, mime_db, home, notify)
    }

    pub fn spawn_with_bin(
        plocate_bin: Option<PathBuf>,
        limit: usize,
        mime_db: Arc<MimeDb>,
        home: Option<PathBuf>,
        notify: impl Fn(SearchLoaded) + Send + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<(u64, String)>();
        let gen = Arc::new(AtomicU64::new(0));
        let worker_gen = Arc::clone(&gen);
        let active_pid: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        let worker_pid = Arc::clone(&active_pid);

        thread::spawn(move || {
            while let Ok((mut req_gen, mut query)) = rx.recv() {
                while let Ok((g, q)) = rx.try_recv() {
                    req_gen = g;
                    query = q;
                }
                if worker_gen.load(Ordering::SeqCst) != req_gen {
                    continue;
                }
                let result = match plocate_bin.as_deref() {
                    Some(bin) => run_plocate_query(
                        bin,
                        &query,
                        limit,
                        home.as_deref(),
                        &mime_db,
                        Some(&worker_pid),
                        || worker_gen.load(Ordering::SeqCst) != req_gen,
                    ),
                    None => Err("Global search requires plocate (not installed)".to_string()),
                };
                if worker_gen.load(Ordering::SeqCst) == req_gen {
                    notify(SearchLoaded {
                        generation: req_gen,
                        query,
                        result,
                    });
                }
            }
        });

        Self {
            tx,
            gen,
            active_pid,
        }
    }

    pub fn request(&self, query: String) -> u64 {
        let g = self.gen.fetch_add(1, Ordering::SeqCst) + 1;
        kill_active_pid(&self.active_pid);
        let _ = self.tx.send((g, query));
        g
    }

    pub fn cancel(&self) {
        self.gen.fetch_add(1, Ordering::SeqCst);
        kill_active_pid(&self.active_pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    static TEST_ID: AtomicUsize = AtomicUsize::new(1);

    struct TestSearchDir(PathBuf);

    impl TestSearchDir {
        fn new(label: &str) -> Self {
            let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("inf-search-{label}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write_script(&self, name: &str, body: &str) -> PathBuf {
            let p = self.0.join(name);
            fs::write(&p, body.as_bytes()).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            p
        }
    }

    impl Drop for TestSearchDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_nul_output_respecting_limit_spaces_and_non_utf8() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"/tmp/first file.txt\0");
        raw.extend_from_slice(b"/tmp/caf\xff/note\nline.txt\0");
        raw.extend_from_slice(b"/tmp/third.txt\0");

        let (paths, truncated) = parse_plocate_nul_output(&raw, 2);
        assert!(truncated);
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], PathBuf::from("/tmp/first file.txt"));
        assert_eq!(
            paths[1].as_os_str().as_bytes(),
            b"/tmp/caf\xff/note\nline.txt"
        );

        let (all_paths, truncated_all) = parse_plocate_nul_output(&raw, 10);
        assert!(!truncated_all);
        assert_eq!(all_paths.len(), 3);

        let args = build_plocate_args("-weird", 50);
        assert_eq!(args, vec!["-0", "-i", "-l", "51", "--", "-weird"]);
    }

    #[test]
    fn stubbed_plocate_bounds_results_handles_zero_matches_and_missing_binary() {
        let dir = TestSearchDir::new("stub");
        let files_dir = dir.0.join("files");
        fs::create_dir_all(&files_dir).unwrap();
        let f1 = files_dir.join("alpha.txt");
        let f2 = files_dir.join("beta.txt");
        let f3 = files_dir.join("gamma.txt");
        fs::write(&f1, b"a").unwrap();
        fs::write(&f2, b"b").unwrap();
        fs::write(&f3, b"c").unwrap();

        let script = format!(
            "#!/bin/sh\n\
             for a in \"$@\"; do last=\"$a\"; done\n\
             if [ \"$last\" = \"none\" ]; then exit 1; fi\n\
             if [ \"$last\" = \"broken\" ]; then echo \"plocate: db missing\" >&2; exit 1; fi\n\
             printf '%s\\0%s\\0%s\\0' '{}' '{}' '{}'\n",
            f1.display(),
            f2.display(),
            f3.display(),
        );
        let bin = dir.write_script("plocate", &script);
        let db = MimeDb::default();

        // Bounded at limit=2 -> returns 2 items and marks truncated=true.
        let res = run_plocate_query(&bin, "a", 2, Some(&dir.0), &db, None, || false).unwrap();
        assert!(res.truncated);
        assert_eq!(res.entries.len(), 2);
        assert_eq!(res.entries[0].display_name, "alpha.txt");
        assert_eq!(res.entries[0].subtitle.as_deref(), Some("~/files"));

        // Exit code 1 with empty stderr means zero matches, not an error.
        let empty = run_plocate_query(&bin, "none", 10, Some(&dir.0), &db, None, || false).unwrap();
        assert!(!empty.truncated);
        assert!(empty.entries.is_empty());

        // Exit code 1 with stderr reports a clear error message.
        let err =
            run_plocate_query(&bin, "broken", 10, Some(&dir.0), &db, None, || false).unwrap_err();
        assert!(err.contains("db missing"), "unexpected err: {err}");

        // Missing plocate binary falls back cleanly with an actionable error.
        let (tx, rx) = mpsc::channel();
        let worker = SearchWorker::spawn_with_bin(
            None,
            10,
            Arc::new(MimeDb::default()),
            Some(dir.0.clone()),
            move |loaded| {
                let _ = tx.send(loaded);
            },
        );
        let g = worker.request("anything".to_string());
        let loaded = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(loaded.generation, g);
        assert!(loaded.result.unwrap_err().contains("plocate"));
    }

    #[test]
    fn worker_cancels_slow_inflight_query_on_new_keystroke() {
        let dir = TestSearchDir::new("cancel");
        let fast_file = dir.0.join("fast.txt");
        fs::write(&fast_file, b"ok").unwrap();

        let script = format!(
            "#!/bin/sh\n\
             for a in \"$@\"; do last=\"$a\"; done\n\
             if [ \"$last\" = \"slow\" ]; then sleep 10; fi\n\
             printf '%s\\0' '{}'\n",
            fast_file.display(),
        );
        let bin = dir.write_script("plocate", &script);

        let (tx, rx) = mpsc::channel();
        let worker = SearchWorker::spawn_with_bin(
            Some(bin),
            20,
            Arc::new(MimeDb::default()),
            Some(dir.0.clone()),
            move |loaded| {
                let _ = tx.send(loaded);
            },
        );

        let _slow_gen = worker.request("slow".to_string());
        // Wait briefly so the slow child is actually spawned, then supersede with a new keystroke.
        thread::sleep(Duration::from_millis(40));
        let fast_gen = worker.request("fast".to_string());

        let loaded = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("fast query completed promptly after cancelling slow query");
        assert_eq!(loaded.generation, fast_gen);
        assert_eq!(loaded.query, "fast");
        let res = loaded.result.unwrap();
        assert_eq!(res.entries.len(), 1);
        assert_eq!(res.entries[0].display_name, "fast.txt");
    }
}
