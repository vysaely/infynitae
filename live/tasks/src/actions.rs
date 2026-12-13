//! What reaches past the window: signals and priorities of processes, a folder opened in the file
//! manager, a unit's log in the terminal, the clipboard.

use crate::procs::parse_pid_stat;
use crate::state::Signal;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Sends `signal` to each `(pid, start)` still running as the same process: a pid that a new
/// process took since the list was read is left alone. Says what failed, if anything did.
pub fn send(proc_dir: &Path, signal: Signal, name: &str, pids: &[(u32, u64)]) -> Option<String> {
    let sig = match signal {
        Signal::End => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
    };
    let mut denied = 0;
    let mut failed = None;
    for &(pid, start) in pids {
        let same = same_process(proc_dir, pid, start);
        let Ok(raw) = libc::pid_t::try_from(pid) else {
            continue;
        };
        if !same || raw <= 1 {
            continue;
        }
        // SAFETY: kill(2) takes plain integers and touches no memory of ours
        if unsafe { libc::kill(raw, sig) } != 0 {
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EPERM) => denied += 1,
                // it ended on its own in between
                Some(libc::ESRCH) => {}
                _ => failed = Some(err),
            }
        }
    }
    let verb = match signal {
        Signal::End => "end",
        Signal::Kill => "kill",
    };
    if denied > 0 {
        Some(format!(
            "Not allowed to {verb} {name}: it belongs to another user or the system"
        ))
    } else {
        failed.map(|e| format!("Could not {verb} {name}: {e}"))
    }
}

/// Whether `pid` is still the process that started at `start`, not a new one that took its number.
fn same_process(proc_dir: &Path, pid: u32, start: u64) -> bool {
    std::fs::read_to_string(proc_dir.join(pid.to_string()).join("stat"))
        .ok()
        .as_deref()
        .and_then(parse_pid_stat)
        .is_some_and(|s| s.start == start)
}

/// Gives `(pid, start)` the nice value `nice`. Only a higher value (a lower priority) is asked for:
/// anyone may lower their own processes, and raising one back needs root.
pub fn lower_priority(proc_dir: &Path, pid: u32, start: u64, nice: i32) -> Result<(), String> {
    if !same_process(proc_dir, pid, start) {
        return Err("The process has ended".into());
    }
    let who = libc::id_t::try_from(pid).map_err(|e| e.to_string())?;
    // SAFETY: setpriority(2) takes plain integers and touches no memory of ours
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, who, nice) } == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    Err(match err.raw_os_error() {
        Some(libc::EPERM) | Some(libc::EACCES) => {
            "Not allowed to change its priority: it belongs to another user or the system".into()
        }
        Some(libc::ESRCH) => "The process has ended".into(),
        _ => format!("Could not change its priority: {err}"),
    })
}

/// Puts `text` on the clipboard through wl-copy, which stays to serve it.
pub fn copy(text: &str) -> Result<(), String> {
    let mut c = Command::new("wl-copy");
    c.arg("--").arg(text);
    start(c, "wl-copy")
}

/// Reads plain text from the clipboard through wl-paste. The window waits for it, so an app that
/// never answers is given one second.
pub fn paste() -> Result<String, String> {
    let out = Command::new("timeout")
        .args(["1", "wl-paste", "--no-newline", "--type", "text"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Could not read clipboard: {e}"))?;
    if !out.status.success() {
        return Err("Nothing to paste from clipboard".into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The folder of the program `pid` runs.
pub fn program_folder(proc_dir: &Path, pid: u32) -> Result<PathBuf, String> {
    let exe = std::fs::read_link(proc_dir.join(pid.to_string()).join("exe")).map_err(|_| {
        "Its program's folder is not readable: it belongs to another user or the system".to_string()
    })?;
    exe.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("{} has no folder", exe.display()))
}

/// Starts a program and lets it run on its own.
fn start(mut command: Command, what: &str) -> Result<(), String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not run {what}: {e}"))?;
    // reaped off the window's thread: it lasts as long as what it opened
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Starts a shell command line and lets it run on its own.
pub fn open_shell(line: &str, what: &str) -> Result<(), String> {
    let mut c = Command::new("sh");
    c.arg("-c").arg(line);
    start(c, what)
}

/// Runs a shell line and waits for it (a Settings change, a save, an undo): call it off the
/// window's thread. `what` says what failed ("Could not change DARK").
pub fn run_waiting(line: &str, what: &str) -> Result<(), String> {
    let status = Command::new("sh")
        .arg("-c")
        .arg(line)
        .stdin(Stdio::null())
        .status()
        .map_err(|e| format!("{what}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{what}: the command ended with {status}"))
    }
}

/// The next keys pressed, as the compositor reads them without acting on them (`infynitae msg
/// capture-chord`, which gives up after 10 seconds): call it off the window's thread. None when
/// the capture was cancelled.
pub fn capture_chord() -> Result<Option<String>, String> {
    let out = Command::new("infynitae")
        .args(["msg", "capture-chord"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Could not ask the compositor for the keys: {e}"))?;
    if out.status.success() {
        return Ok(Some(
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        ));
    }
    match String::from_utf8_lossy(&out.stderr).trim() {
        "cancelled" => Ok(None),
        "timeout" => Err("No keys were pressed within 10 seconds".into()),
        e => Err(format!("Could not take the keys: {e}")),
    }
}

/// Opens `dir` in the file manager the desktop uses for folders.
pub fn open_folder(dir: &Path) -> Result<(), String> {
    let mut c = Command::new("xdg-open");
    c.arg(dir);
    start(c, "xdg-open")
}

/// Follows a unit's journal in TERMINAL, through live/launch.sh as the edge does.
pub fn open_log(unit: &str, system: bool) -> Result<(), String> {
    let checkout = std::env::var_os("INFYNITAE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join("infynitae")))
        .ok_or("Neither INFYNITAE_DIR nor HOME is set")?;
    let launch = checkout.join("live/launch.sh");
    if !launch.is_file() {
        return Err(format!(
            "Could not open the log: {} is not there",
            launch.display()
        ));
    }
    let scope = if system { "--system" } else { "--user" };
    let mut c = Command::new("sh");
    c.arg(launch)
        .args(["terminal", "journalctl", scope, "-e", "-f", "-u", unit]);
    start(c, "the terminal")
}

/// When a process started (clock ticks after boot, and the boot's time in seconds since 1970),
/// as "07:51 today" or "07:51, 3 Dec" in local time.
pub fn started_words(boot: i64, start_ticks: u64, clk_tck: f64, now: i64) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let local = |t: i64| {
        let t = t as libc::time_t;
        // SAFETY: localtime_r reads `t` and writes the struct we own
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        (!unsafe { libc::localtime_r(&t, &mut tm) }.is_null()).then_some(tm)
    };
    let at = local(boot + (start_ticks as f64 / clk_tck) as i64)?;
    let today = local(now)?;
    let clock = format!("{:02}:{:02}", at.tm_hour, at.tm_min);
    Some(
        if (at.tm_year, at.tm_yday) == (today.tm_year, today.tm_yday) {
            format!("{clock} today")
        } else {
            let month = MONTHS.get(usize::try_from(at.tm_mon).ok()?)?;
            format!("{clock}, {} {month}", at.tm_mday)
        },
    )
}

/// The boot's time from `/proc/stat` text.
pub fn boot_time(stat: &str) -> Option<i64> {
    stat.lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_when_a_process_started() {
        let boot = boot_time("cpu 1 2\nbtime 1800000000\n").unwrap();
        let today = started_words(boot, 6000, 100.0, boot + 61).unwrap();
        assert!(today.ends_with(" today"), "{today}");
        let earlier = started_words(boot, 6000, 100.0, boot + 3 * 86400).unwrap();
        assert!(earlier.contains(", "), "{earlier}");
    }

    fn nice_of(pid: u32) -> i32 {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        // the 19th field; the name before it is in parentheses and may hold spaces
        let rest = &stat[stat.rfind(')').unwrap() + 2..];
        rest.split(' ').nth(16).unwrap().parse().unwrap()
    }

    #[test]
    fn lowers_the_priority_of_the_listed_process() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let start = parse_pid_stat(&stat).unwrap().start;
        let before = nice_of(pid);
        assert!(before < 19, "at nice 19 there is no lower priority to give");
        let to = before + 1;
        assert_eq!(lower_priority(Path::new("/proc"), pid, start, to), Ok(()));
        assert_eq!(nice_of(pid), to);
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn leaves_the_priority_of_a_new_process_on_the_same_pid() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let start = parse_pid_stat(&stat).unwrap().start;
        let before = nice_of(pid);
        assert!(before < 19, "at nice 19 there is no lower priority to give");
        let to = before + 1;
        assert!(lower_priority(Path::new("/proc"), pid, start + 1, to).is_err());
        assert_eq!(nice_of(pid), before);
        child.kill().unwrap();
        child.wait().unwrap();
    }

    /// A stand-in /proc: a pid whose start differs is another process and gets no signal.
    #[test]
    fn signals_only_the_process_that_was_listed() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let start = parse_pid_stat(&stat).unwrap().start;
        let proc_dir = Path::new("/proc");
        assert_eq!(
            send(proc_dir, Signal::Kill, "sleep", &[(pid, start + 1)]),
            None
        );
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(send(proc_dir, Signal::Kill, "sleep", &[(pid, start)]), None);
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
    }
}
