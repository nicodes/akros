#![forbid(unsafe_code)]

mod clean;
mod enrollment;
mod github_artifacts;
mod godot;
mod packet;
mod process_output;
mod publication;
mod reconciliation;
mod regular_file;
mod runtime;
mod runtime_inputs;

use std::env;
use std::ffi::{OsStr, OsString};
use std::process::ExitCode;

const HELP: &str = "Usage: akros <command>

Commands:
  stack     Preview or run managed tests with plan or test
  check     Check the current repository
  clean     Remove declared generated outputs
  init      Scaffold an app with --stack <stack>
  template  Display a current stack template
  merge     Check or reconcile dependency updates
  package   Archive a built application
  packet    Prepare or verify a Komizo delivery packet
  release   Plan, verify, or publish an application release
  godot     Validate native Godot tests and select suites for a shard
  runtime-inputs  Prepare application runtime files from a manifest
  help      Show available commands
  version   Show the installed version";

fn main() -> ExitCode {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    if let Some(result) = runtime::dispatch(&arguments) {
        return result;
    }
    match arguments.as_slice() {
        [command, action] if command == "stack" => {
            return enrollment::finish(stack(action));
        }
        [command, manifest] if command == "runtime-inputs" => {
            return enrollment::finish(runtime_inputs::run(manifest));
        }
        [command, rest @ ..] if command == "clean" => {
            return enrollment::finish(clean::run(rest));
        }
        [command, rest @ ..] if command == "godot" => {
            return enrollment::finish(godot::run(rest));
        }
        [command, rest @ ..] if command == "merge" => {
            return enrollment::finish(reconciliation::run(rest));
        }
        [command, rest @ ..] if command == "package" => {
            return enrollment::finish(publication::package(rest));
        }
        [command, rest @ ..] if command == "packet" => {
            return enrollment::finish(delivery(rest));
        }
        [command, rest @ ..] if command == "release" => {
            return enrollment::finish(publication::release(rest));
        }
        [command, rest @ ..] if command == "init" => {
            return enrollment::finish(enrollment::initialize(rest));
        }
        [command, path] if command == "template" => {
            return enrollment::finish(enrollment::template(path));
        }
        [command, rest @ ..] if command == "check" => return check_options(rest),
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
            runtime::print_version();
        }
        _ => {
            eprintln!("error: expected one command\n\n{HELP}");
            return ExitCode::from(64);
        }
    }

    ExitCode::SUCCESS
}

fn check_options(arguments: &[OsString]) -> ExitCode {
    let options = clap::Command::new("akros check")
        .about("Check the current repository")
        .arg(
            clap::Arg::new("format")
                .long("format")
                .value_parser(["github"]),
        )
        .arg(
            clap::Arg::new("explain")
                .long("explain")
                .value_name("RULE")
                .conflicts_with("format"),
        )
        .try_get_matches_from(
            std::iter::once(OsStr::new("akros check"))
                .chain(arguments.iter().map(OsString::as_os_str)),
        );
    let options = match options {
        Ok(options) => options,
        Err(error) => return enrollment::finish(Err(error.into())),
    };
    if let Some(rule) = options.get_one::<String>("explain") {
        if let Some(explanation) = akros_check::explain(rule) {
            println!("{rule}: {explanation}");
            return ExitCode::SUCCESS;
        }
        eprintln!("error: unknown check rule {rule}");
        return ExitCode::from(64);
    }
    check(options.contains_id("format"))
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
            ExitCode::from(u8::from(
                findings
                    .iter()
                    .any(|finding| finding.severity == akros_check::Severity::Error),
            ))
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn stack(action: &OsStr) -> Result<(), Box<dyn std::error::Error>> {
    if action != "plan" && action != "test" {
        return Err("Usage: akros stack plan | test".into());
    }
    let root = akros_check::find_root(&env::current_dir()?)
        .ok_or("Missing akros.toml")?
        .to_owned();
    let tests = akros_check::test_plan(&root)?;
    if action == "test" && env::var_os("AKROS_RUNNING_TESTS").is_some() {
        return Err("Recursive stack test invocation".into());
    }
    for test in tests {
        if action == "plan" {
            println!("mise run {test}");
        } else if !std::process::Command::new("mise")
            .current_dir(&root)
            .args(["run", &test])
            .env("AKROS_RUNNING_TESTS", "1")
            .status()?
            .success()
        {
            return Err(format!("{test} failed").into());
        }
    }
    Ok(())
}

fn delivery(args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(client) = env::var_os("KOMIZO_BIN") {
        let status = std::process::Command::new(client)
            .arg("packet")
            .args(args)
            .status()?;
        if !status.success() {
            return Err(format!("Komizo packet command failed with {status}").into());
        }
        return Ok(());
    }
    packet::run(args)
}
