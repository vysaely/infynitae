//! infynitae-winapp: Windows apps in one folder (docs/WINDOWS_APPS.md).
//!
//!   infynitae-winapp run [--cwd DIR] FILE [ARGS...]   FILE (.exe, .msi) in the Windows apps prefix
//!   infynitae-winapp sync                             Start menu shortcuts to launcher entries, once
//!   infynitae-winapp watch                            the same, again after each change

mod config;
mod desktop;
mod entries;
mod icon;
mod lnk;
mod run;
mod watch;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: infynitae-winapp run [--cwd DIR] FILE [ARGS...] | sync | watch";

/// Says what went wrong where the person sees it (a notification, when notify-send is there) and
/// in the log.
fn tell(title: &str, body: &str) {
    eprintln!("infynitae-winapp: {title}: {body}");
    // notify-send missing or failing leaves the log line above as the only report
    let _ = std::process::Command::new("notify-send")
        .args(["-a", "Infynitae", title, body])
        .status();
}

fn data_home(home: &Path) -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"))
}

/// The path launcher entries start: the installed copy, which an update replaces in place; else
/// this program's own file.
fn runner_path(home: &Path) -> PathBuf {
    let installed = home.join(".local/bin/infynitae-winapp");
    if installed.is_file() {
        return installed;
    }
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("infynitae-winapp"))
}

/// `skips`: also name each shortcut left out and why (`sync` and `run`; the watcher would repeat
/// them at every change)
fn sync(home: &Path, prefix: &Path, skips: bool) {
    let data = data_home(home);
    match entries::sync(
        prefix,
        &data.join("applications"),
        &data.join("infynitae/winapp-icons"),
        &runner_path(home),
    ) {
        Ok(r) => {
            for id in &r.written {
                eprintln!("infynitae-winapp: entry {id}");
            }
            for id in &r.removed {
                eprintln!("infynitae-winapp: removed {id}");
            }
            for (lnk, why) in r.skipped.iter().filter(|_| skips) {
                eprintln!("infynitae-winapp: left out {}: {why}", lnk.display());
            }
        }
        Err(e) => eprintln!("infynitae-winapp: cannot update the launcher entries: {e}"),
    }
}

fn run_file(home: &Path, args: Vec<OsString>) -> ExitCode {
    let mut args = args.into_iter();
    let mut cwd = None;
    let file = loop {
        match args.next() {
            Some(a) if a == "--cwd" => cwd = args.next().map(PathBuf::from),
            Some(a) => break a,
            None => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    };
    let rest: Vec<OsString> = args.collect();
    let file = match std::fs::canonicalize(&file) {
        Ok(f) => f,
        Err(e) => {
            tell(
                "Cannot open",
                &format!("{}: {e}", Path::new(&file).display()),
            );
            return ExitCode::FAILURE;
        }
    };
    let settings = config::Settings::load(home);
    let Some(umu) = config::find_umu(home, std::env::var_os("PATH").as_deref()) else {
        tell(
            "Windows apps need umu-launcher",
            "Install umu-launcher (sudo pacman -S umu-launcher), or Faugus Launcher, which brings its own, then open the file again",
        );
        return ExitCode::FAILURE;
    };
    let proton = match config::pick_proton(&settings.proton, &config::proton_dirs(home), home) {
        Ok(p) => p,
        Err(e) => {
            tell("Cannot start the Windows app", &e);
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&settings.prefix) {
        tell(
            "Cannot make the Windows apps folder",
            &format!("{}: {e}", settings.prefix.display()),
        );
        return ExitCode::FAILURE;
    }
    let plan = run::plan(
        &umu,
        &settings.prefix,
        proton.as_deref(),
        &file,
        &rest,
        cwd.as_deref(),
        std::env::var_os("WINEDLLOVERRIDES").as_deref(),
    );
    eprintln!(
        "infynitae-winapp: {} in {} with {}",
        file.display(),
        settings.prefix.display(),
        proton
            .as_deref()
            .map_or("umu's own Proton".into(), |p| p.display().to_string())
    );
    let status = match plan.command().status() {
        Ok(s) => s,
        Err(e) => {
            tell("Cannot start umu-run", &format!("{}: {e}", umu.display()));
            return ExitCode::FAILURE;
        }
    };
    // an installer just ran: its shortcuts become entries even when no watcher runs
    sync(home, &settings.prefix, true);
    ExitCode::from(status.code().map_or(1, |c| c.clamp(0, 255) as u8))
}

fn main() -> ExitCode {
    let Some(home) = config::home() else {
        eprintln!("infynitae-winapp: HOME is not set");
        return ExitCode::FAILURE;
    };
    let mut args = std::env::args_os().skip(1);
    let cmd = args.next();
    match cmd.as_ref().and_then(|c| c.to_str()) {
        Some("run") => run_file(&home, args.collect()),
        Some("sync") => {
            sync(&home, &config::Settings::load(&home).prefix, true);
            ExitCode::SUCCESS
        }
        Some("watch") => {
            let prefix = config::Settings::load(&home).prefix;
            // a PC without umu-run and without the folder has no Windows apps to watch
            if !prefix.exists()
                && config::find_umu(&home, std::env::var_os("PATH").as_deref()).is_none()
            {
                eprintln!(
                    "infynitae-winapp: no umu-run and no {}: not watching",
                    prefix.display()
                );
                return ExitCode::SUCCESS;
            }
            match watch::run(&prefix, || sync(&home, &prefix, false)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!(
                        "infynitae-winapp: watching {} failed: {e}",
                        prefix.display()
                    );
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
