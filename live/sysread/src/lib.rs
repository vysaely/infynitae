//! CPU, memory, GPU and temperature readers from `/proc` and sysfs, shared by the edge's monitor
//! cards (`live/edge-apps/src/cards/monitor.rs`) and the task manager (`live/tasks`). Every root
//! folder is a parameter, so tests read temporary folders.

use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------------------------
// CPU (/proc/stat)

/// `(idle_all, total)` of one `cpu` or `cpuN` line of `/proc/stat`.
fn cpu_line_times(line: &str) -> Option<(u64, u64)> {
    // Linux includes guest and guest_nice in user and nice, so sum only the first 8 columns.
    let mut nums = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(|s| s.parse::<u64>().ok());
    let user = nums.next()??;
    let nice = nums.next()??;
    let system = nums.next()??;
    let idle = nums.next()??;
    let iowait = nums.next().flatten().unwrap_or(0);
    let irq = nums.next().flatten().unwrap_or(0);
    let softirq = nums.next().flatten().unwrap_or(0);
    let steal = nums.next().flatten().unwrap_or(0);
    let total = user
        .saturating_add(nice)
        .saturating_add(system)
        .saturating_add(idle)
        .saturating_add(iowait)
        .saturating_add(irq)
        .saturating_add(softirq)
        .saturating_add(steal);
    let idle_all = idle.saturating_add(iowait);
    Some((idle_all, total))
}

/// Parses aggregate `cpu` totals from `/proc/stat` into `(idle_all, total)`.
pub fn parse_proc_stat(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|l| {
        let t = l.trim_start();
        t == "cpu" || t.starts_with("cpu ") || t.starts_with("cpu\t")
    })?;
    cpu_line_times(line)
}

/// One `(idle_all, total)` per core from the `cpuN` lines of `/proc/stat`, in their order.
pub fn parse_proc_stat_cores(text: &str) -> Vec<(u64, u64)> {
    text.lines()
        .filter(|l| {
            l.strip_prefix("cpu")
                .and_then(|rest| rest.chars().next())
                .is_some_and(|c| c.is_ascii_digit())
        })
        .filter_map(cpu_line_times)
        .collect()
}

/// Computes CPU usage percentage from two `/proc/stat` snapshots `(idle, total)`.
pub fn cpu_percent(prev: (u64, u64), curr: (u64, u64)) -> Option<u8> {
    let d_total = curr.1.checked_sub(prev.1).filter(|&d| d > 0)?;
    let d_idle = curr.0.checked_sub(prev.0)?.min(d_total);
    let busy = d_total - d_idle;
    Some(
        ((busy as f64 / d_total as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8,
    )
}

// ---------------------------------------------------------------------------------------------
// Temperatures (hwmon)

/// Reads the CPU temperature from `k10temp` or `coretemp` inside `hwmon_dir`.
pub fn read_cpu_temp(hwmon_dir: &Path) -> Option<i32> {
    for driver in ["k10temp", "coretemp"] {
        if let Some(file) = find_hwmon_temp_file(hwmon_dir, Some(driver)) {
            if let Ok(content) = std::fs::read_to_string(file) {
                if let Some(temp) = parse_hwmon_temp(&content) {
                    return Some(temp);
                }
            }
        }
    }
    None
}

/// Parses temperature input (millidegrees C or raw degrees C) from a hwmon `temp*_input` file into integer degrees C.
pub fn parse_hwmon_temp(temp_input: &str) -> Option<i32> {
    temp_input
        .trim()
        .trim_end_matches("°C")
        .trim_end_matches('C')
        .trim()
        .parse::<i64>()
        .ok()
        .map(|n| {
            if n.abs() >= 1000 {
                let half = if n >= 0 { 500 } else { -500 };
                ((n + half) / 1000) as i32
            } else {
                n as i32
            }
        })
}

/// Discovers a hwmon directory and temperature file inside `hwmon_parent`, optionally matching `expected_name`.
pub fn find_hwmon_temp_file(hwmon_parent: &Path, expected_name: Option<&str>) -> Option<PathBuf> {
    let Ok(entries) = std::fs::read_dir(hwmon_parent) else {
        return None;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|s| s.starts_with("hwmon"))
        })
        .collect();
    dirs.sort();

    for dir in dirs {
        if let Some(expected) = expected_name {
            let Ok(name) = std::fs::read_to_string(dir.join("name")) else {
                continue;
            };
            if !name.trim().eq_ignore_ascii_case(expected) {
                continue;
            }
        }
        let t1 = dir.join("temp1_input");
        if t1.is_file() {
            return Some(t1);
        }
        if let Ok(files) = std::fs::read_dir(&dir) {
            let mut temps: Vec<PathBuf> = files
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|s| s.starts_with("temp") && s.ends_with("_input"))
                })
                .collect();
            temps.sort();
            if let Some(first_temp) = temps.into_iter().next() {
                return Some(first_temp);
            }
        }
    }
    None
}

/// Reads temperature from a hwmon directory tree under `hwmon_parent`.
pub fn read_hwmon_temp(hwmon_parent: &Path) -> Option<i32> {
    let file = find_hwmon_temp_file(hwmon_parent, None)?;
    let content = std::fs::read_to_string(file).ok()?;
    parse_hwmon_temp(&content)
}

fn find_and_read_hwmon_power(hwmon_parent: &Path) -> Option<(PathBuf, u32)> {
    let entries = std::fs::read_dir(hwmon_parent).ok()?;
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();
    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        for file in ["power1_average", "power1_input"] {
            let path = dir.join(file);
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(uw) = raw.trim().parse::<u64>() {
                    return Some((path, ((uw + 500_000) / 1_000_000) as u32));
                }
            }
        }
    }
    None
}

/// Finds `power1_average` (or `power1_input`) under `hwmon_parent`.
pub fn find_hwmon_power_file(hwmon_parent: &Path) -> Option<PathBuf> {
    find_and_read_hwmon_power(hwmon_parent).map(|(path, _)| path)
}

/// Reads power draw in whole watts from `power1_average` (or `power1_input`) under `hwmon_parent`.
/// Linux hwmon reports power in microwatts.
pub fn read_hwmon_power_w(hwmon_parent: &Path) -> Option<u32> {
    find_and_read_hwmon_power(hwmon_parent).map(|(_, watts)| watts)
}

// ---------------------------------------------------------------------------------------------
// Memory (/proc/meminfo)

/// The number after a `Key:` in a `/proc` file (`"VmRSS:\t 1234 kB"` gives 1234).
pub fn parse_kb_field(line: &str) -> Option<u64> {
    line.split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u64>().ok())
}

/// Parses `/proc/meminfo` lines into `(used_kb, total_kb)`.
pub fn parse_meminfo(out: &str) -> (u64, u64) {
    let mut total_kb: u64 = 0;
    let mut avail_kb: Option<u64> = None;
    let mut free_plus_cache_kb: u64 = 0;

    for raw in out.lines() {
        let line = raw.trim();
        if line.starts_with("MemTotal:") {
            total_kb = parse_kb_field(line).unwrap_or(total_kb);
        } else if line.starts_with("MemAvailable:") {
            avail_kb = parse_kb_field(line);
        } else if line.starts_with("MemFree:")
            || line.starts_with("Buffers:")
            || line.starts_with("Cached:")
        {
            free_plus_cache_kb += parse_kb_field(line).unwrap_or(0);
        }
    }
    let avail = avail_kb.unwrap_or(free_plus_cache_kb);
    let used_kb = total_kb.saturating_sub(avail);
    (used_kb, total_kb)
}

/// Parses `/proc/meminfo` into swap `(used_kb, total_kb)`; `(0, 0)` on a system without swap.
pub fn parse_swap(out: &str) -> (u64, u64) {
    let mut total_kb = 0;
    let mut free_kb = 0;
    for raw in out.lines() {
        let line = raw.trim();
        if line.starts_with("SwapTotal:") {
            total_kb = parse_kb_field(line).unwrap_or(0);
        } else if line.starts_with("SwapFree:") {
            free_kb = parse_kb_field(line).unwrap_or(0);
        }
    }
    (total_kb.saturating_sub(free_kb), total_kb)
}

/// Parses `/proc/meminfo` into the kB the kernel keeps as file cache and can give back
/// (`Buffers` + `Cached` + `SReclaimable`, as `free` counts "buff/cache").
pub fn parse_mem_cache(out: &str) -> u64 {
    out.lines()
        .filter(|l| {
            l.starts_with("Buffers:") || l.starts_with("Cached:") || l.starts_with("SReclaimable:")
        })
        .filter_map(parse_kb_field)
        .sum()
}

// ---------------------------------------------------------------------------------------------
// GPU (/sys/class/drm)

/// Discovers the first DRM card device path with telemetry in `drm_dir` (e.g. `/sys/class/drm`).
pub fn find_drm_card_device(drm_dir: &Path) -> Option<PathBuf> {
    let Ok(entries) = std::fs::read_dir(drm_dir) else {
        return None;
    };
    let mut card_paths: Vec<(u32, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else {
            continue;
        };
        if let Some(num_str) = s.strip_prefix("card") {
            if !num_str.is_empty() && num_str.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(num) = num_str.parse::<u32>() {
                    card_paths.push((num, entry.path()));
                }
            }
        }
    }
    card_paths.sort_by_key(|(num, _)| *num);

    for (_, card_path) in card_paths {
        let d = card_path.join("device");
        if !d.is_dir() {
            continue;
        }
        let has_busy = d.join("gpu_busy_percent").is_file();
        let has_vram = d.join("mem_info_vram_used").is_file();
        let has_temp = find_hwmon_temp_file(&d.join("hwmon"), None).is_some();
        if has_busy || has_vram || has_temp {
            return Some(d);
        }
    }
    None
}

/// What a GPU's driver tells now through sysfs. amdgpu writes all of these; other drivers write
/// some or none, and a value that is not there is `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuNow {
    pub busy_pct: Option<u8>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub temp_c: Option<i32>,
    pub power_w: Option<u32>,
}

/// Reads [`GpuNow`] from a device folder [`find_drm_card_device`] found.
/// Caches resolved `hwmon` temp/power sysfs paths per device to avoid directory scans at 1 Hz.
pub fn read_gpu_now(device: &Path) -> GpuNow {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    #[derive(Clone)]
    struct CachedHwmon {
        temp: Option<PathBuf>,
        power: Option<PathBuf>,
        missing_probed_at: Option<Instant>,
    }

    const MISSING_REPROBE_INTERVAL: Duration = Duration::from_secs(30);
    static HWMON_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedHwmon>>> = OnceLock::new();

    let number = |file: &str| -> Option<u64> {
        std::fs::read_to_string(device.join(file))
            .ok()?
            .trim()
            .parse()
            .ok()
    };

    let cache = HWMON_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let cached = {
        let map = cache.lock().unwrap_or_else(|e| e.into_inner());
        map.get(device).cloned()
    };

    let now = Instant::now();
    let needs_probe = match &cached {
        None => true,
        Some(entry) => {
            (entry.temp.is_none() || entry.power.is_none())
                && entry
                    .missing_probed_at
                    .map(|t| now.saturating_duration_since(t) >= MISSING_REPROBE_INTERVAL)
                    .unwrap_or(true)
        }
    };

    let (temp_path, power_path) = if needs_probe {
        let hwmon = device.join("hwmon");
        let temp = cached
            .as_ref()
            .and_then(|e| e.temp.clone())
            .or_else(|| find_hwmon_temp_file(&hwmon, None));
        let power = cached
            .as_ref()
            .and_then(|e| e.power.clone())
            .or_else(|| find_hwmon_power_file(&hwmon));
        let missing_probed_at = if temp.is_none() || power.is_none() {
            Some(now)
        } else {
            None
        };
        let entry = CachedHwmon {
            temp: temp.clone(),
            power: power.clone(),
            missing_probed_at,
        };
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(device.to_path_buf(), entry);
        (temp, power)
    } else {
        let entry = cached.unwrap();
        (entry.temp, entry.power)
    };

    let temp_c = temp_path
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| parse_hwmon_temp(&s));
    let power_w = power_path
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|uw| ((uw + 500_000) / 1_000_000) as u32);
    if (temp_path.is_some() && temp_c.is_none()) || (power_path.is_some() && power_w.is_none()) {
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(device);
    }

    GpuNow {
        busy_pct: number("gpu_busy_percent").map(|n| n.min(100) as u8),
        vram_used: number("mem_info_vram_used"),
        vram_total: number("mem_info_vram_total"),
        temp_c,
        power_w,
    }
}

/// Looks up `dev` and `rev` (hex strings) in `/usr/share/libdrm/amdgpu.ids` text format.
pub fn lookup_amdgpu_ids(ids_text: &str, dev: &str, rev: &str) -> Option<String> {
    let dev_clean = dev
        .trim()
        .strip_prefix("0x")
        .unwrap_or(dev.trim())
        .to_ascii_uppercase();
    let rev_clean = rev
        .trim()
        .strip_prefix("0x")
        .unwrap_or(rev.trim())
        .to_ascii_uppercase();
    if dev_clean.is_empty() {
        return None;
    }
    for line in ids_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.splitn(3, ',').collect();
        if parts.len() == 3
            && parts[0].trim().eq_ignore_ascii_case(&dev_clean)
            && parts[1].trim().eq_ignore_ascii_case(&rev_clean)
        {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// The GPU's model name ("Radeon RX 9070 XT"): the driver's `product_name`, else the device's
/// line in libdrm's `amdgpu.ids` (`/usr/share/libdrm/amdgpu.ids`), without the leading "AMD ".
/// None when neither names it (Intel and NVIDIA write no `product_name`).
pub fn gpu_model(device: &Path, amdgpu_ids: &Path) -> Option<String> {
    let read = |file: &str| std::fs::read_to_string(device.join(file)).unwrap_or_default();
    let product = read("product_name");
    let name = match product.trim() {
        "" => {
            let ids = std::fs::read_to_string(amdgpu_ids).ok()?;
            let line = lookup_amdgpu_ids(&ids, &read("device"), &read("revision"))?;
            line.splitn(3, ',').nth(2)?.trim().to_string()
        }
        p => p.to_string(),
    };
    let name = name.strip_prefix("AMD ").unwrap_or(&name).trim();
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "infynitae_sysread_{tag}_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_real_proc_stat_and_computes_two_read_delta() {
        let s1 = "\
cpu  1056813 150222 519124 9675566 33200 14459 6853 0 0 9751
cpu0 18198 11488 15647 908306 3989 1191 2821 0 0 1200
";
        let s2 = "\
cpu  1056913 150222 519174 9676416 33200 14459 6853 0 0 9999
cpu0 18298 11488 15697 909156 3989 1191 2821 0 0 1200
";
        let t1 = parse_proc_stat(s1).unwrap();
        let t2 = parse_proc_stat(s2).unwrap();
        assert_eq!(
            t1,
            (
                9675566 + 33200,
                1056813 + 150222 + 519124 + 9675566 + 33200 + 14459 + 6853
            )
        );
        // delta: +100 user, +50 sys, +850 idle => 150 busy / 1000 total = 15% (guest ignored)
        assert_eq!(cpu_percent(t1, t2), Some(15));
        assert_eq!(cpu_percent(t1, t1), None);
        assert_eq!(cpu_percent(t2, t1), None);
        assert_eq!(parse_proc_stat(""), None);
        assert_eq!(parse_proc_stat("cpu broken data here"), None);
        assert_eq!(parse_proc_stat("cpu0 100 0 50 850"), None);
    }

    #[test]
    fn parses_each_core_and_skips_the_total_and_other_lines() {
        let s1 = "\
cpu  300 0 100 1600 0 0 0 0 0 0
cpu0 100 0 50 850 0 0 0 0 0 0
cpu1 200 0 50 750 0 0 0 0 0 0
intr 123456 0 0
ctxt 987654
cpu_extra 1 2 3 4
";
        let s2 = "\
cpu  700 0 100 2200 0 0 0 0 0 0
cpu0 100 0 50 1850 0 0 0 0 0 0
cpu1 600 0 50 1350 0 0 0 0 0 0
";
        let a = parse_proc_stat_cores(s1);
        let b = parse_proc_stat_cores(s2);
        assert_eq!(a, vec![(850, 1000), (750, 1000)]);
        let pct: Vec<Option<u8>> = a.iter().zip(&b).map(|(p, c)| cpu_percent(*p, *c)).collect();
        // core 0 idle the whole second; core 1 busy 400 of 1000
        assert_eq!(pct, vec![Some(0), Some(40)]);
        assert!(parse_proc_stat_cores("cpu  1 2 3 4\n").is_empty());
    }

    #[test]
    fn parses_memory_and_swap_from_meminfo() {
        let meminfo = "\
MemTotal:       32453284 kB
MemFree:         2125112 kB
MemAvailable:   20688720 kB
Buffers:             428 kB
Cached:         20143660 kB
SwapTotal:       8388604 kB
SwapFree:        8126460 kB
";
        assert_eq!(parse_meminfo(meminfo), (32453284 - 20688720, 32453284));
        assert_eq!(parse_swap(meminfo), (8388604 - 8126460, 8388604));
        assert_eq!(parse_swap("MemTotal: 100 kB\n"), (0, 0));
        // SwapCached is not file cache
        assert_eq!(
            parse_mem_cache(&format!(
                "{meminfo}SwapCached: 9 kB\nSReclaimable: 1000 kB\n"
            )),
            428 + 20143660 + 1000
        );
        // without MemAvailable (kernels before 3.14): free, buffers and cache
        assert_eq!(
            parse_meminfo("MemTotal: 1000 kB\nMemFree: 100 kB\nBuffers: 50 kB\nCached: 250 kB\n"),
            (600, 1000)
        );
    }

    #[test]
    fn reads_amdgpu_sysfs_and_nothing_where_a_driver_writes_nothing() {
        let dir = temp_dir("gpu_now");
        let amd = dir.join("card1/device");
        let hwmon = amd.join("hwmon/hwmon3");
        std::fs::create_dir_all(&hwmon).unwrap();
        std::fs::write(amd.join("gpu_busy_percent"), "42\n").unwrap();
        std::fs::write(amd.join("mem_info_vram_used"), "7807320064\n").unwrap();
        std::fs::write(amd.join("mem_info_vram_total"), "17095983104\n").unwrap();
        std::fs::write(hwmon.join("temp1_input"), "61000\n").unwrap();
        std::fs::write(hwmon.join("power1_average"), "185400000\n").unwrap();
        // card0 (an Intel or NVIDIA device folder) has none of the files: it is passed over
        std::fs::create_dir_all(dir.join("card0/device")).unwrap();
        std::fs::create_dir_all(dir.join("card0-DP-1")).unwrap();

        let found = find_drm_card_device(&dir).unwrap();
        assert_eq!(found, amd);
        assert_eq!(
            read_gpu_now(&found),
            GpuNow {
                busy_pct: Some(42),
                vram_used: Some(7807320064),
                vram_total: Some(17095983104),
                temp_c: Some(61),
                power_w: Some(185),
            }
        );
        assert_eq!(read_gpu_now(&dir.join("card0/device")), GpuNow::default());
        assert_eq!(find_drm_card_device(&dir.join("missing")), None);

        // no product_name: the model comes from amdgpu.ids by device and revision
        let ids = dir.join("amdgpu.ids");
        std::fs::write(
            &ids,
            "# List of AMDGPU IDs\n1.0.0\n7550,\tC0,\tAMD Radeon RX 9070 XT\n7550,\tC3,\tAMD Radeon RX 9070\n",
        )
        .unwrap();
        std::fs::write(amd.join("device"), "0x7550\n").unwrap();
        std::fs::write(amd.join("revision"), "0xc0\n").unwrap();
        assert_eq!(gpu_model(&amd, &ids).as_deref(), Some("Radeon RX 9070 XT"));
        std::fs::write(amd.join("product_name"), "AMD Radeon Pro W7800\n").unwrap();
        assert_eq!(gpu_model(&amd, &ids).as_deref(), Some("Radeon Pro W7800"));
        assert_eq!(gpu_model(&dir.join("card0/device"), &ids), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
