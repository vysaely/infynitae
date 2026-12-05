//! Processes from `/proc`: what each one uses between two reads (CPU, memory, GPU, disk). Files
//! only, no program is run. One path and one text buffer are reused for every file read.

use std::fmt::Write as _;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::rc::Rc;

/// The fields of `/proc/<pid>/stat` the list uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PidStat<'a> {
    pub comm: &'a str,
    pub state: char,
    pub ppid: u32,
    /// user and system CPU time, in clock ticks
    pub cpu_ticks: u64,
    /// clock ticks after boot when it started: with the pid, it tells a process from a later
    /// one that got the same pid
    pub start: u64,
    pub rss_pages: u64,
}

/// Parses `/proc/<pid>/stat`. The name sits between the first `(` and the last `)` and may hold
/// spaces and parentheses itself.
pub fn parse_pid_stat(text: &str) -> Option<PidStat<'_>> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let comm = text.get(open + 1..close)?;
    // field 3 (state) on; man 5 proc numbers them from 1
    let mut f = text.get(close + 1..)?.split_ascii_whitespace();
    let state = f.next()?.chars().next()?;
    let ppid = f.next()?.parse().ok()?;
    let utime: u64 = f.nth(9)?.parse().ok()?; // 14
    let stime: u64 = f.next()?.parse().ok()?; // 15
    let start = f.nth(6)?.parse().ok()?; // 22
    let rss_pages = f.nth(1)?.parse().ok()?; // 24
    Some(PidStat {
        comm,
        state,
        ppid,
        cpu_ticks: utime.saturating_add(stime),
        start,
        rss_pages,
    })
}

/// `(read_bytes, write_bytes)` from `/proc/<pid>/io`: what reached the disk, not the page cache.
pub fn parse_pid_io(text: &str) -> Option<(u64, u64)> {
    let mut read = None;
    let mut write = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("read_bytes:") {
            read = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("write_bytes:") {
            write = v.trim().parse().ok();
        }
    }
    Some((read?, write?))
}

/// One GPU client (an open DRM file) from `/proc/<pid>/fdinfo/<fd>` (the kernel's
/// `drm-usage-stats`): its busy time on every engine and the video memory it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrmClient {
    /// the device (`drm-pdev`, hashed) and `drm-client-id`: one client may be open in several
    /// fds and processes, and is counted once
    pub key: (u64, u64),
    /// nanoseconds the GPU's engines spent on it since it opened; None when the driver does not
    /// say (NVIDIA's own driver)
    pub engine_ns: Option<u64>,
    pub vram: Option<u64>,
}

fn parse_fdinfo_size(v: &str) -> Option<u64> {
    let mut parts = v.split_ascii_whitespace();
    let n: u64 = parts.next()?.parse().ok()?;
    let unit = match parts.next() {
        None => 1,
        Some("KiB") => 1024,
        Some("MiB") => 1024 * 1024,
        Some("GiB") => 1024 * 1024 * 1024,
        Some(_) => return None,
    };
    n.checked_mul(unit)
}

/// Parses a DRM fdinfo; None for a file that is not a DRM client.
pub fn parse_drm_fdinfo(text: &str) -> Option<DrmClient> {
    let mut pdev = std::collections::hash_map::DefaultHasher::new();
    let mut client = None;
    let mut engine_ns: Option<u64> = None;
    let mut resident = None;
    let mut legacy = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key {
            "drm-pdev" => value.hash(&mut pdev),
            "drm-client-id" => client = value.parse().ok(),
            "drm-resident-vram" => resident = parse_fdinfo_size(value),
            // amdgpu before Linux 6.8 wrote only this one
            "drm-memory-vram" => legacy = parse_fdinfo_size(value),
            // "drm-engine-gfx: 1234 ns"; drm-engine-capacity-* are engine counts, not times
            k if k.starts_with("drm-engine-") && !k.starts_with("drm-engine-capacity-") => {
                if let Some(ns) = value
                    .strip_suffix("ns")
                    .and_then(|n| n.trim().parse::<u64>().ok())
                {
                    engine_ns = Some(engine_ns.unwrap_or(0).saturating_add(ns));
                }
            }
            _ => {}
        }
    }
    Some(DrmClient {
        key: (pdev.finish(), client?),
        engine_ns,
        vram: resident.or(legacy),
    })
}

/// The name a process is shown by: its `comm`, unless the kernel cut it at 15 characters,
/// then the program's file name from the command line (`argv[0]`).
pub fn display_name(comm: &str, cmdline: &[u8]) -> String {
    if comm.len() < 15 {
        return comm.to_string();
    }
    let argv0 = cmdline.split(|&b| b == 0).next().unwrap_or(&[]);
    let base = argv0.rsplit(|&b| b == b'/').next().unwrap_or(&[]);
    let base = String::from_utf8_lossy(base);
    // an app that rewrote its command line ("Isolated Web Co" … ) keeps its comm
    if base.starts_with(comm) {
        base.into_owned()
    } else {
        comm.to_string()
    }
}

/// One process and what it used between the last two reads. A value the system did not give
/// (another user's disk use, a GPU driver that does not tell) is None, never 0.
#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub start: u64,
    pub name: Rc<str>,
    pub uid: u32,
    pub state: char,
    /// the installed app (an index into [`crate::apps::Desktop`]) its name is the program of
    pub desktop: Option<u16>,
    pub cpu_ticks: u64,
    /// share of the whole CPU (every core), 0 to 100; None on its first read
    pub cpu: Option<f32>,
    /// resident memory, bytes
    pub mem: u64,
    /// GPU engines' busy time since it opened the GPU, and its share of one GPU now (0 to 100)
    pub gpu_ns: Option<u64>,
    pub gpu: Option<f32>,
    pub vram: Option<u64>,
    /// disk bytes read and written so far, and a second; only for the processes asked for
    pub io: Option<(u64, u64)>,
    pub disk: Option<u64>,
    /// its open GPU files (fd numbers), looked for when it is first read and every
    /// [`FD_SCAN_EVERY`] reads
    pub drm_fds: Vec<u32>,
}

/// How often a process's open files are looked through for GPU clients, in reads: a program
/// opens the GPU when it starts, and listing every fd of 400 processes each second would cost
/// more than the rest of a read.
const FD_SCAN_EVERY: u64 = 30;

/// How many `stat` files stay open between reads, under the usual limit of 1024 open files; the
/// processes past it are opened each read.
const KEPT_FILES: usize = 700;

/// The clock and machine numbers rates need.
#[derive(Clone, Copy, Debug)]
pub struct Machine {
    pub clk_tck: f64,
    pub cpus: f64,
    pub page_size: u64,
    pub uid: u32,
}

impl Machine {
    pub fn this() -> Self {
        // SAFETY: sysconf and getuid read process-wide values and touch no memory of ours
        let (clk_tck, page, cpus, uid) = unsafe {
            (
                libc::sysconf(libc::_SC_CLK_TCK),
                libc::sysconf(libc::_SC_PAGESIZE),
                libc::sysconf(libc::_SC_NPROCESSORS_ONLN),
                libc::getuid(),
            )
        };
        // Linux answers these three names always: sysconf fails only for a name it does not know
        Self {
            clk_tck: clk_tck as f64,
            cpus: cpus as f64,
            page_size: page as u64,
            uid,
        }
    }
}

/// Reads every process under a `/proc` folder, keeping each one between reads for its rates.
pub struct ProcReader {
    proc_dir: String,
    machine: Machine,
    /// the processes of the last read, by pid
    pub procs: Vec<Proc>,
    spare: Vec<Proc>,
    pids: Vec<u32>,
    /// each process's open `stat` file, by pid: reading it again costs half of opening it
    stats: Vec<(u32, File)>,
    spare_stats: Vec<(u32, File)>,
    reads: u64,
    path: String,
    buf: String,
    seen: Vec<(u64, u64)>,
    /// the clients of the process being read
    mine: Vec<(u64, u64)>,
}

impl ProcReader {
    pub fn new(proc_dir: &Path, machine: Machine) -> Self {
        Self {
            proc_dir: proc_dir.to_string_lossy().into_owned(),
            machine,
            procs: Vec::new(),
            spare: Vec::new(),
            pids: Vec::new(),
            stats: Vec::new(),
            spare_stats: Vec::new(),
            reads: 0,
            path: String::new(),
            buf: String::new(),
            seen: Vec::new(),
            mine: Vec::new(),
        }
    }

    fn set_path(&mut self, pid: u32, file: &str) {
        self.path.clear();
        let _ = write!(self.path, "{}/{pid}/{file}", self.proc_dir);
    }

    /// Reads `/proc/<pid>/<file>` into `buf`; false when it is gone or closed to us.
    fn read_file(&mut self, pid: u32, file: &str) -> bool {
        self.set_path(pid, file);
        read_once(&self.path, &mut self.buf)
    }

    /// One read of every process. `elapsed_s` is the time since the last read (0 the first
    /// time); `desktop` names the programs of installed apps; the disk use of `io_for`'s pids is
    /// read (`/proc/<pid>/io` is one more file each, and only one app's is shown).
    pub fn read(
        &mut self,
        elapsed_s: f64,
        desktop: &crate::apps::Desktop,
        io_for: &[u32],
    ) -> &[Proc] {
        let mut pids = std::mem::take(&mut self.pids);
        pids.clear();
        if let Ok(entries) = std::fs::read_dir(&self.proc_dir) {
            pids.extend(
                entries
                    .flatten()
                    .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok()),
            );
        }
        // in pid order: the old list is walked beside it, and a GPU client shared through
        // fork counts for the older process
        pids.sort_unstable();
        let mut old = std::mem::take(&mut self.procs);
        let mut new = std::mem::take(&mut self.spare);
        new.clear();
        self.seen.clear();
        let m = self.machine;
        let per_s = |d: u64| (d as f64 / elapsed_s).round() as u64;
        let mut old_iter = old.drain(..).peekable();
        let mut old_stats = std::mem::take(&mut self.stats);
        let mut stats = std::mem::take(&mut self.spare_stats);
        stats.clear();
        let mut kept = old_stats.drain(..).peekable();
        for &pid in &pids {
            while old_iter.next_if(|p| p.pid < pid).is_some() {}
            while kept.next_if(|s| s.0 < pid).is_some() {}
            // a kept file stays with its process: for a later one with the same pid its read
            // fails, and that one's file is opened
            let mut file = kept
                .next_if(|s| s.0 == pid)
                .map(|s| s.1)
                .filter(|f| read_open(f, &mut self.buf));
            if file.is_none() {
                self.set_path(pid, "stat");
                file = File::open(&self.path)
                    .ok()
                    .filter(|f| read_open(f, &mut self.buf));
            }
            let Some(file) = file else {
                continue; // it ended since the folder was listed
            };
            if stats.len() < KEPT_FILES {
                stats.push((pid, file));
            }
            let Some(stat) = parse_pid_stat(&self.buf) else {
                continue;
            };
            let (ppid, state, ticks, start, rss) = (
                stat.ppid,
                stat.state,
                stat.cpu_ticks,
                stat.start,
                stat.rss_pages,
            );
            let before = old_iter.next_if(|p| p.pid == pid && p.start == start);
            let fresh = before.is_none();
            let mut p = match before {
                Some(mut p) => {
                    if elapsed_s > 0.0 {
                        let d = ticks.saturating_sub(p.cpu_ticks) as f64;
                        p.cpu = Some(
                            ((d / m.clk_tck / elapsed_s / m.cpus.max(1.0)) * 100.0)
                                .clamp(0.0, 100.0) as f32,
                        );
                    }
                    p
                }
                None => {
                    let comm = stat.comm.to_string();
                    use std::os::unix::fs::MetadataExt;
                    self.set_path(pid, "");
                    let Ok(uid) = std::fs::metadata(&self.path).map(|md| md.uid()) else {
                        continue; // it ended
                    };
                    self.set_path(pid, "cmdline");
                    let cmdline = std::fs::read(&self.path).unwrap_or_default();
                    let name = display_name(&comm, &cmdline);
                    let desktop = if uid == m.uid {
                        desktop.find(&name)
                    } else {
                        None
                    };
                    Proc {
                        pid,
                        ppid,
                        start,
                        name: Rc::from(name),
                        uid,
                        state,
                        desktop,
                        cpu_ticks: ticks,
                        cpu: None,
                        mem: 0,
                        gpu_ns: None,
                        gpu: None,
                        vram: None,
                        io: None,
                        disk: None,
                        drm_fds: Vec::new(),
                    }
                }
            };
            p.ppid = ppid;
            p.state = state;
            p.cpu_ticks = ticks;
            p.mem = rss.saturating_mul(m.page_size);

            // another user's io and fds are closed to us: not tried, so no error per process
            let own = p.uid == m.uid;
            if own && io_for.contains(&pid) && self.read_file(pid, "io") {
                let now = parse_pid_io(&self.buf);
                p.disk = match (p.io, now) {
                    (Some(a), Some(b)) if elapsed_s > 0.0 => {
                        Some(per_s(b.0.saturating_sub(a.0) + b.1.saturating_sub(a.1)))
                    }
                    _ => None,
                };
                p.io = now;
            } else {
                p.io = None;
                p.disk = None;
            }
            let kernel = pid == 2 || p.ppid == 2;
            if own && !kernel {
                if fresh || (self.reads + pid as u64).is_multiple_of(FD_SCAN_EVERY) {
                    self.set_path(pid, "fd");
                    list_drm_fds(Path::new(&self.path), &mut p.drm_fds);
                }
                self.read_gpu(&mut p, elapsed_s);
            }
            new.push(p);
        }
        drop(old_iter);
        drop(kept);
        self.spare_stats = old_stats;
        self.stats = stats;
        self.spare = old;
        self.procs = new;
        self.pids = pids;
        self.reads += 1;
        &self.procs
    }

    /// Sums the process's GPU clients not already counted for an older process in this read.
    fn read_gpu(&mut self, p: &mut Proc, elapsed_s: f64) {
        if p.drm_fds.is_empty() {
            p.gpu = None;
            p.gpu_ns = None;
            p.vram = None;
            return;
        }
        let (mut ns, mut vram) = (None::<u64>, None::<u64>);
        self.mine.clear();
        let mut i = 0;
        while i < p.drm_fds.len() {
            let fd = p.drm_fds[i];
            i += 1;
            self.path.clear();
            let _ = write!(self.path, "{}/{}/fdinfo/{fd}", self.proc_dir, p.pid);
            if !read_once(&self.path, &mut self.buf) {
                continue;
            }
            let Some(c) = parse_drm_fdinfo(&self.buf) else {
                continue;
            };
            // another fd of a client this process already showed: not read again until
            // the next look through its fds
            if self.mine.contains(&c.key) {
                i -= 1;
                p.drm_fds.remove(i);
                continue;
            }
            self.mine.push(c.key);
            if self.seen.contains(&c.key) {
                continue;
            }
            self.seen.push(c.key);
            if let Some(n) = c.engine_ns {
                ns = Some(ns.unwrap_or(0).saturating_add(n));
            }
            if let Some(v) = c.vram {
                vram = Some(vram.unwrap_or(0).saturating_add(v));
            }
        }
        p.gpu = match (p.gpu_ns, ns) {
            (Some(a), Some(b)) if elapsed_s > 0.0 && b >= a => {
                Some(((b - a) as f64 / (elapsed_s * 1e9) * 100.0).clamp(0.0, 100.0) as f32)
            }
            _ => None,
        };
        p.gpu_ns = ns;
        p.vram = vram;
    }
}

/// The text of a small `/proc` file in one `read` from its start, into `out`: the kernel gives
/// such a file whole, and asking its size and then reading to the end, as `read_to_string`
/// does, costs twice the calls on the hundreds of files of one tick.
fn read_open(file: &File, out: &mut String) -> bool {
    let mut bytes = [0u8; 4096];
    let Ok(n) = file.read_at(&mut bytes, 0) else {
        return false;
    };
    out.clear();
    out.push_str(&String::from_utf8_lossy(&bytes[..n]));
    true
}

fn read_once(path: &str, out: &mut String) -> bool {
    File::open(path).is_ok_and(|f| read_open(&f, out))
}

/// The fds in a `/proc/<pid>/fd` folder that are open GPU files (`/dev/dri/…`), into `out`.
fn list_drm_fds(fd_dir: &Path, out: &mut Vec<u32>) {
    out.clear();
    let Ok(entries) = std::fs::read_dir(fd_dir) else {
        return;
    };
    for e in entries.flatten() {
        let gpu = std::fs::read_link(e.path()).is_ok_and(|target| {
            target
                .as_os_str()
                .as_encoded_bytes()
                .starts_with(b"/dev/dri/")
        });
        if let Some(fd) = gpu.then(|| e.file_name().to_str()?.parse().ok()).flatten() {
            out.push(fd);
        }
    }
}
