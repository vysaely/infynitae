//! `infynitae-calc`: tiny native Wayland scratchpad calculator with auto-saved note pages,
//! variables, rolling sums, k/m/b shorthand, percentages, and degree-mode trig/mortar helpers.

mod engine;
mod state;
mod store;
mod ui;
mod window;

use std::process::ExitCode;

const HELP: &str = "\
infynitae-calc — scratchpad calculator with saved notes, variables, sums, and trig (DEG)

Usage:
  infynitae-calc                 open the calculator window
  infynitae-calc --eval EXPR     evaluate an expression and print the result
  infynitae-calc -h, --help      show this help

Shortcuts:
  Click answer / Ctrl+C   copy result
  Ctrl+N / Ctrl+W         new / delete note page
  Ctrl+Tab / Ctrl+1..9    switch note pages
  F2 / double-click tab   rename note page
  Ctrl+B                  toggle notes sidebar
  Ctrl+Z / Ctrl+Shift+Z   undo / redo
  Ctrl+Q                  close";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => match window::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("infynitae-calc: {e}");
                ExitCode::FAILURE
            }
        },
        Some("--eval" | "-e") => {
            let expr = args[1..].join(" ");
            if expr.trim().is_empty() {
                eprintln!("infynitae-calc: --eval needs an expression");
                return ExitCode::FAILURE;
            }
            match engine::eval_single(&expr) {
                Ok((_, _, raw)) => {
                    println!("{raw}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("infynitae-calc: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Some("-h" | "--help") => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("infynitae-calc: unknown option {other}\n\n{HELP}");
            ExitCode::FAILURE
        }
    }
}
