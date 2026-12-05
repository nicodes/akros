#![forbid(unsafe_code)]

use std::env;
use std::process::ExitCode;

const HELP: &str = "Usage: akros <command>\n\nCommands:\n  help     Show available commands\n  version  Show the installed version";

fn main() -> ExitCode {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    let command = match arguments.as_slice() {
        [] => Some("help"),
        [argument] => argument.to_str(),
        _ => None,
    };

    match command {
        Some("help" | "--help" | "-h") => println!("{HELP}"),
        Some("version" | "--version" | "-V") => {
            println!("akros {}", env!("CARGO_PKG_VERSION"));
        }
        _ => {
            eprintln!("error: expected one command\n\n{HELP}");
            return ExitCode::from(64);
        }
    }

    ExitCode::SUCCESS
}
