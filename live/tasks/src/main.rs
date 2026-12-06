//! `infynitae-tasks`: Infynitae's task manager, in tabs: the processes grouped by app, the
//! machine's use over the last minute, what starts at login, the services, and each app's use
//! over 30 days. Started again, it focuses the open window.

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
mod settings;
mod state;
mod system;
mod ui;
mod window;

use std::process::ExitCode;

const HELP: &str = "\
infynitae-tasks: Infynitae's task manager

Opens its window, or focuses the one already open.
In the window: type to search, arrows to move, Delete ends the app, Shift+Delete
kills it (asks first), Ctrl+1 to Ctrl+5 or Ctrl+Tab change tabs, Ctrl+Q closes.

--sample   write each app's CPU and GPU time once a minute for the History tab
           (the session starts it)";

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        None => {}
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
    if instance::shell_socket().is_some_and(|s| instance::focus_open_window(&s)) {
        return ExitCode::SUCCESS;
    }
    match window::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("infynitae-tasks: {e}");
            ExitCode::FAILURE
        }
    }
}
