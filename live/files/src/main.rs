//! `infynitae-files`: shared binary for Infynitae's portal file picker (`--portal`, stage 1)
//! and standalone file manager (stage 2, `docs/FILE_MANAGER.md`).

mod draw;
mod fs_list;
mod look;
mod manager;
mod mime;
mod places;
mod portal;
mod preview;
mod recent;
mod text_input;
mod ui;
mod wayland;

use places::file_uri_to_path;
use portal::protocol::PortalRequest;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Clone, Debug, PartialEq, Eq)]
enum CliAction {
    Help,
    Portal,
    Manager { initial_dir: Option<PathBuf> },
}

fn parse_cli(args: &[String]) -> Result<CliAction, String> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(CliAction::Help);
    }
    if args.first().map(String::as_str) == Some("--portal") {
        return Ok(CliAction::Portal);
    }

    let mut initial_dir: Option<PathBuf> = None;
    for arg in args {
        match arg.as_str() {
            "--new-window" | "--standalone" => {}
            "--portal" => return Ok(CliAction::Portal),
            other if other.starts_with('-') => {
                return Err(format!("unknown option: {other}"));
            }
            raw => {
                if initial_dir.is_none() {
                    let path = if raw.starts_with("file://") {
                        file_uri_to_path(raw).ok_or_else(|| format!("invalid file URI: {raw}"))?
                    } else {
                        PathBuf::from(raw)
                    };
                    initial_dir = Some(if path.is_file() {
                        path.parent().map(PathBuf::from).unwrap_or(path)
                    } else {
                        path
                    });
                }
            }
        }
    }

    Ok(CliAction::Manager { initial_dir })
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
                 infynitae-files --portal               Read one FileChooser JSON request from stdin and write the reply to stdout"
            );
            ExitCode::SUCCESS
        }
        CliAction::Portal => run_portal_mode(),
        CliAction::Manager { initial_dir } => {
            match manager::wayland::run_manager_window(initial_dir) {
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
            parse_cli(&s(&[])).unwrap(),
            CliAction::Manager { initial_dir: None }
        );
        assert_eq!(
            parse_cli(&s(&["--new-window", "/tmp"])).unwrap(),
            CliAction::Manager {
                initial_dir: Some(PathBuf::from("/tmp")),
            }
        );
        assert_eq!(
            parse_cli(&s(&["file:///tmp/my%20folder"])).unwrap(),
            CliAction::Manager {
                initial_dir: Some(PathBuf::from("/tmp/my folder")),
            }
        );
        assert!(parse_cli(&s(&["--bogus"])).is_err());
    }
}
