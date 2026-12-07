//! `infynitae-tasks`: Infynitae's System window. Its Tasks pages are the processes grouped by
//! app, the machine's use over the last minute, what starts at login, the services, and each
//! app's use over 30 days; its Settings pages change the config. Started again, it focuses the
//! open window.

mod about;
mod actions;
mod apps;
// the Files app's drawing and theme code (live/files), built into this binary as it is there;
// what only Files uses of it stays unused here
#[allow(dead_code)]
#[path = "../../files/src/draw.rs"]
mod draw;
mod history;
mod instance;
mod lists;
#[allow(dead_code)]
#[path = "../../files/src/look.rs"]
mod look;
mod procs;
mod screens;
mod settings;
mod state;
mod system;
mod ui;
mod window;

use infynitae_settings::pages::Page;
use std::process::ExitCode;

const HELP: &str = "\
infynitae-tasks: Infynitae's System window (task manager and settings)

Opens its window, or focuses the one already open.
In the window: type to search settings, pages and what runs, arrows to move,
Enter to open a result, Delete ends the app, Shift+Delete kills it (asks first),
Ctrl+1 to Ctrl+5 or Ctrl+Tab change pages, Ctrl+Q closes.

--page ID  open on this page: processes, performance, startup, services,
           history, display, appearance, windows, input, defaults, games,
           recording, lock, privacy or advanced
--sample   write each app's CPU and GPU time once a minute for the History tab
           (the session starts it)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut page = None;
    match args.first().map(String::as_str) {
        None => {}
        Some("--page") => match args.get(1).and_then(|id| Page::from_id(id)) {
            Some(p) if args.len() == 2 => page = Some(p),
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
    let handed = match (page, instance::page_socket()) {
        (Some(p), Some(socket)) => instance::send_page(&socket, p),
        _ => false,
    };
    if instance::shell_socket().is_some_and(|s| instance::focus_open_window(&s)) || handed {
        return ExitCode::SUCCESS;
    }
    match window::run(page) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("infynitae-tasks: {e}");
            ExitCode::FAILURE
        }
    }
}
