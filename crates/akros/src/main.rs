#![forbid(unsafe_code)]

mod audit;
mod changed_paths;
mod clean;
mod enrollment;
mod fix;
mod fleet;
mod github_artifacts;
mod godot;
mod inspect;
mod lifecycle;
mod process_output;
mod publication;
mod reconciliation;
mod runtime;
mod runtime_inputs;
mod security;
mod source_scan;
mod workflow;

use akros_init::regular_file;
use std::env;
use std::ffi::{OsStr, OsString};
use std::process::ExitCode;

const HELP: &str = "Usage: akros <command>

Commands:
  inspect   Describe the app and its declared commands [--format json]
  doctor    Diagnose local configuration and Mise availability [--format json]
  plan      Preview setup, build and test, or a single phase [--recipe ID | --changed PATH | --since REV]
  changed-paths  Check whether a GitHub pull request changed any of the given paths
  setup     Run the repository setup task
  build     Build and verify outputs
  test      Run implemented tests
  dev       Start the declared development task
  upgrade   Plan or apply reviewed workspace changes with --inventory FILE
  fleet     Inspect dependencies, verify evidence and run resumable rollouts
  operations  List, inspect or resume approved upgrades
  recipe    Plan and run managed tests or shared security checks
  check     Check the current repository [--format json|github]
  fix       Align duplicate references: delivery-refs [--check] [--format json]
  clean     Remove declared generated outputs
  init      Scaffold an app with repeated --recipe NAME[:PATH] [--with-komizo]
  template  Display a current recipe template
  workflow  Render, check or update declared workflow files
  merge     Check or reconcile dependency updates; merge status lists what needs somebody for --owner NAME
  package   Archive a built application
  release   Plan, verify, or publish an application release
  godot     Validate native Godot tests and select suites for a shard
  runtime-inputs  Prepare application runtime files from a manifest
  help      Show available commands
  version   Show the installed version";

fn main() -> ExitCode {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    match arguments.as_slice() {
        [] => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        [argument] if matches!(argument.to_str(), Some("help" | "--help" | "-h")) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        [command, rest @ ..] if command == "inspect" => return inspect::run(rest),
        // Runs in the installed binary, so a repository pinned to an older Akros can repair the
        // references that its pinned check rejects.
        [command, rest @ ..] if command == "fix" => return fix::run(rest),
        // The installed binary prepares the transition from the current pin to the target pin.
        [command, action, ..] if command == "workflow" && action == "update" => {
            return enrollment::finish(workflow::run(&arguments[1..]));
        }
        [command, rest @ ..]
            if command == "workflow" && rest.iter().any(|a| a == "--help" || a == "-h") =>
        {
            return enrollment::finish(workflow::run(rest));
        }
        // Looks at many repositories, so the pin of the current one does not matter.
        [command, action, rest @ ..] if command == "merge" && action == "status" => {
            return enrollment::finish(reconciliation::status(rest));
        }
        [command, rest @ ..]
            if matches!(command.to_str(), Some("plan" | "doctor" | "setup"))
                || (matches!(command.to_str(), Some("setup" | "dev" | "build" | "test"))
                    && rest.iter().any(|a| a == "--help" || a == "-h")) =>
        {
            return lifecycle::run(command.to_str().unwrap(), rest);
        }
        [command, ..] if command == "upgrade" => {
            if !arguments.iter().any(|a| {
                a == "--inventory"
                    || a.to_str().is_some_and(|s| s.starts_with("--inventory="))
                    || a == "--help"
                    || a == "-h"
            }) {
                println!(
                    "{}",
                    serde_json::json!({"version":1,"ok":false,"error":"Use akros upgrade plan or apply with --inventory FILE"})
                );
                return ExitCode::from(64);
            }
            return fleet::run(&arguments);
        }
        [command, rest @ ..] if command == "operations" => return fleet::operations_cli(rest),
        [command, rest @ ..] if command == "fleet" => return fleet::run(rest),
        _ => {}
    }
    if let Some(result) = runtime::dispatch(&arguments) {
        return result;
    }
    match arguments.as_slice() {
        [command, rest @ ..] if command == "changed-paths" => return changed_paths::run(rest),
        [command, rest @ ..] if matches!(command.to_str(), Some("dev" | "build" | "test")) => {
            return lifecycle::run(command.to_str().unwrap(), rest);
        }
        [command, action, rest @ ..] if command == "recipe" && action == "security" => {
            return security::run(rest);
        }
        [command, action] if command == "recipe" || command == "stack" => {
            return enrollment::finish(stack(action, false));
        }
        [command, action, format, value]
            if (command == "recipe" || command == "stack")
                && action == "plan"
                && format == "--format"
                && value == "json" =>
        {
            return match stack(action, true) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    println!(
                        "{}",
                        serde_json::json!({"version": 1, "ok": false, "error": error.to_string()})
                    );
                    ExitCode::FAILURE
                }
            };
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
        [command, rest @ ..] if command == "release" => {
            return enrollment::finish(publication::release(rest));
        }
        [command, rest @ ..] if command == "init" => {
            return enrollment::finish(enrollment::initialize(rest));
        }
        [command, path] if command == "template" => {
            return enrollment::finish(enrollment::template(path));
        }
        [command, rest @ ..] if command == "workflow" => {
            return enrollment::finish(workflow::run(rest));
        }
        [command, rest @ ..] if command == "check" => return check_options(rest),
        _ => {}
    }
    let command = match arguments.as_slice() {
        [argument] => argument.to_str(),
        _ => None,
    };

    match command {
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
        .about("Check the current repository [--format json|github]")
        .arg(
            clap::Arg::new("format")
                .long("format")
                .value_parser(["github", "json"]),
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
    check(options.get_one::<String>("format").map(String::as_str))
}

fn check(format: Option<&str>) -> ExitCode {
    let findings = env::current_dir()
        .map_err(|error| error.to_string())
        .and_then(|path| {
            let root = akros_check::find_root(&path)
                .ok_or_else(|| "No akros.toml found in this directory or its parents".to_owned())?;
            akros_check::check(root).map_err(|error| error.to_string())
        });
    match findings {
        Ok(findings) => {
            let failed = findings
                .iter()
                .any(|f| f.severity == akros_check::Severity::Error);
            if format == Some("json") {
                let rows: Vec<_> = findings.iter().map(akros_check::Finding::json).collect();
                println!(
                    "{}",
                    serde_json::json!({"version": 1, "ok": !failed, "findings": rows})
                );
            } else {
                for finding in &findings {
                    if format == Some("github") {
                        println!("{}", finding.annotation());
                    } else {
                        println!("{finding}");
                    }
                }
            }
            ExitCode::from(u8::from(failed))
        }
        Err(error) if format == Some("json") => {
            println!(
                "{}",
                serde_json::json!({"version": 1, "ok": false, "error": error, "findings": []})
            );
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn stack(action: &OsStr, json: bool) -> Result<(), Box<dyn std::error::Error>> {
    if action != "plan" && action != "test" {
        return Err("Usage: akros recipe plan [--format json] | test".into());
    }
    let root = akros_check::find_root(&env::current_dir()?)
        .ok_or("Missing akros.toml")?
        .to_owned();
    let tests = akros_check::test_plan(&root)?;
    if json {
        let config = akros_config::Config::load(&root)?;
        let mut report = serde_json::json!({"version": 1,"ok": true,
            "delivery": config.delivery.map(|_| "komizo"), "tasks":tests});
        if config.version == 2 {
            report["recipes"] = config.recipe_report();
        } else {
            report["stack"] = config.stack.as_str().into();
            report["stack_version"] = config.stack_version.into();
        }
        println!("{report}");
        return Ok(());
    }
    if action == "test" && env::var_os("AKROS_RUNNING_TESTS").is_some() {
        return Err("Recursive stack test invocation".into());
    }
    for test in tests {
        if action == "plan" {
            println!("mise run {test}");
        } else if !runtime::stack_task(&test)
            .current_dir(&root)
            .status()?
            .success()
        {
            return Err(format!("{test} failed").into());
        }
    }
    Ok(())
}
