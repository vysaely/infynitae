//! `infynitae-tasks`: Infynitae's System window. Its Tasks pages are the processes grouped by
//! app, the machine's use over the last minute, what starts at login, the services, and each
//! app's use over 30 days; its Settings pages change the config. Started again, it focuses the
//! open window.

mod about;
mod actions;
mod apps;
pub use infynitae_ui::draw;
mod history;
mod instance;
mod lists;
pub use infynitae_ui::look;
mod procs;
mod screens;
mod settings;
mod state;
mod system;
mod ui;
mod window;

use crate::instance::WindowMode;
use infynitae_settings::pages::Page;
use std::process::ExitCode;

const HELP: &str = "\
infynitae-tasks: Infynitae's System Monitor and Settings windows

Opens System Monitor (Processes, Performance, Startup, History), or Settings
with --settings (or --page <settings_id>), focusing the open window if one exists.
In the window: type to search, arrows to move, Enter to open a result, Delete
ends an app, Shift+Delete kills it (asks first), Ctrl+1..4 or Ctrl+Tab change
pages, Ctrl+Q closes.

--settings Open the standalone Settings window (Appearance by default)
--page ID  open on this page (routes automatically to System Monitor or Settings):
           processes, performance, startup, history, display, appearance, windows,
           input, keys, defaults, games, recording, lock, privacy, services,
           advanced, about
--sample   background monitor daemon for History and optional system logs
           (started with the session; configured via MONITOR_* settings)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut page = None;
    let mut mode = WindowMode::Tasks;
    match args.first().map(String::as_str) {
        None => {}
        Some("--settings") if args.len() == 1 => {
            mode = WindowMode::Settings;
            page = Some(mode.default_page());
        }
        Some("--page") => match args.get(1).and_then(|id| Page::from_id(id)) {
            Some(p) if args.len() == 2 => {
                mode = WindowMode::for_page(p);
                page = Some(p);
            }
            _ => {
                eprintln!("infynitae-tasks: --page takes one page id\n\n{HELP}");
                return ExitCode::FAILURE;
            }
        },
        Some("--sample") => {
            let Err(e) = history::run();
            eprintln!("infynitae-tasks: {e}");
            return ExitCode::FAILURE;
        }
        Some("-h" | "--help") => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Some(other) => {
            eprintln!("infynitae-tasks: unknown option {other}\n\n{HELP}");
            return ExitCode::FAILURE;
        }
    }
    // the page first, so the window is on it when it comes to the front; a window from before
    // --page existed does not listen, and only comes to the front
    let handed = match (page, instance::page_socket_for(mode)) {
        (Some(p), Some(socket)) => instance::send_page(&socket, p),
        _ => false,
    };
    if instance::shell_socket().is_some_and(|s| instance::focus_open_window_for(&s, mode)) || handed
    {
        return ExitCode::SUCCESS;
    }
    match window::run(mode, page) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("infynitae-tasks: {e}");
            ExitCode::FAILURE
        }
    }
}
