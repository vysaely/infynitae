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

pub const KFD_DIR: &str = "/sys/class/kfd/kfd";

/// GPU compute through AMD's KFD (`/dev/kfd`, what ROCm uses): its queues run past the DRM
/// scheduler, so such a process's fdinfo holds no `drm-engine-*` time at all (the test's recorded
/// sample is a training run with the card busy). The kernel says instead how many compute units
/// its waves fill now: `proc/<pid>/stats_<gpu_id>/cu_occupancy` under `/sys/class/kfd/kfd`.
struct Kfd {
    dir: String,
    /// each GPU's id and its number of compute units, from the topology
    gpus: Vec<(u32, u32)>,
    /// the pids with KFD queues, from the last read
    pids: Vec<u32>,
}

/// A topology node's compute units: `simd_count` over `simd_per_cu`; None for a CPU node.
fn kfd_cus(properties: &str) -> Option<u32> {
    let field = |name: &str| {
        properties.lines().find_map(|l| {
            let (k, v) = l.split_once(' ')?;
            (k == name).then(|| v.trim().parse::<u32>().ok()).flatten()
        })
    };
    field("simd_count")?
        .checked_div(field("simd_per_cu")?)
        .filter(|&n| n > 0)
}

impl Kfd {
    fn new(dir: &Path) -> Self {
        let mut gpus = Vec::new();
        if let Ok(nodes) = std::fs::read_dir(dir.join("topology/nodes")) {
            for n in nodes.flatten() {
                let read = |f: &str| std::fs::read_to_string(n.path().join(f)).unwrap_or_default();
                let id: u32 = read("gpu_id").trim().parse().unwrap_or(0);
                if let Some(cus) = kfd_cus(&read("properties")).filter(|_| id != 0) {
                    gpus.push((id, cus));
                }
            }
        }
        Self {
            dir: dir.to_string_lossy().into_owned(),
            gpus,
            pids: Vec::new(),
        }
    }

    fn list(&mut self) {
        self.pids.clear();
        if self.gpus.is_empty() {
            return;
        }
        if let Ok(entries) = std::fs::read_dir(format!("{}/proc", self.dir)) {
            self.pids.extend(
                entries
                    .flatten()
                    .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok()),
            );
        }
        self.pids.sort_unstable();
    }

    /// The share of the GPUs' compute units the process fills now, 0 to 100; None when it has
    /// no KFD queues.
    fn share(&self, pid: u32, path: &mut String, buf: &mut String) -> Option<f32> {
        self.pids.binary_search(&pid).ok()?;
        let (mut used, mut all) = (0u32, 0u32);
        for &(id, cus) in &self.gpus {
            path.clear();
            let _ = write!(path, "{}/proc/{pid}/stats_{id}/cu_occupancy", self.dir);
            if let Some(n) = read_once(path, buf)
                .then(|| buf.trim().parse::<u32>().ok())
                .flatten()
            {
                used += n.min(cus);
                all += cus;
            }
        }
        (all > 0).then(|| used as f32 / all as f32 * 100.0)
    }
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
    /// GPU engines' busy time since it opened the GPU, and its share of one GPU now (0 to 100):
    /// the engines' time, plus the compute units its KFD queues fill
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
    /// last seen `(pid, start, comm_hash)` per process, to detect `execve()` without reallocating
    comms: Vec<(u32, u64, u64)>,
    spare_comms: Vec<(u32, u64, u64)>,
    kfd: Kfd,
}

fn comm_hash(comm: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in comm.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl ProcReader {
    /// `kfd_dir` is `/sys/class/kfd/kfd`; a machine without it shows no KFD compute.
    pub fn new(proc_dir: &Path, kfd_dir: &Path, machine: Machine) -> Self {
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
            comms: Vec::new(),
            spare_comms: Vec::new(),
            kfd: Kfd::new(kfd_dir),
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
        self.kfd.list();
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
        let mut old_comms = std::mem::take(&mut self.comms);
        let mut comms = std::mem::take(&mut self.spare_comms);
        comms.clear();
        let mut comm_iter = old_comms.drain(..).peekable();
        for &pid in &pids {
            while old_iter.next_if(|p| p.pid < pid).is_some() {}
            while kept.next_if(|s| s.0 < pid).is_some() {}
            while comm_iter.next_if(|c| c.0 < pid).is_some() {}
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
            let prev_comm = comm_iter
                .next_if(|c| c.0 == pid && c.1 == start)
                .map(|c| c.2);
            let cur_comm_hash = comm_hash(stat.comm);
            let fresh = before.is_none();
            let mut p = match before {
                Some(mut p) => {
                    if prev_comm != Some(cur_comm_hash) {
                        let comm = stat.comm.to_string();
                        self.set_path(pid, "cmdline");
                        let cmdline = std::fs::read(&self.path).unwrap_or_default();
                        let name = display_name(&comm, &cmdline);
                        p.desktop = if p.uid == m.uid {
                            desktop.find(&name)
                        } else {
                            None
                        };
                        p.name = Rc::from(name);
                    }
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
                if let Some(c) = self.kfd.share(pid, &mut self.path, &mut self.buf) {
                    p.gpu = Some((p.gpu.unwrap_or(0.0) + c).min(100.0));
                }
            }
            comms.push((pid, start, cur_comm_hash));
            new.push(p);
        }
        drop(old_iter);
        drop(kept);
        drop(comm_iter);
        self.spare_comms = old_comms;
        self.comms = comms;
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

/// Resident memory of its own, of files it maps, and shared, in bytes.
pub type Memory = (u64, u64, u64);

/// What the details panel shows of the chosen process, read from its own files only while it is
/// chosen. A file the system closes to us (another user's `exe`, `cwd`) gives None.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Details {
    pub pid: u32,
    pub start: u64,
    pub user: Option<String>,
    pub threads: Option<u32>,
    /// -20 runs first, 19 last
    pub nice: Option<i32>,
    pub memory: Option<Memory>,
    /// bytes moved out to swap
    pub swap: Option<u64>,
    /// its open files, and how many of them are network or local sockets
    pub files: Option<(u32, u32)>,
    /// the arguments joined by spaces; empty for a kernel thread
    pub command: String,
    pub exe: Option<String>,
    pub cwd: Option<String>,
    /// the cgroup it runs in, as systemd names it (`app-firefox@….service`, `session-2.scope`)
    pub unit: Option<String>,
    /// the Flatpak app id, when it runs in one
    pub flatpak: Option<String>,
}

/// What `/proc/<pid>/status` says of a process.
#[derive(Debug, PartialEq, Eq)]
pub struct Status {
    pub threads: Option<u32>,
    pub uid: Option<u32>,
    /// RssAnon, RssFile, RssShmem in bytes
    pub memory: Option<Memory>,
    /// VmSwap in bytes
    pub swap: Option<u64>,
}

pub fn parse_status(text: &str) -> Status {
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|v| v.split_ascii_whitespace().next()?.parse::<u64>().ok())
    };
    let kib = |name| field(name).map(|v| v * 1024);
    let memory = match (kib("RssAnon"), kib("RssFile"), kib("RssShmem")) {
        (Some(a), Some(f), Some(s)) => Some((a, f, s)),
        _ => None,
    };
    Status {
        threads: field("Threads").and_then(|v| u32::try_from(v).ok()),
        uid: field("Uid").and_then(|v| u32::try_from(v).ok()),
        memory,
        swap: kib("VmSwap"),
    }
}

/// How many files a process has open under its `fd` folder, and how many of them are sockets;
/// None when the folder is closed to us (another user's process).
pub fn count_files(fd_dir: &Path) -> Option<(u32, u32)> {
    let dir = std::fs::read_dir(fd_dir).ok()?;
    let (mut files, mut sockets) = (0, 0);
    for entry in dir.flatten() {
        files += 1;
        // the link of a socket reads "socket:[<inode>]"
        if std::fs::read_link(entry.path())
            .is_ok_and(|l| l.as_os_str().as_encoded_bytes().starts_with(b"socket:"))
        {
            sockets += 1;
        }
    }
    Some((files, sockets))
}

/// The nice value, field 19 of `/proc/<pid>/stat`.
pub fn parse_nice(stat: &str) -> Option<i32> {
    let close = stat.rfind(')')?;
    // field 3 is the first after the name
    stat.get(close + 1..)?
        .split_ascii_whitespace()
        .nth(19 - 3)?
        .parse()
        .ok()
}

/// The unit and the Flatpak app id from `/proc/<pid>/cgroup` (the cgroup v2 line `0::/…`).
pub fn parse_cgroup(text: &str) -> (Option<String>, Option<String>) {
    let Some(path) = text.lines().find_map(|l| l.strip_prefix("0::")) else {
        return (None, None);
    };
    let unit = path.rsplit('/').next().filter(|u| !u.is_empty());
    // flatpak run names its scope app-flatpak-<app id>-<number>.scope
    let flatpak = unit
        .and_then(|u| u.strip_prefix("app-flatpak-")?.strip_suffix(".scope"))
        .and_then(|u| u.rsplit_once('-'))
        .map(|(id, _)| id.to_string());
    (unit.map(str::to_string), flatpak)
}

/// The name of `uid` in a passwd file's text.
pub fn user_name(passwd: &str, uid: u32) -> Option<String> {
    passwd.lines().find_map(|l| {
        let mut f = l.split(':');
        let name = f.next()?;
        (f.nth(1)?.parse() == Ok(uid)).then(|| name.to_string())
    })
}

/// The details of process `pid` under a `/proc` folder; None when it ended, or when its pid now
/// belongs to a later process than the one that started at `start`.
pub fn read_details(proc_dir: &Path, pid: u32, start: u64, passwd: &str) -> Option<Details> {
    let dir = proc_dir.join(pid.to_string());
    let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
    if parse_pid_stat(&stat)?.start != start {
        return None;
    }
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).ok();
    let link = |f: &str| {
        std::fs::read_link(dir.join(f))
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    };
    let status = parse_status(&read("status").unwrap_or_default());
    let (unit, flatpak) = parse_cgroup(&read("cgroup").unwrap_or_default());
    let command = std::fs::read(dir.join("cmdline"))
        .map(|b| {
            b.split(|&c| c == 0)
                .filter(|a| !a.is_empty())
                .map(String::from_utf8_lossy)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    Some(Details {
        pid,
        start,
        user: status.uid.and_then(|u| user_name(passwd, u)),
        threads: status.threads,
        nice: parse_nice(&stat),
        memory: status.memory,
        swap: status.swap,
        files: count_files(&dir.join("fd")),
        command,
        exe: link("exe"),
        cwd: link("cwd"),
        unit,
        flatpak,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    /// `/proc/99547/fdinfo/7` of a ROCm training run (PyTorch) on a Radeon RX 7900 GRE while
    /// the card was 100 % busy (gpu_busy_percent), recorded 2026-12-06; the size lines of other
    /// memory kinds left out.
    const ROCM_FDINFO: &str = "pos:\t0
flags:\t02100002
mnt_id:\t30
ino:\t653
drm-driver:\tamdgpu
drm-client-id:\t2794
drm-pdev:\t0000:03:00.0
pasid:\t2793
drm-total-gtt:\t2097152 KiB
drm-resident-gtt:\t2097152 KiB
drm-total-vram:\t10414000 KiB
drm-shared-vram:\t0
drm-resident-vram:\t10414000 KiB
drm-purgeable-vram:\t0
drm-memory-vram:\t10414000 KiB
drm-memory-gtt: \t2097152 KiB
amd-evicted-vram:\t0 KiB
amd-requested-vram:\t10414000 KiB
";

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("infynitae-tasks-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A `/proc` with one process of ours holding the GPU, and a KFD folder where its waves fill
    /// `cus` of the card's 64 compute units (the 7900 GRE's topology numbers).
    fn rocm_machine(name: &str, cus: &str) -> (PathBuf, PathBuf) {
        let root = temp_dir(name);
        let pid = root.join("proc/99547");
        fs::create_dir_all(pid.join("fd")).unwrap();
        fs::create_dir_all(pid.join("fdinfo")).unwrap();
        fs::write(
            pid.join("stat"),
            "99547 (python) R 99540 99540 99540 0 -1 4194304 534004 921 18458 4 133367 93193 0 0 \
             20 0 31 0 1897820 97031114752 1361309 18446744073709551615\n",
        )
        .unwrap();
        fs::write(pid.join("cmdline"), "python\0train.py\0").unwrap();
        std::os::unix::fs::symlink("/dev/dri/renderD128", pid.join("fd/7")).unwrap();
        fs::write(pid.join("fdinfo/7"), ROCM_FDINFO).unwrap();
        let kfd = root.join("kfd");
        let node = kfd.join("topology/nodes/1");
        fs::create_dir_all(&node).unwrap();
        fs::write(node.join("gpu_id"), "28946\n").unwrap();
        fs::write(
            node.join("properties"),
            "simd_count 128\nmax_waves_per_simd 16\nsimd_per_cu 2\n",
        )
        .unwrap();
        let cpu = kfd.join("topology/nodes/0");
        fs::create_dir_all(&cpu).unwrap();
        fs::write(cpu.join("gpu_id"), "0\n").unwrap();
        fs::write(cpu.join("properties"), "simd_count 0\nsimd_per_cu 0\n").unwrap();
        let stats = kfd.join("proc/99547/stats_28946");
        fs::create_dir_all(&stats).unwrap();
        fs::write(stats.join("cu_occupancy"), cus).unwrap();
        (root.join("proc"), kfd)
    }

    #[test]
    fn a_rocm_process_fdinfo_has_no_engine_time_but_its_vram() {
        let c = parse_drm_fdinfo(ROCM_FDINFO).unwrap();
        assert_eq!(c.engine_ns, None);
        assert_eq!(c.vram, Some(10_414_000 * 1024));
    }

    #[test]
    fn a_rocm_process_gpu_share_is_the_compute_units_it_fills() {
        let (proc_dir, kfd) = rocm_machine("kfd-share", "16\n");
        let mut r = ProcReader::new(&proc_dir, &kfd, Machine::this());
        let p = &r.read(1.0, &crate::apps::Desktop::default(), &[])[0];
        assert_eq!(p.gpu, Some(25.0));
        assert_eq!(p.vram, Some(10_414_000 * 1024));
        let _ = fs::remove_dir_all(proc_dir.parent().unwrap());
    }

    #[test]
    fn without_kfd_a_rocm_process_shows_no_gpu_share() {
        let (proc_dir, kfd) = rocm_machine("kfd-none", "16\n");
        fs::remove_dir_all(&kfd).unwrap();
        let mut r = ProcReader::new(&proc_dir, &kfd, Machine::this());
        let p = &r.read(1.0, &crate::apps::Desktop::default(), &[])[0];
        assert_eq!(p.gpu, None);
        let _ = fs::remove_dir_all(proc_dir.parent().unwrap());
    }

    /// A `/proc` with one process at nice 5 running in a Flatpak scope.
    fn one_process(name: &str) -> PathBuf {
        let proc_dir = temp_dir(name).join("proc");
        let pid = proc_dir.join("4242");
        fs::create_dir_all(&pid).unwrap();
        fs::write(
            pid.join("stat"),
            "4242 (firefox) S 4200 4242 4242 0 -1 4194304 534004 921 18458 4 133367 93193 0 0 \
             25 5 31 0 1897820 97031114752 1361309 18446744073709551615\n",
        )
        .unwrap();
        fs::write(
            pid.join("status"),
            "Name:\tfirefox\nUid:\t1000\t1000\t1000\t1000\nRssAnon:\t  204800 kB\n\
             RssFile:\t   10240 kB\nRssShmem:\t    2048 kB\nVmSwap:\t    4096 kB\nThreads:\t31\n",
        )
        .unwrap();
        fs::write(pid.join("cmdline"), b"/app/firefox\0--new-window\0\0").unwrap();
        fs::write(
            pid.join("cgroup"),
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/\
             app-flatpak-org.mozilla.firefox-1234.scope\n",
        )
        .unwrap();
        std::os::unix::fs::symlink("/app/lib/firefox/firefox", pid.join("exe")).unwrap();
        let fd = pid.join("fd");
        fs::create_dir(&fd).unwrap();
        for (n, to) in [
            ("0", "/dev/null"),
            ("3", "socket:[81234]"),
            ("4", "socket:[81235]"),
        ] {
            std::os::unix::fs::symlink(to, fd.join(n)).unwrap();
        }
        proc_dir
    }

    #[test]
    fn the_chosen_process_details_come_from_its_own_files() {
        let proc_dir = one_process("details");
        let passwd = "root:x:0:0::/root:/bin/sh\nvy:x:1000:1000::/home/vy:/bin/sh\n";
        let d = read_details(&proc_dir, 4242, 1897820, passwd).unwrap();
        assert_eq!(d.user.as_deref(), Some("vy"));
        assert_eq!(d.threads, Some(31));
        assert_eq!(d.nice, Some(5));
        assert_eq!(d.memory, Some((200 << 20, 10 << 20, 2 << 20)));
        assert_eq!(d.swap, Some(4 << 20));
        assert_eq!(d.command, "/app/firefox --new-window");
        assert_eq!(d.exe.as_deref(), Some("/app/lib/firefox/firefox"));
        // no cwd link in the fixture: as for another user's process, it is not shown
        assert_eq!(d.cwd, None);
        assert_eq!(
            d.unit.as_deref(),
            Some("app-flatpak-org.mozilla.firefox-1234.scope")
        );
        assert_eq!(d.flatpak.as_deref(), Some("org.mozilla.firefox"));
        let _ = fs::remove_dir_all(proc_dir.parent().unwrap());
    }

    #[test]
    fn open_files_count_the_sockets_among_them() {
        let proc_dir = one_process("files");
        assert_eq!(count_files(&proc_dir.join("4242/fd")), Some((3, 2)));
        let _ = fs::remove_dir_all(proc_dir.parent().unwrap());
    }

    #[test]
    fn a_closed_fd_folder_gives_no_file_count() {
        let proc_dir = one_process("no-fd");
        assert_eq!(count_files(&proc_dir.join("4242/no-such-folder")), None);
        let _ = fs::remove_dir_all(proc_dir.parent().unwrap());
    }

    #[test]
    fn a_pid_taken_by_a_later_process_gives_no_details() {
        let proc_dir = one_process("reused");
        assert_eq!(read_details(&proc_dir, 4242, 1, ""), None);
        assert_eq!(read_details(&proc_dir, 4243, 1897820, ""), None);
        let _ = fs::remove_dir_all(proc_dir.parent().unwrap());
    }

    #[test]
    fn a_service_cgroup_names_its_unit_and_no_flatpak() {
        let (unit, flatpak) = parse_cgroup("0::/system.slice/sshd.service\n");
        assert_eq!(unit.as_deref(), Some("sshd.service"));
        assert_eq!(flatpak, None);
    }
}
