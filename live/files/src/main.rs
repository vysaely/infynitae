//! `infynitae-files`: shared binary for Infynitae's portal file picker (`--portal`, stage 1)
//! and standalone file manager (stage 2, `docs/FILE_MANAGER.md`).

mod added;
// winapp's reader of the names and icons in .exe files and its writing of desktop entries
#[path = "../../winapp/src/desktop.rs"]
mod desktop;
mod draw;
// winapp's reader of the shortcuts an installer made, for their icons; Files needs only
// read_shortcut of it
#[path = "../../winapp/src/entries.rs"]
#[allow(dead_code)]
mod entries;
mod fs_list;
#[path = "../../winapp/src/icon.rs"]
mod icon;
#[path = "../../winapp/src/lnk.rs"]
#[allow(dead_code)]
mod lnk;
pub use infynitae_ui::look;
mod manager;
mod mime;
mod places;
mod portal;
mod preview;
mod recent;
mod text_input;
mod thumbs;
mod ui;
mod wayland;

use manager::ipc::{absolutize_path, default_socket_path, try_send, IpcRequest, SendOutcome};
use places::file_uri_to_path;
use portal::protocol::PortalRequest;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Clone, Debug, PartialEq, Eq)]
enum ManagerTarget {
    Default,
    OpenDir(PathBuf),
    Select(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CliAction {
    Help,
    Portal,
    Manager {
        new_window: bool,
        target: ManagerTarget,
    },
    RunAdded {
        file: PathBuf,
        args: Vec<String>,
    },
}

fn parse_path_arg(raw: &str) -> Result<PathBuf, String> {
    if raw.starts_with("file://") {
        file_uri_to_path(raw).ok_or_else(|| format!("invalid file URI: {raw}"))
    } else {
        Ok(PathBuf::from(raw))
    }
}

fn parse_cli(args: &[String]) -> Result<CliAction, String> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(CliAction::Help);
    }
    if args.first().map(String::as_str) == Some("--portal") {
        return Ok(CliAction::Portal);
    }

    let mut new_window = false;
    let mut tab_path: Option<PathBuf> = None;
    let mut select_path: Option<PathBuf> = None;
    let mut positional: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--new-window" | "--standalone" => {
                new_window = true;
            }
            "--portal" => return Ok(CliAction::Portal),
            "--run-added" => {
                let Some(file) = args.get(i + 1) else {
                    return Err("--run-added requires a file".to_string());
                };
                return Ok(CliAction::RunAdded {
                    file: PathBuf::from(file),
                    args: args[i + 2..].to_vec(),
                });
            }
            "--tab" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    return Err("--tab requires a path".to_string());
                };
                tab_path = Some(parse_path_arg(raw)?);
            }
            "--select" => {
                i += 1;
                let Some(raw) = args.get(i) else {
                    return Err("--select requires a path".to_string());
                };
                select_path = Some(parse_path_arg(raw)?);
            }
            other if other.starts_with("--tab=") => {
                let raw = &other["--tab=".len()..];
                if raw.is_empty() {
                    return Err("--tab requires a path".to_string());
                }
                tab_path = Some(parse_path_arg(raw)?);
            }
            other if other.starts_with("--select=") => {
                let raw = &other["--select=".len()..];
                if raw.is_empty() {
                    return Err("--select requires a path".to_string());
                }
                select_path = Some(parse_path_arg(raw)?);
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option: {other}"));
            }
            raw => {
                if positional.is_none() {
                    positional = Some(parse_path_arg(raw)?);
                }
            }
        }
        i += 1;
    }

    if tab_path.is_some() && select_path.is_some() {
        return Err("cannot combine --tab and --select".to_string());
    }

    let target = if let Some(p) = select_path {
        ManagerTarget::Select(p)
    } else if let Some(p) = tab_path.or(positional) {
        ManagerTarget::OpenDir(p)
    } else {
        ManagerTarget::Default
    };

    Ok(CliAction::Manager { new_window, target })
}

fn absolutize_target(target: ManagerTarget) -> ManagerTarget {
    let cwd = std::env::current_dir().ok();
    match target {
        ManagerTarget::Default => ManagerTarget::Default,
        ManagerTarget::OpenDir(p) => ManagerTarget::OpenDir(absolutize_path(p, cwd.as_deref())),
        ManagerTarget::Select(p) => ManagerTarget::Select(absolutize_path(p, cwd.as_deref())),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let action = match parse_cli(&args) {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("infynitae-files: {msg}");
            return ExitCode::from(2);
        }
    };

    match action {
        CliAction::Help => {
            println!(
                "Usage:\n  \
                 infynitae-files [--new-window] [PATH]  Open the file manager (defaults to $HOME)\n  \
                 infynitae-files --tab PATH             Open PATH in a new tab of a running window (or start one)\n  \
                 infynitae-files --select PATH          Open parent folder and select PATH\n  \
                 infynitae-files --run-added FILE [ARGS]  Start a program added to the apps\n  \
                 infynitae-files --portal               Read one FileChooser JSON request from stdin and write the reply to stdout"
            );
            ExitCode::SUCCESS
        }
        CliAction::Portal => run_portal_mode(),
        CliAction::RunAdded { file, args } => {
            let args: Vec<_> = args.into_iter().map(Into::into).collect();
            let error = added::run_added(&file, &args);
            eprintln!("infynitae-files: {error}");
            // started from the launcher, where nobody reads stderr
            if let Err(e) = std::process::Command::new("notify-send")
                .args(["-a", "Infynitae", "The app did not start", &error])
                .status()
            {
                eprintln!("infynitae-files: cannot run notify-send: {e}");
            }
            ExitCode::FAILURE
        }
        CliAction::Manager { new_window, target } => {
            let target = absolutize_target(target);
            let socket_path = default_socket_path();

            if !new_window {
                if let Some(ref sock) = socket_path {
                    let req = match &target {
                        ManagerTarget::Default => IpcRequest::OpenTab { path: None },
                        ManagerTarget::OpenDir(p) => IpcRequest::OpenTab {
                            path: Some(p.clone()),
                        },
                        ManagerTarget::Select(p) => IpcRequest::Select { path: p.clone() },
                    };
                    match try_send(sock, &req) {
                        SendOutcome::Delivered => return ExitCode::SUCCESS,
                        SendOutcome::NoLiveInstance => {}
                        SendOutcome::Rejected(err) => {
                            eprintln!("infynitae-files: {err}");
                            return ExitCode::FAILURE;
                        }
                    }
                }
            }

            let (initial_dir, select_path) = match target {
                ManagerTarget::Default => (None, None),
                ManagerTarget::OpenDir(p) => {
                    if p.is_file() {
                        (p.parent().map(PathBuf::from), Some(p))
                    } else {
                        (Some(p), None)
                    }
                }
                ManagerTarget::Select(p) => {
                    let parent = p
                        .parent()
                        .filter(|d| !d.as_os_str().is_empty())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from("/"));
                    (Some(parent), Some(p))
                }
            };

            match manager::wayland::run_manager_window(initial_dir, select_path, socket_path) {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("infynitae-files: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn run_portal_mode() -> ExitCode {
    let mut input = String::new();
    if let Err(e) = io::stdin().read_to_string(&mut input) {
        eprintln!("infynitae-files: failed to read stdin: {e}");
        return ExitCode::FAILURE;
    }

    let req: PortalRequest = match serde_json::from_str(&input) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("infynitae-files: invalid portal request JSON: {e}");
            return ExitCode::FAILURE;
        }
    };

    match wayland::run_portal_picker(req) {
        Ok(resp) => match serde_json::to_string(&resp) {
            Ok(line) => {
                let mut stdout = io::stdout().lock();
                if let Err(e) = writeln!(stdout, "{line}") {
                    eprintln!("infynitae-files: failed to write reply: {e}");
                    return ExitCode::FAILURE;
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("infynitae-files: failed to serialize reply: {e}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("infynitae-files: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn cli_dispatches_portal_manager_and_file_uris() {
        assert_eq!(parse_cli(&s(&["--help"])).unwrap(), CliAction::Help);
        assert_eq!(parse_cli(&s(&["--portal"])).unwrap(), CliAction::Portal);
        assert_eq!(
            parse_cli(&s(&["--run-added", "/a/b.AppImage", "--tab"])).unwrap(),
            CliAction::RunAdded {
                file: PathBuf::from("/a/b.AppImage"),
                args: s(&["--tab"]),
            }
        );
        assert!(parse_cli(&s(&["--run-added"])).is_err());
        assert_eq!(
            parse_cli(&s(&[])).unwrap(),
            CliAction::Manager {
                new_window: false,
                target: ManagerTarget::Default,
            }
        );
        assert_eq!(
            parse_cli(&s(&["--new-window", "/tmp"])).unwrap(),
            CliAction::Manager {
                new_window: true,
                target: ManagerTarget::OpenDir(PathBuf::from("/tmp")),
            }
        );
        assert_eq!(
            parse_cli(&s(&["file:///tmp/my%20folder"])).unwrap(),
            CliAction::Manager {
                new_window: false,
                target: ManagerTarget::OpenDir(PathBuf::from("/tmp/my folder")),
            }
        );
        assert_eq!(
            parse_cli(&s(&["--tab", "/tmp/work"])).unwrap(),
            CliAction::Manager {
                new_window: false,
                target: ManagerTarget::OpenDir(PathBuf::from("/tmp/work")),
            }
        );
        assert_eq!(
            parse_cli(&s(&["--select", "file:///tmp/my%20dir/note.txt"])).unwrap(),
            CliAction::Manager {
                new_window: false,
                target: ManagerTarget::Select(PathBuf::from("/tmp/my dir/note.txt")),
            }
        );
        assert_eq!(
            parse_cli(&s(&["--new-window", "--select=/tmp/a.txt"])).unwrap(),
            CliAction::Manager {
                new_window: true,
                target: ManagerTarget::Select(PathBuf::from("/tmp/a.txt")),
            }
        );
        assert!(parse_cli(&s(&["--tab"])).is_err());
        assert!(parse_cli(&s(&["--select"])).is_err());
        assert!(parse_cli(&s(&["--tab", "/tmp", "--select", "/tmp/a"])).is_err());
        assert!(parse_cli(&s(&["--bogus"])).is_err());
    }
}
