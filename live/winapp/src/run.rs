//! `infynitae-winapp run FILE [ARGS...]`: one Windows program in the Windows apps prefix, through
//! umu-run and Proton.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// What to start: the program, its arguments, the environment it gets on top of ours, and its
/// working folder.
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(&'static str, OsString)>,
    /// variables taken out of the inherited environment
    pub env_remove: Vec<&'static str>,
    pub cwd: PathBuf,
}

/// The plan for `file` with `args`. An .msi goes to msiexec; anything else runs itself. The
/// working folder is `cwd` (a shortcut's), else the file's own folder, as Explorer does.
/// `overrides` is the WINEDLLOVERRIDES already set, kept after ours.
pub fn plan(
    umu: &Path,
    prefix: &Path,
    proton: Option<&Path>,
    file: &Path,
    args: &[OsString],
    cwd: Option<&Path>,
    overrides: Option<&OsStr>,
) -> Plan {
    let msi = file
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("msi"));
    let mut a: Vec<OsString> = Vec::new();
    if msi {
        a.push("msiexec".into());
        a.push("/i".into());
    }
    a.push(file.into());
    a.extend(args.iter().cloned());

    // always set (owner 2026-11-29): tabtip.exe, the touch keyboard, froze Java launchers when a
    // password field took the focus; Proton's Xalia (gamepad control of program windows) is off
    let mut dll = OsString::from("tabtip.exe=d");
    if let Some(o) = overrides.filter(|o| !o.is_empty()) {
        dll.push(";");
        dll.push(o);
    }
    let mut env: Vec<(&'static str, OsString)> = vec![
        ("WINEPREFIX", prefix.into()),
        ("PROTON_USE_XALIA", "0".into()),
        ("WINEDLLOVERRIDES", dll),
    ];
    let mut env_remove = Vec::new();
    match proton {
        Some(p) => env.push(("PROTONPATH", p.into())),
        // umu-run fetches UMU-Proton when PROTONPATH is not set; one inherited from elsewhere
        // would decide instead
        None => env_remove.push("PROTONPATH"),
    }
    Plan {
        program: umu.to_path_buf(),
        args: a,
        env,
        env_remove,
        cwd: cwd
            .map(Path::to_path_buf)
            .or_else(|| file.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| prefix.to_path_buf()),
    }
}

impl Plan {
    pub fn command(&self) -> std::process::Command {
        let mut c = std::process::Command::new(&self.program);
        c.args(&self.args).current_dir(&self.cwd);
        for k in &self.env_remove {
            c.env_remove(k);
        }
        for (k, v) in &self.env {
            c.env(k, v);
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(p: &Plan, k: &str) -> Option<String> {
        p.env
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| v.to_string_lossy().into_owned())
    }

    #[test]
    fn an_exe_with_arguments() {
        let p = plan(
            Path::new("/usr/bin/umu-run"),
            Path::new("/h/Games/Windows"),
            Some(Path::new("/h/.steam/compatibilitytools.d/GE-Proton10-1")),
            Path::new("/h/Downloads/setup.exe"),
            &["/S".into()],
            None,
            None,
        );
        assert_eq!(p.program, Path::new("/usr/bin/umu-run"));
        assert_eq!(p.args, ["/h/Downloads/setup.exe", "/S"]);
        assert_eq!(p.cwd, Path::new("/h/Downloads"));
        assert_eq!(env(&p, "WINEPREFIX").as_deref(), Some("/h/Games/Windows"));
        assert_eq!(env(&p, "PROTON_USE_XALIA").as_deref(), Some("0"));
        assert_eq!(env(&p, "WINEDLLOVERRIDES").as_deref(), Some("tabtip.exe=d"));
        assert_eq!(
            env(&p, "PROTONPATH").as_deref(),
            Some("/h/.steam/compatibilitytools.d/GE-Proton10-1")
        );
        assert!(p.env_remove.is_empty());
    }

    #[test]
    fn an_msi_a_shortcut_folder_and_no_proton() {
        let p = plan(
            Path::new("/u"),
            Path::new("/pfx"),
            None,
            Path::new("/d/Tool.MSI"),
            &[],
            Some(Path::new("/pfx/drive_c/Tool")),
            Some(OsStr::new("d3d11=n")),
        );
        assert_eq!(p.args, ["msiexec", "/i", "/d/Tool.MSI"]);
        assert_eq!(p.cwd, Path::new("/pfx/drive_c/Tool"));
        assert_eq!(
            env(&p, "WINEDLLOVERRIDES").as_deref(),
            Some("tabtip.exe=d;d3d11=n")
        );
        assert_eq!(env(&p, "PROTONPATH"), None);
        assert_eq!(p.env_remove, ["PROTONPATH"]);
        let c = p.command();
        assert_eq!(c.get_program(), "/u");
        assert_eq!(c.get_current_dir(), Some(Path::new("/pfx/drive_c/Tool")));
        assert!(c.get_envs().any(|(k, v)| k == "PROTONPATH" && v.is_none()));
    }
}
