//! History: the CPU and GPU time each app used over the last 30 days. `infynitae-tasks --sample`,
//! started with the session, reads the processes once a minute and appends a line for each app
//! that has used a whole second since its last line: `<minute> <CPU s> <GPU s> <name>`, the
//! minute counted from 1970. Writing only whole seconds keeps an idle desktop to a few lines a
//! minute; past 5 MB the file is cut back to its newest 4 MB.

use crate::apps::{self, Desktop, Group};
use crate::procs::{Machine, Proc, ProcReader, KFD_DIR};
use infynitae_settings::config::{is_on, line_pair, value_text};
use infynitae_sysread::{
    cpu_percent, find_drm_card_device, find_hwmon_temp_file, parse_hwmon_temp, parse_meminfo,
    parse_proc_stat, read_gpu_now,
};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DAYS: u64 = 30;
const CAP: u64 = 5 << 20;
/// What a cut keeps: a fifth of the cap is free again, so the file is not rewritten each minute.
const KEEP: usize = 4 << 20;
const EVERY: Duration = Duration::from_secs(60);

/// Settings read by `--sample` and the History tab from `~/.config/infynitae/config`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorConfig {
    pub background: bool,
    pub interval_s: u64,
    pub retention_days: u64,
    pub log_system: bool,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            background: true,
            interval_s: EVERY.as_secs(),
            retention_days: DAYS,
            log_system: false,
        }
    }
}

pub fn parse_monitor_config(text: &str) -> MonitorConfig {
    let mut cfg = MonitorConfig::default();
    for line in text.lines() {
        let Some((key, rest)) = line_pair(line) else {
            continue;
        };
        let value = value_text(rest);
        match key {
            "MONITOR_BACKGROUND" => cfg.background = is_on(&value),
            "MONITOR_INTERVAL" => {
                if let Ok(s) = value.parse::<u64>() {
                    cfg.interval_s = s.clamp(5, 3600);
                }
            }
            "MONITOR_RETENTION_DAYS" => {
                if let Ok(d) = value.parse::<u64>() {
                    cfg.retention_days = d.clamp(1, 365);
                }
            }
            "MONITOR_LOG_SYSTEM" => cfg.log_system = is_on(&value),
            _ => {}
        }
    }
    cfg
}

pub fn load_monitor_config() -> MonitorConfig {
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) else {
        return MonitorConfig::default();
    };
    let path = PathBuf::from(home).join(".config/infynitae/config");
    std::fs::read_to_string(path)
        .map(|t| parse_monitor_config(&t))
        .unwrap_or_default()
}

pub fn monitor_log_file() -> Result<PathBuf, String> {
    Ok(crate::lists::state_dir()?.join("monitor.log"))
}

/// Exports the summarized app history to `~/infynitae-history.csv`.
pub fn export_csv(history: &History) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "HOME is not set".to_string())?;
    let path = PathBuf::from(home).join("infynitae-history.csv");
    let mut out = String::from("app,cpu_seconds,gpu_seconds\n");
    for u in &history.apps {
        let escaped = u.name.replace('"', "\"\"");
        let _ = writeln!(out, "\"{escaped}\",{},{}", u.cpu_s, u.gpu_s);
    }
    std::fs::write(&path, out).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    Ok(path)
}

/// Removes saved history and system monitor logs.
pub fn clear() -> Result<(), String> {
    for path in [file()?, monitor_log_file()?] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Could not remove {}: {e}", path.display())),
        }
    }
    Ok(())
}

/// One app's use over the days the file holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Use {
    pub name: String,
    pub cpu_s: u64,
    pub gpu_s: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    /// the most CPU time first
    pub apps: Vec<Use>,
    /// the first minute counted
    pub since: Option<u64>,
}

pub fn file() -> Result<PathBuf, String> {
    Ok(crate::lists::state_dir()?.join("history"))
}

pub fn minute_now() -> u64 {
    // a clock set before 1970 counts as 1970
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 60)
}

/// Sums the lines of the minutes from `from` on, by app.
pub fn parse(text: &str, from: u64) -> History {
    let mut by_name: HashMap<&str, (u64, u64)> = HashMap::new();
    let mut since: Option<u64> = None;
    for line in text.lines() {
        let mut f = line.splitn(4, ' ');
        let (Some(m), Some(cpu), Some(gpu), Some(name)) = (f.next(), f.next(), f.next(), f.next())
        else {
            continue;
        };
        let (Ok(m), Ok(cpu), Ok(gpu)) = (m.parse::<u64>(), cpu.parse::<u64>(), gpu.parse::<u64>())
        else {
            continue;
        };
        if m < from || name.is_empty() {
            continue;
        }
        since = Some(since.map_or(m, |s| s.min(m)));
        let e = by_name.entry(name).or_default();
        e.0 = e.0.saturating_add(cpu);
        e.1 = e.1.saturating_add(gpu);
    }
    let mut apps: Vec<Use> = by_name
        .into_iter()
        .map(|(name, (cpu_s, gpu_s))| Use {
            name: name.to_string(),
            cpu_s,
            gpu_s,
        })
        .collect();
    apps.sort_by(|a, b| {
        (b.cpu_s, b.gpu_s)
            .cmp(&(a.cpu_s, a.gpu_s))
            .then_with(|| a.name.cmp(&b.name))
    });
    History { apps, since }
}

/// The configured retention window of the history file; empty when nothing was written yet.
pub fn read() -> Result<History, String> {
    let path = file()?;
    let days = load_monitor_config().retention_days;
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(parse(&text, minute_now().saturating_sub(days * 24 * 60))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(History::default()),
        Err(e) => Err(format!("Could not read {}: {e}", path.display())),
    }
}

/// Compacts lines older than `recent_from` (but >= `from`) into one daily total per `(day, app)`,
/// keeps lines from `recent_from` on as-is, and enforces the `keep` byte cap as a final safety
/// bound so 30 full days fit well within the cap.
fn compact(text: &str, from: u64, recent_from: u64, keep: usize) -> String {
    const DAY_MIN: u64 = 24 * 60;
    // (day_index, app_name) -> (earliest_minute_in_day, cpu_s, gpu_s)
    let mut daily: BTreeMap<(u64, &str), (u64, u64, u64)> = BTreeMap::new();
    let mut recent = String::new();
    for line in text.lines() {
        let mut f = line.splitn(4, ' ');
        let (Some(m), Some(cpu), Some(gpu), Some(name)) = (f.next(), f.next(), f.next(), f.next())
        else {
            continue;
        };
        let (Ok(m), Ok(cpu), Ok(gpu)) = (m.parse::<u64>(), cpu.parse::<u64>(), gpu.parse::<u64>())
        else {
            continue;
        };
        if m < from || name.is_empty() {
            continue;
        }
        if m < recent_from {
            let entry = daily.entry((m / DAY_MIN, name)).or_insert((m, 0, 0));
            entry.0 = entry.0.min(m);
            entry.1 = entry.1.saturating_add(cpu);
            entry.2 = entry.2.saturating_add(gpu);
        } else {
            recent.push_str(line);
            recent.push('\n');
        }
    }
    let mut out = String::with_capacity(recent.len() + daily.len() * 32);
    for ((_, name), (min_m, cpu_s, gpu_s)) in daily {
        let _ = writeln!(out, "{min_m} {cpu_s} {gpu_s} {name}");
    }
    out.push_str(&recent);
    if out.len() <= keep {
        out
    } else {
        cut(&out, from, keep).to_string()
    }
}
/// What a cut of the file keeps: the lines from minute `from` on, and of those at most `keep`
/// bytes, the newest, from a line's start.
fn cut(text: &str, from: u64, keep: usize) -> &str {
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let old = line
            .split(' ')
            .next()
            .and_then(|m| m.parse::<u64>().ok())
            .is_none_or(|m| m < from);
        if !old {
            break;
        }
        start += line.len();
    }
    let rest = &text[start..];
    if rest.len() <= keep {
        return rest;
    }
    // from the first line that starts at or after `over` (byte search avoids UTF-8 boundary panic)
    let over = rest.len() - keep;
    match rest.as_bytes()[over - 1..].iter().position(|&b| b == b'\n') {
        Some(n) => &rest[over + n..],
        None => "",
    }
}

/// What the processes used between two reads, carried for each app until it makes a second.
#[derive(Default)]
pub struct Sampler {
    /// the last read's processes as (pid, start, CPU ticks, GPU ns), in pid order
    before: Vec<(u32, u64, u64, Option<u64>)>,
    /// milliseconds of CPU and GPU not yet written, and the minute the app was last seen
    carry: HashMap<Rc<str>, (u64, u64, u64)>,
    read_once: bool,
}

impl Sampler {
    /// Adds what each group used since the last call and writes, into `out`, the lines of the
    /// apps that make a whole second. The first call only notes where each process is.
    /// `elapsed_ms` is the time since the last call: a group's GPU time is at most that.
    pub fn add(
        &mut self,
        procs: &[Proc],
        groups: &[Group],
        clk_tck: f64,
        elapsed_ms: u64,
        minute: u64,
        out: &mut String,
    ) {
        if self.read_once {
            for g in groups {
                let (mut ticks, mut ns, mut kfd_ms) = (0u64, 0u64, 0u64);
                for &i in &g.procs {
                    let p = &procs[i];
                    // one that was not there last time started since: all of its use is new
                    let (t0, n0) = match self
                        .before
                        .binary_search_by_key(&(p.pid, p.start), |b| (b.0, b.1))
                    {
                        Ok(j) => (self.before[j].2, self.before[j].3.unwrap_or(0)),
                        Err(_) => (0, 0),
                    };
                    ticks = ticks.saturating_add(p.cpu_ticks.saturating_sub(t0));
                    if let Some(n) = p.gpu_ns {
                        ns = ns.saturating_add(n.saturating_sub(n0));
                    } else if let Some(pct) = p.gpu {
                        // ROCm/KFD compute processes report cu_occupancy (%) without fdinfo engine ns.
                        let est = ((pct.clamp(0.0, 100.0) as f64) / 100.0 * elapsed_ms as f64)
                            .round() as u64;
                        kfd_ms = kfd_ms.saturating_add(est);
                    }
                }
                let cpu_ms = (ticks as f64 * 1000.0 / clk_tck) as u64;
                let gpu_ms = (ns / 1_000_000).saturating_add(kfd_ms).min(elapsed_ms);
                let c = self.carry.entry(g.name.clone()).or_default();
                c.0 += cpu_ms;
                c.1 += gpu_ms;
                c.2 = minute;
                if c.0 >= 1000 || c.1 >= 1000 {
                    let _ = write!(out, "{minute} {} {} ", c.0 / 1000, c.1 / 1000);
                    // a name is one line of the file
                    out.extend(g.name.chars().map(|ch| if ch == '\n' { ' ' } else { ch }));
                    out.push('\n');
                    c.0 %= 1000;
                    c.1 %= 1000;
                }
            }
            // an app gone since takes its part of a second with it
            self.carry.retain(|_, c| c.2 == minute);
        }
        self.before.clear();
        self.before.extend(
            procs
                .iter()
                .map(|p| (p.pid, p.start, p.cpu_ticks, p.gpu_ns)),
        );
        self.read_once = true;
    }
}

/// Appends `lines` to the file, and cuts it when it has grown past the cap.
#[allow(dead_code)]
fn append(path: &Path, lines: &str) -> Result<(), String> {
    append_with_days(path, lines, DAYS)
}

fn append_with_days(path: &Path, lines: &str, days: u64) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(failed)?;
    f.write_all(lines.as_bytes()).map_err(failed)?;
    if f.metadata().map_err(failed)?.len() <= CAP {
        return Ok(());
    }
    drop(f);
    let text = std::fs::read_to_string(path).map_err(failed)?;
    let now = minute_now();
    let kept = compact(
        &text,
        now.saturating_sub(days * 24 * 60),
        now.saturating_sub(24 * 60),
        KEEP,
    );
    let new = path.with_extension("new");
    std::fs::write(&new, kept).map_err(failed)?;
    std::fs::rename(&new, path).map_err(failed)
}

/// Appends plain log lines to a ring-capped file, keeping the newest `keep` bytes on line boundaries.
fn append_capped(path: &Path, lines: &str, cap: u64, keep: usize) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(failed)?;
    f.write_all(lines.as_bytes()).map_err(failed)?;
    if f.metadata().map_err(failed)?.len() <= cap {
        return Ok(());
    }
    drop(f);
    let bytes = std::fs::read(path).map_err(failed)?;
    let cut = bytes.len().saturating_sub(keep);
    let start = bytes[cut..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(cut, |i| cut + i + 1);
    let new = path.with_extension("new");
    std::fs::write(&new, &bytes[start..]).map_err(failed)?;
    std::fs::rename(&new, path).map_err(failed)
}

/// The change times of the folders apps are installed in: an app installed since is known
/// only after the list is read again.
fn changed(dirs: &[PathBuf]) -> Vec<Option<SystemTime>> {
    dirs.iter()
        .map(|d| std::fs::metadata(d).and_then(|m| m.modified()).ok())
        .collect()
}

/// `--sample`: reads the processes once a minute while the session lasts; returns only what
/// stopped it from starting.
pub fn run() -> Result<std::convert::Infallible, String> {
    use std::os::fd::AsRawFd;
    let path = file()?;
    let dir = path.parent().ok_or("the history file has no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let lock_path = dir.join("history.lock");
    let lock =
        std::fs::File::create(&lock_path).map_err(|e| format!("{}: {e}", lock_path.display()))?;
    // SAFETY: flock takes the open file's descriptor, which `lock` keeps open while this runs
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        // a second sampler would count every app twice
        return Err("another sampler is running".into());
    }
    let machine = Machine::this();
    let dirs = apps::application_dirs();
    let mut stamps = changed(&dirs);
    let mut desktop = Desktop::load(&dirs);
    let mut reader = ProcReader::new(Path::new("/proc"), Path::new(KFD_DIR), machine);
    let mut sampler = Sampler::default();
    let mut lines = String::new();
    let mut last: Option<Instant> = None;
    let mut prev_cpu: Option<(u64, u64)> = None;
    let gpu_device = find_drm_card_device(Path::new("/sys/class/drm"));
    let cpu_temp_file = ["k10temp", "coretemp"]
        .iter()
        .find_map(|d| find_hwmon_temp_file(Path::new("/sys/class/hwmon"), Some(d)));
    let sys_log_path = monitor_log_file()?;
    loop {
        let cfg = load_monitor_config();
        let sleep_for = Duration::from_secs(cfg.interval_s);
        if !cfg.background {
            last = None;
            prev_cpu = None;
            std::thread::sleep(sleep_for);
            continue;
        }
        let now = changed(&dirs);
        if now != stamps {
            stamps = now;
            desktop = Desktop::load(&dirs);
            // a process keeps the app index it was first read with: those of the old list
            // would name the wrong apps. The sampler's own last read is by pid, so no use is lost.
            reader = ProcReader::new(Path::new("/proc"), Path::new(KFD_DIR), machine);
        }
        let elapsed = last.map_or(Duration::ZERO, |l| l.elapsed());
        last = Some(Instant::now());
        let procs = reader.read(elapsed.as_secs_f64(), &desktop, &[]);
        let groups = apps::group(procs, &desktop.names, machine.uid);
        lines.clear();
        sampler.add(
            procs,
            &groups,
            machine.clk_tck,
            elapsed.as_millis() as u64,
            minute_now(),
            &mut lines,
        );
        if !lines.is_empty() {
            if let Err(e) = append_with_days(&path, &lines, cfg.retention_days) {
                // a full disk: this sample is lost, the next one tries again
                eprintln!("infynitae-tasks: could not write the history: {e}");
            }
        }
        if cfg.log_system {
            let cpu_now = std::fs::read_to_string("/proc/stat")
                .ok()
                .and_then(|s| parse_proc_stat(&s));
            let cpu_pct = prev_cpu.zip(cpu_now).and_then(|(p, c)| cpu_percent(p, c));
            prev_cpu = cpu_now;
            let mem_mb = std::fs::read_to_string("/proc/meminfo")
                .ok()
                .map(|m| parse_meminfo(&m).0 / 1024);
            let cpu_c = cpu_temp_file
                .as_deref()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .and_then(|t| parse_hwmon_temp(&t));
            let gpu = gpu_device.as_deref().map(read_gpu_now);
            let epoch = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let mut row = String::new();
            let _ = writeln!(
                row,
                "{epoch} cpu={} mem_mb={} gpu={} vram_mb={} cpu_c={} gpu_c={} gpu_w={}",
                cpu_pct.map_or_else(|| "-".into(), |v| v.to_string()),
                mem_mb.map_or_else(|| "-".into(), |v| v.to_string()),
                gpu.and_then(|g| g.busy_pct)
                    .map_or_else(|| "-".into(), |v| v.to_string()),
                gpu.and_then(|g| g.vram_used)
                    .map_or_else(|| "-".into(), |v| (v / (1024 * 1024)).to_string()),
                cpu_c.map_or_else(|| "-".into(), |v| v.to_string()),
                gpu.and_then(|g| g.temp_c)
                    .map_or_else(|| "-".into(), |v| v.to_string()),
                gpu.and_then(|g| g.power_w)
                    .map_or_else(|| "-".into(), |v| v.to_string()),
            );
            if let Err(e) = append_capped(&sys_log_path, &row, CAP, KEEP) {
                eprintln!("infynitae-tasks: could not write monitor.log: {e}");
            }
        }
        std::thread::sleep(sleep_for);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::group;
    use crate::state::tests::proc;

    #[test]
    fn sums_the_last_days_by_app_most_cpu_first() {
        let text = "\
100 5 0 Firefox
200 90 30 Stage 5 training
200 2 0 Firefox
garbage line
300 1 4
300 7 1 Firefox
";
        let h = parse(text, 150);
        assert_eq!(h.since, Some(200));
        assert_eq!(
            h.apps,
            [
                Use {
                    name: "Stage 5 training".into(),
                    cpu_s: 90,
                    gpu_s: 30
                },
                Use {
                    name: "Firefox".into(),
                    cpu_s: 9,
                    gpu_s: 1
                },
            ]
        );
        assert_eq!(parse("", 0), History::default());
    }

    #[test]
    fn writes_an_app_once_it_has_used_a_whole_second() {
        let mut procs = vec![
            proc(10, 1, "firefox", Some(0), 0.0, 0),
            proc(11, 10, "Web Content", None, 0.0, 0),
            proc(20, 1, "pipewire", None, 0.0, 0),
        ];
        procs[0].cpu_ticks = 1000;
        procs[1].cpu_ticks = 500;
        procs[1].gpu_ns = Some(4_000_000_000);
        procs[2].cpu_ticks = 7;
        let names = vec!["Firefox".to_string()];
        let mut s = Sampler::default();
        let mut out = String::new();
        s.add(&procs, &group(&procs, &names, 1000), 100.0, 0, 1, &mut out);
        assert_eq!(out, "", "the first read only notes where each process is");

        procs[0].cpu_ticks += 150;
        procs[1].gpu_ns = Some(6_500_000_000);
        procs[2].cpu_ticks += 60;
        // started since the last read: its 0.8 s are new
        let mut fresh = proc(30, 10, "Web Content", None, 0.0, 0);
        fresh.cpu_ticks = 80;
        procs.push(fresh);
        s.add(
            &procs,
            &group(&procs, &names, 1000),
            100.0,
            60_000,
            2,
            &mut out,
        );
        assert_eq!(out, "2 2 2 Firefox\n");

        out.clear();
        procs[2].cpu_ticks += 45;
        s.add(
            &procs,
            &group(&procs, &names, 1000),
            100.0,
            60_000,
            3,
            &mut out,
        );
        assert_eq!(out, "3 1 0 pipewire\n", "0.6 s carried and 0.45 s make one");

        // a GPU busy on several engines at once still counts at most the time that passed
        out.clear();
        procs[1].gpu_ns = Some(200_000_000_000);
        s.add(
            &procs,
            &group(&procs, &names, 1000),
            100.0,
            60_000,
            4,
            &mut out,
        );
        assert_eq!(out, "4 0 60 Firefox\n");
    }

    #[test]
    fn a_cut_drops_old_minutes_then_the_oldest_lines() {
        let text = "1 1 0 a\n5 1 0 b\n6 1 0 c\n7 1 0 d\n";
        assert_eq!(cut(text, 5, 100), "5 1 0 b\n6 1 0 c\n7 1 0 d\n");
        assert_eq!(cut(text, 5, 17), "6 1 0 c\n7 1 0 d\n");
        assert_eq!(cut(text, 5, 16), "6 1 0 c\n7 1 0 d\n");
        assert_eq!(cut(text, 5, 15), "7 1 0 d\n", "no line is kept in part");
        assert_eq!(cut(text, 9, 100), "");
    }

    #[test]
    fn appends_and_cuts_the_file_past_the_cap() {
        let dir =
            std::env::temp_dir().join(format!("infynitae_tasks_history_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("history");
        let now = minute_now();
        append(&path, &format!("{now} 3 0 a\n")).unwrap();
        append(&path, &format!("{now} 4 1 b\n")).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{now} 3 0 a\n{now} 4 1 b\n")
        );
        let line = format!("{now} 1 0 {}\n", "x".repeat(100));
        append(&path, &line.repeat(CAP as usize / line.len() + 1)).unwrap();
        let len = std::fs::metadata(&path).unwrap().len();
        assert!(len <= KEEP as u64 && len > KEEP as u64 - line.len() as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compact_folds_older_days_while_preserving_30_day_totals() {
        const DAY: u64 = 24 * 60;
        let now = 40 * DAY + 500;
        let from = now - DAYS * DAY;
        let recent_from = now - DAY;
        // 29 days ago (3 separate minute lines for same app) + 1 line within last 24h + 1 expired
        let text = format!(
            "{} 10 5 Expired\n\
             {} 12 4 Python\n\
             {} 18 6 Python\n\
             {} 5 0 Firefox\n\
             {} 3 1 Python\n",
            from - 1,
            from + 10,
            from + 20,
            from + 30,
            recent_from + 5,
        );
        let before = parse(&text, from);
        let compacted = compact(&text, from, recent_from, KEEP);
        let after = parse(&compacted, from);
        assert_eq!(
            after, before,
            "compacting must preserve exact 30-day totals"
        );
        // Two minute lines for Python on the same old day collapse into one line
        assert_eq!(compacted.lines().count(), 3);
    }

    #[test]
    fn sampler_counts_kfd_compute_gpu_when_fdinfo_ns_absent() {
        let mut procs = vec![proc(42, 1, "python", None, 0.0, 0)];
        procs[0].cpu_ticks = 100;
        procs[0].gpu_ns = None;
        procs[0].gpu = Some(50.0);
        let mut s = Sampler::default();
        let mut out = String::new();
        s.add(&procs, &group(&procs, &[], 1000), 100.0, 0, 1, &mut out);
        assert_eq!(out, "");

        procs[0].cpu_ticks += 200;
        procs[0].gpu = Some(50.0);
        s.add(
            &procs,
            &group(&procs, &[], 1000),
            100.0,
            60_000,
            2,
            &mut out,
        );
        assert_eq!(out, "2 2 30 python\n");
    }

    #[test]
    fn parses_monitor_config_with_clamping_and_defaults() {
        assert_eq!(parse_monitor_config(""), MonitorConfig::default());
        let cfg = parse_monitor_config(
            "MONITOR_BACKGROUND=\"false\"\nMONITOR_INTERVAL=\"15\"\nMONITOR_RETENTION_DAYS=\"90\"\nMONITOR_LOG_SYSTEM=\"true\"\n",
        );
        assert_eq!(
            cfg,
            MonitorConfig {
                background: false,
                interval_s: 15,
                retention_days: 90,
                log_system: true,
            }
        );
        let clamped =
            parse_monitor_config("MONITOR_INTERVAL=\"1\"\nMONITOR_RETENTION_DAYS=\"999\"\n");
        assert_eq!(clamped.interval_s, 5);
        assert_eq!(clamped.retention_days, 365);
    }
}
