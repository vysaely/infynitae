//! Live mount watcher (`/proc/self/mountinfo` `POLLPRI`) and removable/user drive discovery &
//! actions (Open, Unmount/Eject via `infynitae-automount eject` or `udisksctl`, and Format via
//! `infynitae-format-drive`). Carries no Wayland or Cairo dependency.

use crate::manager::launch::{find_executable, system_search_dirs, LaunchCmd};
use crate::places::{
    read_disk_by_label_from, roman_to_number, statvfs_sizes, unescape_octal, DrivePlace,
    ParsedMount,
};
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountInfoEntry {
    pub mount_point: String,
    pub fs_type: String,
    pub device: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FstabEntry {
    pub gvfs_show: bool,
    pub gvfs_hide: bool,
    pub gvfs_name: Option<String>,
    pub removable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EjectPlan {
    pub steps: Vec<LaunchCmd>,
    /// When true, failure of steps after the first (e.g. `udisksctl power-off` on a card reader
    /// that does not support power-off) does not turn an already-unmounted drive into an error.
    pub best_effort_tail: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveEntry {
    pub name: String,
    pub mount_point: PathBuf,
    pub device: Option<String>,
    pub removable: bool,
    pub mounted: bool,
    pub total_bytes: u64,
    pub available_bytes: u64,
}

impl DriveEntry {
    pub fn into_drive_place(self) -> DrivePlace {
        DrivePlace {
            name: self.name,
            mount_point: self.mount_point,
            device: self.device.unwrap_or_default(),
            removable: self.removable,
            mounted: self.mounted,
            total_bytes: self.total_bytes,
            available_bytes: self.available_bytes,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveActionResult {
    pub message: String,
    pub is_error: bool,
    pub reload_places: bool,
    pub navigate_to: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountPollEvent {
    Changed,
    Stopped,
    Timeout,
}

/// Parses Linux `/proc/self/mountinfo` lines into structured mount entries, unescaping octal
/// sequences such as `\040` in mount points and source devices.
pub fn parse_mountinfo(text: &str) -> Vec<MountInfoEntry> {
    let mut entries = Vec::new();
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 7 {
            continue;
        }
        let mount_point = unescape_octal(tokens[4]);
        let Some(sep_idx) = tokens.iter().position(|&t| t == "-") else {
            continue;
        };
        let Some(&fs_type) = tokens.get(sep_idx + 1) else {
            continue;
        };
        let Some(&device_raw) = tokens.get(sep_idx + 2) else {
            continue;
        };
        entries.push(MountInfoEntry {
            mount_point,
            fs_type: fs_type.to_string(),
            device: unescape_octal(device_raw),
        });
    }
    entries
}

/// Parses `/etc/fstab`, capturing `x-gvfs-show`, `x-gvfs-hide`, `x-gvfs-name=`, and the
/// `# removable:` / `# fixed:` markers written inside `# infynitae drives: begin`..`end`.
pub fn parse_fstab_entries(fstab_text: &str) -> HashMap<String, FstabEntry> {
    let mut map = HashMap::new();
    let mut in_infynitae_block = false;
    let mut pending_removable: Option<bool> = None;

    for raw in fstab_text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line == "# infynitae drives: begin" {
            in_infynitae_block = true;
            pending_removable = None;
            continue;
        }
        if line == "# infynitae drives: end" {
            in_infynitae_block = false;
            pending_removable = None;
            continue;
        }
        if line.starts_with('#') {
            if in_infynitae_block {
                if line.starts_with("# removable:") {
                    pending_removable = Some(true);
                } else if line.starts_with("# fixed:") {
                    pending_removable = Some(false);
                }
            }
            continue;
        }

        let parts: Vec<&str> = line.split_whitespace().collect();
        let removable = pending_removable.take().unwrap_or(false);
        if parts.len() < 4 {
            continue;
        }
        let mount_point = unescape_octal(parts[1]);
        let options = parts[3];
        let mut gvfs_show = false;
        let mut gvfs_hide = false;
        let mut gvfs_name = None;
        for opt in options.split(',') {
            if opt == "x-gvfs-show" {
                gvfs_show = true;
            } else if opt == "x-gvfs-hide" {
                gvfs_hide = true;
            } else if let Some(name) = opt.strip_prefix("x-gvfs-name=") {
                gvfs_name = Some(unescape_octal(name));
            }
        }
        map.insert(
            mount_point,
            FstabEntry {
                gvfs_show,
                gvfs_hide,
                gvfs_name,
                removable,
            },
        );
    }
    map
}

fn is_virtual_fs(fs_type: &str) -> bool {
    matches!(
        fs_type,
        "autofs"
            | "proc"
            | "sysfs"
            | "devtmpfs"
            | "devpts"
            | "tmpfs"
            | "cgroup"
            | "cgroup2"
            | "pstore"
            | "securityfs"
            | "debugfs"
            | "tracefs"
            | "rpc_pipefs"
            | "configfs"
            | "efivarfs"
            | "mqueue"
            | "hugetlbfs"
            | "overlay"
            | "nsfs"
            | "bpf"
            | "fusectl"
    )
}

fn is_user_media_mount(mount_point: &str, user: &str) -> bool {
    let Some(rest) = mount_point.strip_prefix("/run/media/") else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    if let Some((owner, sub)) = rest.split_once('/') {
        !sub.is_empty() && (user.is_empty() || owner == user)
    } else {
        // Direct mount under /run/media/<name> (skip /run/media/<user> container dir).
        user.is_empty() || rest != user
    }
}

fn is_mnt_mount(mount_point: &str) -> bool {
    mount_point
        .strip_prefix("/mnt/")
        .is_some_and(|rest| !rest.is_empty())
}

fn mount_last_part(mount_point: &str) -> String {
    let trimmed = mount_point.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.rsplit('/').next().unwrap_or(trimmed).to_string()
    }
}

/// Discovers mounted drives to show in Places from `/proc/self/mountinfo` and `/etc/fstab`:
/// - fstab entries marked `x-gvfs-show` (including `/` and Roman-numeral drives)
/// - user/removable mounts under `/run/media/*` and `/mnt/*` (ignoring `autofs` and virtual FS)
pub fn discover_mounts(
    mountinfo: &str,
    fstab: &str,
    user: &str,
    labels: &HashMap<String, String>,
) -> Vec<ParsedMount> {
    let fstab_map = parse_fstab_entries(fstab);
    let mut mounts_by_point: HashMap<String, (String, bool)> = HashMap::new();

    for entry in parse_mountinfo(mountinfo) {
        // Systemd automount triggers appear as autofs before the real drive mounts.
        if entry.fs_type == "autofs" {
            continue;
        }

        if let Some(fe) = fstab_map.get(&entry.mount_point) {
            if fe.gvfs_hide {
                continue;
            }
            if fe.gvfs_show {
                mounts_by_point.insert(entry.mount_point, (entry.device, fe.removable));
                continue;
            }
            if is_mnt_mount(&entry.mount_point) && !is_virtual_fs(&entry.fs_type) {
                mounts_by_point.insert(entry.mount_point, (entry.device, fe.removable));
            }
            continue;
        }

        if is_virtual_fs(&entry.fs_type) {
            continue;
        }
        if is_user_media_mount(&entry.mount_point, user) || is_mnt_mount(&entry.mount_point) {
            mounts_by_point.insert(entry.mount_point, (entry.device, true));
        }
    }

    let mut result = Vec::with_capacity(mounts_by_point.len());
    for (mount_point, (device, removable)) in mounts_by_point {
        let fstab_name = fstab_map
            .get(&mount_point)
            .and_then(|e| e.gvfs_name.as_ref())
            .filter(|n| !n.is_empty())
            .cloned();
        let name = fstab_name
            .or_else(|| labels.get(&device).cloned())
            .unwrap_or_else(|| mount_last_part(&mount_point));
        result.push(ParsedMount {
            name,
            mount_point,
            device,
            removable,
        });
    }

    result.sort_by(|a, b| {
        let a_num = roman_to_number(&a.name);
        let b_num = roman_to_number(&b.name);
        match (a_num, b_num) {
            (Some(na), Some(nb)) => na.cmp(&nb).then_with(|| a.name.cmp(&b.name)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.name.cmp(&b.name),
        }
    });

    result
}

/// Loads drive entries from injectable mountinfo, fstab, and by-label paths (used both by the
/// live system loader and by offline unit tests).
pub fn load_drives_from_paths(
    root: &Path,
    mountinfo_path: &Path,
    fstab_path: &Path,
    by_label_dir: &Path,
    user: &str,
) -> Vec<DrivePlace> {
    let mountinfo = fs::read_to_string(mountinfo_path).unwrap_or_default();
    let fstab = fs::read_to_string(fstab_path).unwrap_or_default();
    let labels = read_disk_by_label_from(by_label_dir, root);
    let parsed = discover_mounts(&mountinfo, &fstab, user, &labels);

    let mut drives = Vec::with_capacity(parsed.len());
    for p in parsed {
        let stat_path = if root == Path::new("/") {
            PathBuf::from(&p.mount_point)
        } else {
            root.join(p.mount_point.trim_start_matches('/'))
        };
        let (total_bytes, available_bytes) = statvfs_sizes(&stat_path).unwrap_or((0, 0));
        drives.push(DrivePlace {
            name: p.name,
            mount_point: PathBuf::from(p.mount_point),
            device: p.device,
            removable: p.removable,
            mounted: true,
            total_bytes,
            available_bytes,
        });
    }
    drives
}

const ONE_GIB: u64 = 1024 * 1024 * 1024;

fn json_bool(val: Option<&serde_json::Value>) -> bool {
    match val {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0) != 0,
        Some(serde_json::Value::String(s)) => {
            matches!(s.trim(), "1" | "true" | "TRUE" | "yes")
        }
        _ => false,
    }
}

fn json_u64(val: Option<&serde_json::Value>) -> u64 {
    match val {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

fn collect_lsblk_unmounted(
    nodes: &[serde_json::Value],
    mounted_devices: &HashSet<String>,
    out: &mut Vec<DriveEntry>,
) {
    for node in nodes {
        let Some(obj) = node.as_object() else {
            continue;
        };
        let children = obj
            .get("children")
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if !children.is_empty() {
            collect_lsblk_unmounted(children, mounted_devices, out);
        }

        let dev_type = obj
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let is_candidate_type = dev_type == "part" || (dev_type == "disk" && children.is_empty());
        if !is_candidate_type {
            continue;
        }

        let mountpoint = obj
            .get("mountpoint")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if !mountpoint.is_empty() {
            continue;
        }

        let fstype = obj
            .get("fstype")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if fstype.is_empty()
            || matches!(
                fstype,
                "swap" | "crypto_LUKS" | "LVM2_member" | "linux_raid_member" | "BitLocker"
            )
        {
            continue;
        }

        let size = json_u64(obj.get("size"));
        let removable = json_bool(obj.get("rm"));
        if fstype == "vfat" && size < ONE_GIB && !removable {
            continue;
        }

        let raw_name = obj
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let dev_path = obj
            .get("path")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| (!raw_name.is_empty()).then(|| format!("/dev/{raw_name}")));
        let Some(dev_path) = dev_path else {
            continue;
        };
        if mounted_devices.contains(&dev_path) {
            continue;
        }

        let label = obj
            .get("label")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let name = label
            .or_else(|| (!raw_name.is_empty()).then_some(raw_name))
            .unwrap_or(dev_path.as_str())
            .to_string();

        out.push(DriveEntry {
            name,
            mount_point: PathBuf::new(),
            device: Some(dev_path),
            removable,
            mounted: false,
            total_bytes: size,
            available_bytes: 0,
        });
    }
}

/// Parses `lsblk -J -b -o NAME,PATH,LABEL,FSTYPE,SIZE,RM,MOUNTPOINT,TYPE` output and returns
/// unmounted partitions that can be mounted by the user.
pub fn parse_lsblk_unmounted_json(
    json: &str,
    mounted_devices: &HashSet<String>,
) -> Vec<DriveEntry> {
    if json.trim().is_empty() {
        return Vec::new();
    }
    let Ok(root) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(devices) = root
        .get("blockdevices")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_lsblk_unmounted(devices, mounted_devices, &mut out);
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Discovers unmounted block devices by running `lsblk -J -b -o ...`.
/// Returns an empty list gracefully if `lsblk` is absent or exits with an error.
pub fn discover_unmounted_drives(mounted_devices: &HashSet<String>) -> Vec<DriveEntry> {
    let Ok(out) = Command::new("lsblk")
        .args([
            "-J",
            "-b",
            "-o",
            "NAME,PATH,LABEL,FSTYPE,SIZE,RM,MOUNTPOINT,TYPE",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_lsblk_unmounted_json(&text, mounted_devices)
}

pub fn load_system_drives() -> Vec<DrivePlace> {
    let user = std::env::var("USER")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("LOGNAME").ok().filter(|s| !s.is_empty()))
        .unwrap_or_default();
    let mut drives = load_drives_from_paths(
        Path::new("/"),
        Path::new("/proc/self/mountinfo"),
        Path::new("/etc/fstab"),
        Path::new("/dev/disk/by-label"),
        &user,
    );

    let mut mounted_devices: HashSet<String> = drives
        .iter()
        .filter(|d| !d.device.is_empty())
        .map(|d| d.device.clone())
        .collect();
    if let Ok(mountinfo) = fs::read_to_string("/proc/self/mountinfo") {
        for m in parse_mountinfo(&mountinfo) {
            if m.device.starts_with("/dev/") {
                mounted_devices.insert(m.device);
            }
        }
    }

    for entry in discover_unmounted_drives(&mounted_devices) {
        drives.push(entry.into_drive_place());
    }
    drives
}

/* ---- Drive eject / unmount & format command planning ---- */

/// Builds the ordered command plan to unmount/eject a drive:
/// 1. `infynitae-automount eject <dev|mount>` when installed
/// 2. `udisksctl unmount --no-user-interaction -b <dev>` (+ best-effort `power-off` if removable)
/// 3. `umount <mount_point>` fallback when neither helper is available
pub fn resolve_eject_plan(drive: &DrivePlace, search_dirs: &[PathBuf]) -> Option<EjectPlan> {
    if drive.mount_point == Path::new("/") {
        return None;
    }
    let dev_target = (!drive.device.is_empty() && drive.device.starts_with("/dev/"))
        .then_some(drive.device.as_str());
    let mount_str = drive.mount_point.to_string_lossy().into_owned();

    if drive.removable {
        if let (Some(automount), Some(dev)) = (
            find_executable("infynitae-automount", search_dirs),
            dev_target,
        ) {
            return Some(EjectPlan {
                steps: vec![LaunchCmd {
                    program: automount,
                    args: vec!["eject".to_string(), dev.to_string()],
                }],
                best_effort_tail: false,
            });
        }
    }

    if let (Some(udisksctl), Some(dev)) = (find_executable("udisksctl", search_dirs), dev_target) {
        let mut steps = vec![LaunchCmd {
            program: udisksctl.clone(),
            args: vec![
                "unmount".to_string(),
                "--no-user-interaction".to_string(),
                "-b".to_string(),
                dev.to_string(),
            ],
        }];
        if drive.removable {
            steps.push(LaunchCmd {
                program: udisksctl,
                args: vec![
                    "power-off".to_string(),
                    "--no-user-interaction".to_string(),
                    "-b".to_string(),
                    dev.to_string(),
                ],
            });
        }
        return Some(EjectPlan {
            steps,
            best_effort_tail: drive.removable,
        });
    }

    find_executable("umount", search_dirs).map(|umount| EjectPlan {
        steps: vec![LaunchCmd {
            program: umount,
            args: vec![mount_str],
        }],
        best_effort_tail: false,
    })
}

/// Resolves `infynitae-format-drive <dev|mount>` for removable, non-root drives.
pub fn resolve_format_cmd(drive: &DrivePlace, search_dirs: &[PathBuf]) -> Option<LaunchCmd> {
    if !drive.removable || drive.mount_point == Path::new("/") {
        return None;
    }
    let format_bin = find_executable("infynitae-format-drive", search_dirs)?;
    let target = if !drive.device.is_empty() && drive.device.starts_with("/dev/") {
        drive.device.clone()
    } else {
        drive.mount_point.to_string_lossy().into_owned()
    };
    Some(LaunchCmd {
        program: format_bin,
        args: vec![target],
    })
}

/// Runs unmount/eject on a background thread and reports the outcome via `notify`.
pub fn spawn_eject_drive(
    drive: DrivePlace,
    notify: impl FnOnce(DriveActionResult) + Send + 'static,
) {
    let dirs = system_search_dirs();
    let Some(plan) = resolve_eject_plan(&drive, &dirs) else {
        notify(DriveActionResult {
            message: format!(
                "Cannot unmount {}: no unmount helper found (infynitae-automount, udisksctl, or umount)",
                drive.name
            ),
            is_error: true,
            reload_places: false,
            navigate_to: None,
        });
        return;
    };

    thread::spawn(move || {
        for (idx, step) in plan.steps.iter().enumerate() {
            let out = Command::new(&step.program)
                .args(&step.args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output();
            match out {
                Ok(o) if o.status.success() => {}
                Ok(o) => {
                    if idx > 0 && plan.best_effort_tail {
                        break;
                    }
                    let err_text = String::from_utf8_lossy(&o.stderr);
                    let detail = err_text
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .map(str::trim)
                        .unwrap_or("drive is busy or could not be unmounted");
                    notify(DriveActionResult {
                        message: format!("Cannot unmount {}: {detail}", drive.name),
                        is_error: true,
                        reload_places: true,
                        navigate_to: None,
                    });
                    return;
                }
                Err(e) => {
                    if idx > 0 && plan.best_effort_tail {
                        break;
                    }
                    notify(DriveActionResult {
                        message: format!("Cannot run {}: {e}", step.program.display()),
                        is_error: true,
                        reload_places: false,
                        navigate_to: None,
                    });
                    return;
                }
            }
        }
        let verb = if drive.removable {
            "Ejected"
        } else {
            "Unmounted"
        };
        notify(DriveActionResult {
            message: format!("{verb} {}", drive.name),
            is_error: false,
            reload_places: true,
            navigate_to: None,
        });
    });
}

/// Resolves `udisksctl mount -b <device> --no-user-interaction` for an unmounted drive.
pub fn resolve_mount_cmd(drive: &DrivePlace, search_dirs: &[PathBuf]) -> Option<LaunchCmd> {
    if drive.device.is_empty() || !drive.device.starts_with("/dev/") {
        return None;
    }
    let udisksctl = find_executable("udisksctl", search_dirs)?;
    Some(LaunchCmd {
        program: udisksctl,
        args: vec![
            "mount".to_string(),
            "-b".to_string(),
            drive.device.clone(),
            "--no-user-interaction".to_string(),
        ],
    })
}

/// Parses `udisksctl mount` stdout (e.g. `Mounted /dev/sdb1 at /run/media/alice/USB.`) into the
/// mounted directory path.
pub fn parse_udisksctl_mount_output(stdout: &str) -> Option<PathBuf> {
    let line = stdout.lines().find(|l| !l.trim().is_empty())?.trim();
    let idx = line.rfind(" at ")?;
    let raw_path = line[idx + 4..].trim();
    let cleaned = raw_path.strip_suffix('.').unwrap_or(raw_path).trim();
    if cleaned.starts_with('/') {
        Some(PathBuf::from(cleaned))
    } else {
        None
    }
}

/// Mounts an unmounted drive via `udisksctl mount -b <device> --no-user-interaction` on a
/// background thread, reporting the newly mounted path via `notify`.
pub fn spawn_mount_drive(
    drive: DrivePlace,
    notify: impl FnOnce(DriveActionResult) + Send + 'static,
) {
    let dirs = system_search_dirs();
    let Some(cmd) = resolve_mount_cmd(&drive, &dirs) else {
        notify(DriveActionResult {
            message: format!("Cannot mount {}: udisksctl is not installed", drive.name),
            is_error: true,
            reload_places: false,
            navigate_to: None,
        });
        return;
    };

    thread::spawn(move || {
        let out = Command::new(&cmd.program)
            .args(&cmd.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output();
        match out {
            Ok(o) if o.status.success() => {
                let stdout = String::from_utf8_lossy(&o.stdout);
                let mount_path = parse_udisksctl_mount_output(&stdout).or_else(|| {
                    let text = fs::read_to_string("/proc/self/mountinfo").ok()?;
                    parse_mountinfo(&text)
                        .into_iter()
                        .find(|m| m.device == drive.device)
                        .map(|m| PathBuf::from(m.mount_point))
                });
                notify(DriveActionResult {
                    message: format!("Mounted {}", drive.name),
                    is_error: false,
                    reload_places: true,
                    navigate_to: mount_path,
                });
            }
            Ok(o) => {
                let err_text = String::from_utf8_lossy(&o.stderr);
                let detail = err_text
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .map(str::trim)
                    .unwrap_or("mount failed");
                notify(DriveActionResult {
                    message: format!("Cannot mount {}: {detail}", drive.name),
                    is_error: true,
                    reload_places: false,
                    navigate_to: None,
                });
            }
            Err(e) => {
                notify(DriveActionResult {
                    message: format!("Cannot run {}: {e}", cmd.program.display()),
                    is_error: true,
                    reload_places: false,
                    navigate_to: None,
                });
            }
        }
    });
}

/// Spawns `infynitae-format-drive` detached (it handles its own interactive confirmation prompt).
pub fn spawn_format_drive(drive: &DrivePlace) -> Result<(), String> {
    if !drive.removable || drive.mount_point == Path::new("/") {
        return Err("Only removable drives can be formatted".to_string());
    }
    let dirs = system_search_dirs();
    let Some(cmd) = resolve_format_cmd(drive, &dirs) else {
        return Err("infynitae-format-drive is not installed".to_string());
    };
    let mut child = Command::new(&cmd.program)
        .args(&cmd.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Cannot run {}: {e}", cmd.program.display()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/* ---- Live /proc/self/mountinfo POLLPRI watcher ---- */

/// Polls a mountinfo fd with `POLLPRI` (never `POLLIN`, which is always ready on procfs and would
/// busy-spin) alongside an optional shutdown pipe fd.
pub fn poll_mountinfo_fd(
    mount_fd: libc::c_int,
    stop_fd: Option<libc::c_int>,
    timeout_ms: libc::c_int,
) -> io::Result<MountPollEvent> {
    let mut fds = [
        libc::pollfd {
            fd: mount_fd,
            events: libc::POLLPRI,
            revents: 0,
        },
        libc::pollfd {
            fd: stop_fd.unwrap_or(-1),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let nfds: libc::nfds_t = if stop_fd.is_some() { 2 } else { 1 };

    loop {
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), nfds, timeout_ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Ok(MountPollEvent::Timeout);
        }
        if stop_fd.is_some()
            && (fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0
        {
            return Ok(MountPollEvent::Stopped);
        }
        if (fds[0].revents & (libc::POLLPRI | libc::POLLERR)) != 0 {
            return Ok(MountPollEvent::Changed);
        }
        return Ok(MountPollEvent::Timeout);
    }
}

fn drain_fd_from_start(fd: libc::c_int) {
    unsafe {
        libc::lseek(fd, 0, libc::SEEK_SET);
    }
    let mut buf = [0u8; 4096];
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) };
        if n <= 0 {
            break;
        }
    }
}

/// Watches `/proc/self/mountinfo` via `poll(POLLPRI)` on a lightweight sleeping thread and invokes
/// `on_change` whenever a filesystem mounts or unmounts. Wakes and joins cleanly on drop.
pub struct MountWatcher {
    stop_write: OwnedFd,
    handle: Option<thread::JoinHandle<()>>,
}

impl MountWatcher {
    pub fn spawn(
        mountinfo_path: PathBuf,
        on_change: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        let c_path = CString::new(mountinfo_path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
        let raw_mount = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if raw_mount < 0 {
            return Err(io::Error::last_os_error());
        }
        let mount_fd = unsafe { OwnedFd::from_raw_fd(raw_mount) };
        drain_fd_from_start(mount_fd.as_raw_fd());

        let mut pipe_fds = [0 as libc::c_int; 2];
        if unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let stop_read = unsafe { OwnedFd::from_raw_fd(pipe_fds[0]) };
        let stop_write = unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) };

        let handle = thread::Builder::new()
            .name("inf-mount-watch".to_string())
            .spawn(move || loop {
                match poll_mountinfo_fd(mount_fd.as_raw_fd(), Some(stop_read.as_raw_fd()), -1) {
                    Ok(MountPollEvent::Changed) => {
                        drain_fd_from_start(mount_fd.as_raw_fd());
                        on_change();
                    }
                    Ok(MountPollEvent::Stopped) | Err(_) => break,
                    Ok(MountPollEvent::Timeout) => {}
                }
            })?;

        Ok(Self {
            stop_write,
            handle: Some(handle),
        })
    }
}

impl Drop for MountWatcher {
    fn drop(&mut self) {
        let byte = [1u8; 1];
        unsafe {
            let _ = libc::write(
                self.stop_write.as_raw_fd(),
                byte.as_ptr().cast::<libc::c_void>(),
                1,
            );
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_ID: AtomicUsize = AtomicUsize::new(1);

    struct TestFixture(PathBuf);

    impl TestFixture {
        fn new(label: &str) -> Self {
            let id = TEST_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("inf-drives-{label}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn add_exec(&self, name: &str) -> PathBuf {
            let p = self.0.join(name);
            fs::write(&p, b"#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            p
        }
    }

    impl Drop for TestFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_mountinfo_user_media_mnt_fstab_and_skips_autofs() {
        let fstab = "\
UUID=1 /        btrfs defaults,x-gvfs-show,x-gvfs-name=I 0 0
# infynitae drives: begin
# removable: Kingston
UUID=2 /mnt/V   exfat noauto,nofail,x-gvfs-show,x-gvfs-name=V 0 0
# fixed: Archive
UUID=3 /mnt/II  ext4  noauto,nofail,x-gvfs-show,x-gvfs-name=II 0 0
# infynitae drives: end
UUID=4 /mnt/hidden ext4 defaults,x-gvfs-hide 0 0
";
        let mountinfo = "\
10 1 259:1 / / rw - btrfs /dev/nvme0n1p1 rw
11 1 0:40 / /mnt/V rw - autofs systemd-1 rw
12 1 8:17 / /mnt/V rw,nosuid,nodev - exfat /dev/sdb1 rw
13 1 8:2 / /mnt/II rw - ext4 /dev/sda2 rw
14 1 8:33 / /mnt/Backup\\040Disk rw - ext4 /dev/sdc1 rw
15 1 8:49 / /run/media/alice/USB\\040Stick rw,nosuid,nodev - vfat /dev/sdd1 rw
16 1 8:65 / /run/media/bob/OtherUSB rw - vfat /dev/sde1 rw
17 1 0:55 / /mnt/tmpjunk rw - tmpfs tmpfs rw
18 1 8:81 / /mnt/hidden rw - ext4 /dev/sdf1 rw
19 1 0:60 / /mnt/pending rw - autofs systemd-1 rw
";
        let mut labels = HashMap::new();
        labels.insert("/dev/sdc1".to_string(), "MyBackup".to_string());

        let mounts = discover_mounts(mountinfo, fstab, "alice", &labels);
        let summary: Vec<(&str, &str, &str, bool)> = mounts
            .iter()
            .map(|m| {
                (
                    m.name.as_str(),
                    m.mount_point.as_str(),
                    m.device.as_str(),
                    m.removable,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("I", "/", "/dev/nvme0n1p1", false),
                ("II", "/mnt/II", "/dev/sda2", false),
                ("V", "/mnt/V", "/dev/sdb1", true),
                ("MyBackup", "/mnt/Backup Disk", "/dev/sdc1", true),
                ("USB Stick", "/run/media/alice/USB Stick", "/dev/sdd1", true),
            ]
        );
    }

    #[test]
    fn loads_drives_from_injected_tempdir_paths() {
        let fix = TestFixture::new("paths");
        let mountinfo_file = fix.0.join("mountinfo");
        let fstab_file = fix.0.join("fstab");
        let label_dir = fix.0.join("by-label");
        let fake_mnt = fix.0.join("run/media/alice/Camera");
        fs::create_dir_all(&label_dir).unwrap();
        fs::create_dir_all(&fake_mnt).unwrap();

        fs::write(&fstab_file, "").unwrap();
        fs::write(
            &mountinfo_file,
            "20 1 8:17 / /run/media/alice/Camera rw - vfat /dev/sdb1 rw\n",
        )
        .unwrap();

        let drives =
            load_drives_from_paths(&fix.0, &mountinfo_file, &fstab_file, &label_dir, "alice");
        assert_eq!(drives.len(), 1);
        assert_eq!(drives[0].name, "Camera");
        assert_eq!(
            drives[0].mount_point,
            PathBuf::from("/run/media/alice/Camera")
        );
        assert_eq!(drives[0].device, "/dev/sdb1");
        assert!(drives[0].removable);
        assert!(drives[0].total_bytes > 0);
    }

    #[test]
    fn builds_eject_and_format_commands_with_automount_and_udisksctl_fallback() {
        let usb = DrivePlace {
            name: "USB Stick".into(),
            mount_point: PathBuf::from("/run/media/alice/USB Stick"),
            device: "/dev/sdb1".into(),
            removable: true,
            mounted: true,
            total_bytes: 1000,
            available_bytes: 500,
        };
        let fixed_root = DrivePlace {
            name: "I".into(),
            mount_point: PathBuf::from("/"),
            device: "/dev/nvme0n1p1".into(),
            removable: false,
            mounted: true,
            total_bytes: 1000,
            available_bytes: 500,
        };
        let fixed_mnt = DrivePlace {
            name: "II".into(),
            mount_point: PathBuf::from("/mnt/II"),
            device: "/dev/sda1".into(),
            removable: false,
            mounted: true,
            total_bytes: 1000,
            available_bytes: 500,
        };

        // Case 1: infynitae-automount + infynitae-format-drive present.
        let bins1 = TestFixture::new("bins1");
        let automount = bins1.add_exec("infynitae-automount");
        let udisks = bins1.add_exec("udisksctl");
        let fmt_bin = bins1.add_exec("infynitae-format-drive");
        let dirs1 = vec![bins1.0.clone()];

        let plan1 = resolve_eject_plan(&usb, &dirs1).expect("automount plan");
        assert_eq!(plan1.steps.len(), 1);
        assert_eq!(plan1.steps[0].program, automount);
        assert_eq!(plan1.steps[0].args, vec!["eject", "/dev/sdb1"]);

        let fmt = resolve_format_cmd(&usb, &dirs1).expect("format cmd");
        assert_eq!(fmt.program, fmt_bin);
        assert_eq!(fmt.args, vec!["/dev/sdb1"]);

        // Root drive and fixed drives must never be formatted; root must never be unmounted.
        assert!(resolve_eject_plan(&fixed_root, &dirs1).is_none());
        assert!(resolve_format_cmd(&fixed_root, &dirs1).is_none());
        assert!(resolve_format_cmd(&fixed_mnt, &dirs1).is_none());
        assert!(udisks.exists());

        // Case 2: infynitae-automount absent -> falls back to udisksctl unmount + power-off.
        let bins2 = TestFixture::new("bins2");
        let udisks2 = bins2.add_exec("udisksctl");
        let dirs2 = vec![bins2.0.clone()];

        let plan_usb = resolve_eject_plan(&usb, &dirs2).expect("udisksctl usb plan");
        assert!(plan_usb.best_effort_tail);
        assert_eq!(plan_usb.steps.len(), 2);
        assert_eq!(plan_usb.steps[0].program, udisks2);
        assert_eq!(
            plan_usb.steps[0].args,
            vec!["unmount", "--no-user-interaction", "-b", "/dev/sdb1"]
        );
        assert_eq!(
            plan_usb.steps[1].args,
            vec!["power-off", "--no-user-interaction", "-b", "/dev/sdb1"]
        );

        // Fixed non-root mount gets unmount only (no power-off).
        let plan_fixed = resolve_eject_plan(&fixed_mnt, &dirs2).expect("udisksctl fixed plan");
        // Non-removable fixed mounts must NOT use infynitae-automount eject even when installed.
        let plan_fixed_with_auto = resolve_eject_plan(&fixed_mnt, &dirs1);
        assert!(
            plan_fixed_with_auto
                .is_none_or(|p| !p.steps[0].program.ends_with("infynitae-automount")),
            "non-removable mount should skip infynitae-automount eject"
        );
        assert!(!plan_fixed.best_effort_tail);
        assert_eq!(plan_fixed.steps.len(), 1);
        assert_eq!(
            plan_fixed.steps[0].args,
            vec!["unmount", "--no-user-interaction", "-b", "/dev/sda1"]
        );
    }

    #[test]
    fn mountinfo_pollpri_blocks_without_busy_spinning_and_stops_cleanly() {
        let c_path = CString::new("/proc/self/mountinfo").unwrap();
        let raw_fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        assert!(raw_fd >= 0);
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        drain_fd_from_start(fd.as_raw_fd());

        // POLLPRI must wait out the timeout instead of firing immediately on procfs POLLIN.
        let started = std::time::Instant::now();
        let ev = poll_mountinfo_fd(fd.as_raw_fd(), None, 25).expect("poll mountinfo");
        assert_eq!(ev, MountPollEvent::Timeout);
        assert!(started.elapsed() >= std::time::Duration::from_millis(15));

        // MountWatcher thread sleeps on poll(-1) and exits promptly when dropped.
        let watcher = MountWatcher::spawn(PathBuf::from("/proc/self/mountinfo"), || {})
            .expect("spawn mount watcher");
        drop(watcher);
    }

    #[test]
    fn parses_lsblk_unmounted_json_filters_system_partitions() {
        let json = r#"{
            "blockdevices": [
                {
                    "name": "nvme0n1",
                    "path": "/dev/nvme0n1",
                    "label": null,
                    "fstype": null,
                    "size": 1000204886016,
                    "rm": false,
                    "mountpoint": null,
                    "type": "disk",
                    "children": [
                        {
                            "name": "nvme0n1p1",
                            "path": "/dev/nvme0n1p1",
                            "label": "EFI",
                            "fstype": "vfat",
                            "size": 536870912,
                            "rm": false,
                            "mountpoint": null,
                            "type": "part"
                        },
                        {
                            "name": "nvme0n1p2",
                            "path": "/dev/nvme0n1p2",
                            "label": "Root",
                            "fstype": "btrfs",
                            "size": 500000000000,
                            "rm": false,
                            "mountpoint": "/",
                            "type": "part"
                        },
                        {
                            "name": "nvme0n1p3",
                            "path": "/dev/nvme0n1p3",
                            "label": null,
                            "fstype": "swap",
                            "size": 17179869184,
                            "rm": false,
                            "mountpoint": null,
                            "type": "part"
                        },
                        {
                            "name": "nvme0n1p4",
                            "path": "/dev/nvme0n1p4",
                            "label": "Secret",
                            "fstype": "crypto_LUKS",
                            "size": 100000000000,
                            "rm": false,
                            "mountpoint": null,
                            "type": "part"
                        },
                        {
                            "name": "nvme0n1p5",
                            "path": "/dev/nvme0n1p5",
                            "label": "VG",
                            "fstype": "LVM2_member",
                            "size": 100000000000,
                            "rm": false,
                            "mountpoint": null,
                            "type": "part"
                        },
                        {
                            "name": "nvme0n1p6",
                            "path": "/dev/nvme0n1p6",
                            "label": "AlreadyMounted",
                            "fstype": "ext4",
                            "size": 100000000000,
                            "rm": false,
                            "mountpoint": null,
                            "type": "part"
                        }
                    ]
                },
                {
                    "name": "sdb",
                    "path": "/dev/sdb",
                    "label": null,
                    "fstype": null,
                    "size": 32000000000,
                    "rm": true,
                    "mountpoint": null,
                    "type": "disk",
                    "children": [
                        {
                            "name": "sdb1",
                            "path": "/dev/sdb1",
                            "label": "Photos USB",
                            "fstype": "exfat",
                            "size": 31999000000,
                            "rm": true,
                            "mountpoint": null,
                            "type": "part"
                        },
                        {
                            "name": "sdb2",
                            "path": "/dev/sdb2",
                            "label": null,
                            "fstype": "vfat",
                            "size": 268435456,
                            "rm": true,
                            "mountpoint": null,
                            "type": "part"
                        }
                    ]
                }
            ]
        }"#;

        let mut mounted = HashSet::new();
        mounted.insert("/dev/nvme0n1p6".to_string());

        let found = parse_lsblk_unmounted_json(json, &mounted);
        assert_eq!(found.len(), 2);

        assert_eq!(found[0].name, "Photos USB");
        assert_eq!(found[0].device.as_deref(), Some("/dev/sdb1"));
        assert!(!found[0].mounted);
        assert!(found[0].removable);
        assert_eq!(found[0].total_bytes, 31_999_000_000);

        // Small removable vfat USB partition is kept (only non-removable <1 GiB vfat EFI is skipped).
        assert_eq!(found[1].name, "sdb2");
        assert_eq!(found[1].device.as_deref(), Some("/dev/sdb2"));
        assert!(!found[1].mounted);
        assert!(found[1].removable);

        // Empty or invalid JSON returns empty gracefully.
        assert!(parse_lsblk_unmounted_json("", &mounted).is_empty());
        assert!(parse_lsblk_unmounted_json("{bad json", &mounted).is_empty());
    }

    #[test]
    fn resolves_mount_command_and_parses_udisksctl_output() {
        let bins = TestFixture::new("mount-bins");
        let udisks = bins.add_exec("udisksctl");
        let unmounted = DrivePlace {
            name: "Photos USB".into(),
            mount_point: PathBuf::new(),
            device: "/dev/sdb1".into(),
            removable: true,
            mounted: false,
            total_bytes: 32_000_000_000,
            available_bytes: 0,
        };
        let cmd = resolve_mount_cmd(&unmounted, std::slice::from_ref(&bins.0)).expect("mount cmd");
        assert_eq!(cmd.program, udisks);
        assert_eq!(
            cmd.args,
            vec!["mount", "-b", "/dev/sdb1", "--no-user-interaction"]
        );

        assert_eq!(
            parse_udisksctl_mount_output("Mounted /dev/sdb1 at /run/media/alice/Photos USB.\n"),
            Some(PathBuf::from("/run/media/alice/Photos USB"))
        );
        assert_eq!(parse_udisksctl_mount_output("unexpected output"), None);
    }
}
