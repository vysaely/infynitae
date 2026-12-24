//! The whole machine for the Performance tab: CPU, memory, GPU, drives and network from `/proc`
//! and sysfs, and their last [`LINE`] values. A value the machine does not have is None, and its
//! number is not shown.

use infynitae_sysread::{
    cpu_percent, find_drm_card_device, find_hwmon_temp_file, gpu_model, parse_hwmon_temp,
    parse_mem_cache, parse_meminfo, parse_proc_stat, parse_proc_stat_cores, parse_swap,
    read_gpu_now, GpuNow,
};
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};

/// How many reads a line keeps: the last minute at one read a second.
pub const LINE: usize = 60;

/// The last [`LINE`] values of one line; None where there was no value.
#[derive(Clone, Debug, PartialEq)]
pub struct Series(VecDeque<Option<f32>>);

impl Default for Series {
    fn default() -> Self {
        Series(VecDeque::with_capacity(LINE))
    }
}

impl Series {
    pub fn push(&mut self, v: Option<f32>) {
        if self.0.len() == LINE {
            self.0.pop_front();
        }
        self.0.push_back(v);
    }

    pub fn values(&self) -> impl Iterator<Item = Option<f32>> + '_ {
        self.0.iter().copied()
    }

    pub fn max(&self) -> f32 {
        self.0.iter().flatten().fold(0.0, |a, &b| a.max(b))
    }
}

/// Sectors in `/proc/diskstats` are 512 bytes whatever the disk's own sector size.
const SECTOR: u64 = 512;

/// Bytes read and written by the device `name` in `/proc/diskstats` (fields 6 and 10).
pub fn diskstats_bytes(text: &str, name: &str) -> Option<(u64, u64)> {
    text.lines().find_map(|line| {
        let mut f = line.split_ascii_whitespace();
        if f.nth(2)? != name {
            return None;
        }
        let read: u64 = f.nth(2)?.parse().ok()?;
        let written: u64 = f.nth(3)?.parse().ok()?;
        Some((read.saturating_mul(SECTOR), written.saturating_mul(SECTOR)))
    })
}

/// Sums bytes received and sent over the interfaces `is_wire` accepts, from `/proc/net/dev`.
pub fn parse_net_dev(text: &str, mut is_wire: impl FnMut(&str) -> bool) -> (u64, u64) {
    let mut rx = 0u64;
    let mut tx = 0u64;
    for line in text.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        if !is_wire(name.trim()) {
            continue;
        }
        let mut f = rest.split_ascii_whitespace();
        let r: Option<u64> = f.next().and_then(|v| v.parse().ok());
        let t: Option<u64> = f.nth(7).and_then(|v| v.parse().ok());
        if let (Some(r), Some(t)) = (r, t) {
            rx = rx.saturating_add(r);
            tx = tx.saturating_add(t);
        }
    }
    (rx, tx)
}

/// The value of a Roman numeral from I to XXXIX (docs/DRIVES.md), written the usual way.
pub fn roman_value(s: &str) -> Option<u32> {
    const NUMERALS: [&str; 10] = ["", "I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX"];
    let tens = s.bytes().take_while(|&b| b == b'X').count();
    let rest = &s[tens..];
    let ones = NUMERALS.iter().position(|n| *n == rest)?;
    let v = (tens * 10 + ones) as u32;
    (tens <= 3 && v > 0).then_some(v)
}

/// A drive named by numeral: where it is mounted and the block device under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedDrive {
    pub numeral: String,
    pub mount: PathBuf,
    /// its name in `/proc/diskstats` (`nvme0n1p2`, `dm-0`)
    pub device: String,
}

/// Mount points `x-gvfs-name=<numeral>` names in fstab text (a drive named by hand, `/` as I).
pub fn fstab_numerals(fstab: &str) -> Vec<(PathBuf, String)> {
    fstab
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split_ascii_whitespace().collect();
            let name = f
                .get(3)?
                .split(',')
                .find_map(|o| o.strip_prefix("x-gvfs-name="))?;
            roman_value(name)?;
            Some((PathBuf::from(*f.get(1)?), name.to_string()))
        })
        .collect()
}

/// `/proc/self/mountinfo` escapes spaces and other bytes in paths as `\ooo`.
fn unescape_mount(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && b.len() - i >= 4
            && b[i + 1..i + 4].iter().all(|&c| (b'0'..=b'7').contains(&c))
        {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 4], 8) {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The drives named by numeral among the mounts of `mountinfo`: mounted at `/mnt/<numeral>`, or
/// at a mount point `named` (from fstab) gives a numeral. `resolve` turns a mount source
/// (`/dev/nvme0n1p2`, `/dev/mapper/root`) into its diskstats name. Sorted by numeral.
pub fn named_drives(
    mountinfo: &str,
    named: &[(PathBuf, String)],
    mut resolve: impl FnMut(&str) -> Option<String>,
) -> Vec<NamedDrive> {
    let mut out: Vec<NamedDrive> = Vec::new();
    for line in mountinfo.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let Some(mount) = left.split_ascii_whitespace().nth(4).map(unescape_mount) else {
            continue;
        };
        let Some(source) = right.split_ascii_whitespace().nth(1) else {
            continue;
        };
        let mount = PathBuf::from(mount);
        let numeral = named
            .iter()
            .find(|(m, _)| *m == mount)
            .map(|(_, n)| n.clone())
            .or_else(|| {
                let n = mount.strip_prefix("/mnt").ok()?.to_str()?;
                roman_value(n).map(|_| n.to_string())
            });
        let Some(numeral) = numeral else { continue };
        if out.iter().any(|d| d.numeral == numeral) {
            continue;
        }
        let Some(device) = resolve(&unescape_mount(source)) else {
            continue;
        };
        out.push(NamedDrive {
            numeral,
            mount,
            device,
        });
    }
    out.sort_by_key(|d| roman_value(&d.numeral));
    out
}

/// The CPU's model from `/proc/cpuinfo`, without the words that repeat what the card says.
pub fn cpu_model(cpuinfo: &str) -> Option<String> {
    let raw = cpuinfo
        .lines()
        .find_map(|l| l.strip_prefix("model name")?.split_once(':'))?
        .1;
    let words: Vec<&str> = raw
        .split_ascii_whitespace()
        .filter(|w| {
            !matches!(
                *w,
                "Processor" | "CPU" | "(R)" | "(TM)" | "with" | "Radeon" | "Graphics"
            ) && !w.ends_with("-Core")
                && !w.starts_with('@')
                && !w.ends_with("GHz")
        })
        .map(|w| w.trim_end_matches("(R)").trim_end_matches("(TM)"))
        .collect();
    let s = words.join(" ");
    let s = s.strip_prefix("AMD ").unwrap_or(&s);
    let s = s.strip_prefix("Intel Core ").unwrap_or(s);
    (!s.is_empty()).then(|| s.to_string())
}

/// One read of the machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Now {
    pub cpu: Option<u8>,
    /// per-core CPU percent (populated while Performance tab is shown)
    pub cpu_cores: Vec<u8>,
    /// average clock of the cores and the highest it may reach, kHz
    pub cpu_khz: Option<(u64, u64)>,
    pub cpu_temp: Option<i32>,
    /// kB: in use, file cache, total; swap in use and total
    pub mem: (u64, u64, u64),
    pub swap: (u64, u64),
    pub gpu: Option<GpuNow>,
    /// bytes a second over every whole disk, read plus written
    pub disk: Option<u64>,
    /// each named drive's bytes a second, read plus written, in the order of `drives`
    pub drive_rates: Vec<Option<u64>>,
    /// bytes a second received and sent
    pub net: Option<(u64, u64)>,
}

/// What the machine has, found once.
pub struct SystemReader {
    proc_dir: PathBuf,
    pub cpu_name: Option<String>,
    pub threads: usize,
    pub gpu_name: Option<String>,
    gpu_device: Option<PathBuf>,
    cpu_temp_file: Option<PathBuf>,
    freq_files: Vec<PathBuf>,
    max_khz: Option<u64>,
    disks: Vec<String>,
    wires: Vec<String>,
    pub drives: Vec<NamedDrive>,
    named: Vec<(PathBuf, String)>,
    cpu_prev: Option<(u64, u64)>,
    cpu_cores_prev: Vec<(u64, u64)>,
    disk_prev: Option<u64>,
    drive_prev: Vec<Option<u64>>,
    net_prev: Option<(u64, u64)>,
    reads: u64,
    buf: String,
    pub now: Now,
}

fn has_device(class_dir: &Path, name: &str) -> bool {
    class_dir.join(name).join("device").exists()
}

fn names_with_device(class_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(class_dir) else {
        return Vec::new();
    };
    let mut v: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| has_device(class_dir, n))
        .collect();
    v.sort();
    v
}

fn rate(prev: Option<u64>, now: u64, elapsed_s: f64) -> Option<u64> {
    let p = prev?;
    (elapsed_s > 0.0 && now >= p).then(|| ((now - p) as f64 / elapsed_s).round() as u64)
}

/// How often the mounts are read again for drives plugged in or out, in reads.
const MOUNTS_EVERY: u64 = 5;

impl SystemReader {
    /// Lightweight placeholder with no `/proc` or `/sys` reads (used in Settings mode).
    pub fn empty() -> Self {
        Self {
            proc_dir: PathBuf::new(),
            cpu_name: None,
            threads: 0,
            gpu_name: None,
            gpu_device: None,
            cpu_temp_file: None,
            freq_files: Vec::new(),
            max_khz: None,
            disks: Vec::new(),
            wires: Vec::new(),
            drives: Vec::new(),
            named: Vec::new(),
            cpu_prev: None,
            cpu_cores_prev: Vec::new(),
            disk_prev: None,
            drive_prev: Vec::new(),
            net_prev: None,
            reads: 0,
            buf: String::new(),
            now: Now::default(),
        }
    }

    /// `proc_dir` is `/proc`, `sys_dir` is `/sys`, `fstab` the text of `/etc/fstab`.
    pub fn new(proc_dir: PathBuf, sys_dir: &Path, fstab: &str, amdgpu_ids: &Path) -> Self {
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_default();
        let cpuinfo = read(proc_dir.join("cpuinfo"));
        let gpu_device = find_drm_card_device(&sys_dir.join("class/drm"));
        let cpu_temp_file = ["k10temp", "coretemp"]
            .iter()
            .find_map(|d| find_hwmon_temp_file(&sys_dir.join("class/hwmon"), Some(d)));
        let cpu_dir = sys_dir.join("devices/system/cpu");
        let mut freq_files: Vec<PathBuf> = std::fs::read_dir(&cpu_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .and_then(|n| n.strip_prefix("cpu"))
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
            .map(|e| e.path().join("cpufreq/scaling_cur_freq"))
            .filter(|p| p.is_file())
            .collect();
        freq_files.sort();
        let max_khz = read(cpu_dir.join("cpu0/cpufreq/cpuinfo_max_freq"))
            .trim()
            .parse()
            .ok();
        let mut r = Self {
            cpu_name: cpu_model(&cpuinfo),
            threads: cpuinfo
                .lines()
                .filter(|l| l.starts_with("processor"))
                .count(),
            gpu_name: gpu_device.as_deref().and_then(|d| gpu_model(d, amdgpu_ids)),
            gpu_device,
            cpu_temp_file,
            freq_files,
            max_khz,
            disks: names_with_device(&sys_dir.join("block")),
            wires: names_with_device(&sys_dir.join("class/net")),
            drives: Vec::new(),
            named: fstab_numerals(fstab),
            proc_dir,
            cpu_prev: None,
            cpu_cores_prev: Vec::new(),
            disk_prev: None,
            drive_prev: Vec::new(),
            net_prev: None,
            reads: 0,
            buf: String::new(),
            now: Now::default(),
        };
        r.read_mounts();
        r
    }

    fn read_mounts(&mut self) {
        let text =
            std::fs::read_to_string(self.proc_dir.join("self/mountinfo")).unwrap_or_default();
        let drives = named_drives(&text, &self.named, |source| {
            let real = std::fs::canonicalize(source).ok()?;
            Some(real.file_name()?.to_str()?.to_string())
        });
        if drives != self.drives {
            self.drive_prev = vec![None; drives.len()];
            self.drives = drives;
        }
    }

    fn read_file(&mut self, rel: &str) -> bool {
        self.buf.clear();
        std::fs::File::open(self.proc_dir.join(rel))
            .and_then(|mut f| f.read_to_string(&mut self.buf))
            .is_ok()
    }

    pub fn read(&mut self, elapsed_s: f64) {
        if self.reads > 0 && self.reads.is_multiple_of(MOUNTS_EVERY) {
            self.read_mounts();
        }
        self.reads += 1;
        let mut now = std::mem::take(&mut self.now);
        if self.read_file("stat") {
            let t = parse_proc_stat(&self.buf);
            now.cpu = self.cpu_prev.zip(t).and_then(|(p, c)| cpu_percent(p, c));
            self.cpu_prev = t;
            let cores = parse_proc_stat_cores(&self.buf);
            if self.cpu_cores_prev.len() == cores.len() && !cores.is_empty() {
                now.cpu_cores = self
                    .cpu_cores_prev
                    .iter()
                    .zip(&cores)
                    .map(|(&p, &c)| cpu_percent(p, c).unwrap_or(0))
                    .collect();
            }
            self.cpu_cores_prev = cores;
        }
        if self.read_file("meminfo") {
            let (used, total) = parse_meminfo(&self.buf);
            now.mem = (used, parse_mem_cache(&self.buf), total);
            now.swap = parse_swap(&self.buf);
        }
        now.gpu = self
            .gpu_device
            .as_deref()
            .map(read_gpu_now)
            .filter(|g| *g != GpuNow::default());
        if self.read_file("diskstats") {
            let total: u64 = self
                .disks
                .iter()
                .filter_map(|d| diskstats_bytes(&self.buf, d))
                .map(|(r, w)| r.saturating_add(w))
                .sum();
            now.disk = rate(self.disk_prev, total, elapsed_s);
            self.disk_prev = Some(total);
            now.drive_rates.clear();
            for (i, d) in self.drives.iter().enumerate() {
                let bytes = diskstats_bytes(&self.buf, &d.device).map(|(r, w)| r + w);
                now.drive_rates
                    .push(bytes.and_then(|b| rate(self.drive_prev[i], b, elapsed_s)));
                self.drive_prev[i] = bytes;
            }
        }
        if self.read_file("net/dev") {
            let wires = &self.wires;
            let (rx, tx) = parse_net_dev(&self.buf, |n| wires.iter().any(|w| w == n));
            now.net = match (
                rate(self.net_prev.map(|p| p.0), rx, elapsed_s),
                rate(self.net_prev.map(|p| p.1), tx, elapsed_s),
            ) {
                (Some(d), Some(u)) => Some((d, u)),
                _ => None,
            };
            self.net_prev = Some((rx, tx));
        }
        self.now = now;
    }

    /// The CPU's clock and temperature: only the Performance tab shows them, and they are a
    /// file a core, so they are read while it is open (`shown`) and cleared otherwise.
    pub fn read_cpu_details(&mut self, shown: bool) {
        self.now.cpu_khz = None;
        self.now.cpu_temp = None;
        if !shown {
            return;
        }
        let (mut sum, mut n) = (0u64, 0u64);
        for f in &self.freq_files {
            if let Some(k) = std::fs::read_to_string(f)
                .ok()
                .and_then(|t| t.trim().parse::<u64>().ok())
            {
                sum += k;
                n += 1;
            }
        }
        self.now.cpu_khz = (n > 0).then(|| (sum / n, self.max_khz.unwrap_or(0)));
        self.now.cpu_temp = self
            .cpu_temp_file
            .as_deref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|t| parse_hwmon_temp(&t));
    }

    pub fn has_network(&self) -> bool {
        !self.wires.is_empty()
    }
}

/// Free bytes and the size of the filesystem mounted at `path`.
pub fn space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs writes into the struct we own; `c` is a valid C string for the call
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let f = st.f_frsize as u64;
    Some((st.f_bavail as u64 * f, st.f_blocks as u64 * f))
}

/// Every line the Performance tab draws, in percent of what is there.
#[derive(Debug, Default)]
pub struct Lines {
    pub cpu: Series,
    pub mem: Series,
    pub gpu: Series,
    /// bytes a second, drawn against the highest of the minute
    pub io: Series,
}

impl Lines {
    pub fn push(&mut self, n: &Now) {
        self.cpu.push(n.cpu.map(f32::from));
        self.mem
            .push((n.mem.2 > 0).then(|| n.mem.0 as f32 * 100.0 / n.mem.2 as f32));
        self.gpu.push(n.gpu.and_then(|g| g.busy_pct).map(f32::from));
        let net = n.net.map(|(d, u)| d + u);
        self.io.push(match (n.disk, net) {
            (None, None) => None,
            (a, b) => Some((a.unwrap_or(0) + b.unwrap_or(0)) as f32),
        });
    }
}
