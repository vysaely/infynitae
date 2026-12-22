//! Files by name for the launcher's search (`Action::Locate`): plocate on a worker thread,
//! debounced so fast typing spawns one search instead of one per keystroke, and cancelled without
//! blocking the UI thread. plocate reads its own database, which its daily timer updates; the edge
//! never runs updatedb.

use std::ffi::OsString;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Paths asked of plocate for one query; the card ranks `$HOME` and filename matches ahead of
/// buried system paths, then shows the top few.
pub const LIMIT: usize = 64;

/// Minimum non-whitespace characters before spawning `plocate`.
pub const MIN_QUERY_CHARS: usize = 2;

/// Wait before spawning `plocate` so fast typing coalesces into a single subprocess.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(100);

/// Returns whether `query` is long enough to run `plocate` on.
pub fn is_locatable(query: &str) -> bool {
    query.chars().filter(|c| !c.is_whitespace()).count() >= MIN_QUERY_CHARS
}

/// What one plocate run found, for the query it ran with (the card drops an answer to an older one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    pub query: String,
    pub paths: Vec<String>,
}

#[derive(Default)]
struct Run {
    cancelled: bool,
    pid: Option<u32>,
}

fn lock(run: &Mutex<Run>) -> MutexGuard<'_, Run> {
    run.lock().unwrap_or_else(|p| p.into_inner())
}

pub struct Locator {
    program: OsString,
    debounce: Duration,
    run: Option<Arc<(Mutex<Run>, Condvar)>>,
}

impl Locator {
    pub fn new(program: impl Into<OsString>) -> Locator {
        Locator::with_debounce(program, DEFAULT_DEBOUNCE)
    }

    pub fn with_debounce(program: impl Into<OsString>, debounce: Duration) -> Locator {
        Locator {
            program: program.into(),
            debounce,
            run: None,
        }
    }

    /// Cancels the run in flight, if any, without blocking the caller; the worker thread reaps any
    /// killed child process and never sends its answer.
    pub fn cancel(&mut self) {
        let Some(state) = self.run.take() else {
            return;
        };
        let (mu, cv) = &*state;
        let mut r = lock(mu);
        r.cancelled = true;
        if let Some(pid) = r.pid.take() {
            // Signalled while holding the lock before the worker clears `pid` and calls `wait()`,
            // so `pid` cannot have been reaped or reused yet.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        cv.notify_all();
    }

    /// Cancels the run before and searches `query` (nothing for empty or `< MIN_QUERY_CHARS`);
    /// `done` gets the answer on the worker thread. plocate not installed: no answer.
    pub fn start(&mut self, query: &str, done: impl FnOnce(Located) + Send + 'static) {
        self.cancel();
        let trimmed = query.trim();
        if !is_locatable(trimmed) {
            return;
        }
        let terms: Vec<String> = trimmed.split_whitespace().map(str::to_string).collect();
        if terms.is_empty() {
            return;
        }
        let state = Arc::new((Mutex::new(Run::default()), Condvar::new()));
        self.run = Some(state.clone());
        let program = self.program.clone();
        let debounce = self.debounce;
        let query = trimmed.to_string();
        let spawned = std::thread::Builder::new()
            .name("edge-locate".into())
            .spawn(move || {
                let (mu, cv) = &*state;
                let (mut child, mut stdout) = {
                    let mut r = lock(mu);
                    if !debounce.is_zero() {
                        let (guard, _) = cv
                            .wait_timeout_while(r, debounce, |r| !r.cancelled)
                            .unwrap_or_else(|p| p.into_inner());
                        r = guard;
                    }
                    if r.cancelled {
                        return;
                    }
                    let child = Command::new(&program)
                        .args(["-i", "-b", "-l", &LIMIT.to_string(), "--"])
                        .args(&terms)
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn();
                    let mut child = match child {
                        Ok(c) => c,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                        Err(e) => {
                            eprintln!("infynitae-edge-apps: plocate: {e}");
                            return;
                        }
                    };
                    let Some(out) = child.stdout.take() else {
                        let _ = child.kill();
                        let _ = child.wait();
                        return;
                    };
                    r.pid = Some(child.id());
                    (child, out)
                };
                let mut buf = Vec::new();
                // a read error ends the answer where it stopped (a kill closes the pipe too)
                let _ = stdout.read_to_end(&mut buf);
                let cancelled = {
                    let mut r = lock(mu);
                    r.pid = None;
                    r.cancelled
                };
                // Reap off the UI thread after clearing `pid` under the lock.
                let _ = child.wait();
                if cancelled {
                    return;
                }
                done(Located {
                    query,
                    paths: String::from_utf8_lossy(&buf)
                        .lines()
                        .filter(|l| !l.is_empty())
                        .map(str::to_string)
                        .collect(),
                });
            });
        if let Err(e) = spawned {
            eprintln!("infynitae-edge-apps: spawn plocate worker: {e}");
            self.run = None;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// A `plocate` shell script in a folder of its own.
    pub(crate) fn stub(tag: &str, body: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "infynitae-edge-locate-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("plocate");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[test]
    fn the_answer_comes_for_its_query_with_the_words_passed_apart() {
        // the stub prints its arguments one per line: the flags, then each word
        let p = stub("args", r#"for a in "$@"; do printf '%s\n' "$a"; done"#);
        let (tx, rx) = mpsc::channel();
        let mut l = Locator::with_debounce(p.as_os_str(), Duration::ZERO);
        l.start("  tax  2026 ", move |found| tx.send(found).unwrap());
        let found = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(found.query, "tax  2026");
        assert_eq!(found.paths, ["-i", "-b", "-l", "64", "--", "tax", "2026"]);
    }

    #[test]
    fn the_next_keystroke_kills_the_run_before_and_only_its_answer_comes() {
        // "slow" sleeps as a search over a cold database can; the PID file shows it was killed
        let dir = stub("cancel", "").parent().unwrap().to_path_buf();
        let pid_file = dir.join("pid");
        let p = stub(
            "cancel",
            &format!(
                r#"if [ "$6" = slow ]; then echo $$ > {}; exec sleep 30; fi; echo "/home/a/$6.txt""#,
                pid_file.display()
            ),
        );
        let (tx, rx) = mpsc::channel();
        let mut l = Locator::with_debounce(p.as_os_str(), Duration::ZERO);
        let tx1 = tx.clone();
        l.start("slow", move |found| tx1.send(found).unwrap());
        let t0 = Instant::now();
        while !pid_file.exists() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let pid = pid.trim();
        let started = Instant::now();
        l.start("fast", move |found| tx.send(found).unwrap());
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "cancel blocked the UI thread ({:?})",
            started.elapsed()
        );
        let found = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(found.query, "fast");
        assert_eq!(found.paths, ["/home/a/fast.txt"]);
        // nothing more: the slow run's answer never comes
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        let dead = Instant::now();
        while std::path::Path::new(&format!("/proc/{pid}")).exists()
            && dead.elapsed() < Duration::from_secs(2)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            !std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "the slow plocate still runs"
        );
    }

    #[test]
    fn single_char_query_and_debounce_avoid_spawning_plocate() {
        let dir = stub("debounce", "").parent().unwrap().to_path_buf();
        let log_file = dir.join("calls.log");
        let p = stub(
            "debounce",
            &format!(
                r#"echo "$6" >> {}; echo "/home/a/$6.txt""#,
                log_file.display()
            ),
        );
        let (tx, rx) = mpsc::channel();
        let mut l = Locator::with_debounce(p.as_os_str(), Duration::from_millis(80));
        // 1-char query never spawns plocate.
        let tx0 = tx.clone();
        l.start("f", move |found| tx0.send(found).unwrap());
        // Rapid typing within the debounce window spawns only the final query.
        for q in ["fi", "fir", "fire", "firefox"] {
            let tx_i = tx.clone();
            l.start(q, move |found| tx_i.send(found).unwrap());
        }
        let found = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(found.query, "firefox");
        assert_eq!(found.paths, ["/home/a/firefox.txt"]);
        let calls = std::fs::read_to_string(&log_file).unwrap();
        assert_eq!(calls.lines().collect::<Vec<_>>(), vec!["firefox"]);
    }

    #[test]
    fn an_empty_query_or_a_missing_plocate_gives_no_answer() {
        let (tx, rx) = mpsc::channel::<Located>();
        let mut l =
            Locator::with_debounce("/nonexistent/infynitae-edge-test/plocate", Duration::ZERO);
        let tx1 = tx.clone();
        l.start("notes", move |found| tx1.send(found).unwrap());
        l.start("   ", move |found| tx.send(found).unwrap());
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    }
}
