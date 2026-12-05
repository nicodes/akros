#![forbid(unsafe_code)]

mod enrollment;

use std::env;
use std::process::ExitCode;

const HELP: &str = "Usage: akros <command>\n\nCommands:\n  check     Check the current repository\n  init      Scaffold an app with --stack rust-cli\n  template  Display a current stack template\n  help      Show available commands\n  version   Show the installed version";

fn main() -> ExitCode {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    match arguments.as_slice() {
        [command, rest @ ..] if command == "init" => {
            return enrollment::finish(enrollment::initialize(rest));
        }
        [command, path] if command == "template" => {
            return enrollment::finish(enrollment::template(path));
        }
        [command] if command == "check" => return check(false),
        [command, flag, value] if command == "check" && flag == "--format" && value == "github" => {
            return check(true);
        }
        [command, flag, value] if command == "check" && flag == "--explain" => {
            if let Some(explanation) = value.to_str().and_then(akros_check::explain) {
                println!("{}: {explanation}", value.to_string_lossy());
                return ExitCode::SUCCESS;
            }
            eprintln!("error: unknown check rule {}", value.to_string_lossy());
            return ExitCode::from(64);
        }
        _ => {}
    }
    let command = match arguments.as_slice() {
        [] => Some("help"),
        [argument] => argument.to_str(),
        _ => None,
    };

    match command {
        Some("help" | "--help" | "-h") => println!("{HELP}"),
        Some("version" | "--version" | "-V") => {
            let version = option_env!("AKROS_RELEASE_TAG").unwrap_or(env!("CARGO_PKG_VERSION"));
            if let Some(commit) = option_env!("AKROS_BUILD_SHA") {
                println!("akros {version} ({commit})");
            } else {
                println!("akros {version}");
            }
        }
        _ => {
            eprintln!("error: expected one command\n\n{HELP}");
            return ExitCode::from(64);
        }
    }

    ExitCode::SUCCESS
}

fn check(github: bool) -> ExitCode {
    let findings = env::current_dir()
        .map_err(|error| error.to_string())
        .and_then(|path| {
            let root = akros_check::find_root(&path)
                .ok_or_else(|| "No akros.toml found in this directory or its parents".to_owned())?;
            akros_check::check(root).map_err(|error| error.to_string())
        });
    match findings {
        Ok(findings) => {
            for finding in &findings {
                if github {
                    println!("{}", finding.annotation());
                } else {
                    println!("{finding}");
                }
            }
            ExitCode::from(u8::from(!findings.is_empty()))
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
