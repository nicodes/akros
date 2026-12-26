use crate::{
    changed_paths, check_cli, clean, enrollment, fix, fleet, godot, inspect, lifecycle,
    publication, reconciliation, runtime, security, workflow,
};
use clap::Command;
use std::ffi::{OsStr, OsString};

pub(super) const USAGE: &str = "Usage: akros <command>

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
  clean     Remove generated paths; literal help-flag paths require local cleanup
  init      Scaffold an app with repeated --recipe NAME[:PATH] [--with-komizo]
  template  Display a current recipe template
  workflow  Render, check or update declared workflow files
  merge     Check or reconcile dependency updates; merge status scans owners or inspects one dependency pull request
  package   Archive a built application
  release   Plan, verify, or publish an application release
  godot     Validate native Godot tests and select suites for a shard
  runtime-inputs  Prepare application runtime files from a manifest
  help      Show available commands
  version   Show the repository evaluator's version (or the launcher outside a repository)

Use akros <command> --help or -h before -- to show command usage.
Use akros --which to report the repository pin and its local availability.
Use akros --self-version to show the installed launcher's version.";

fn is_help(argument: &OsStr) -> bool {
    argument == "--help" || argument == "-h"
}

// Help is rendered from parser definitions or static usage. Never call a command handler here.
pub(super) fn show(arguments: &[OsString]) -> bool {
    match arguments {
        [] => println!("{USAGE}"),
        [argument, ..] if is_help(argument) => println!("{USAGE}"),
        [argument] if argument == "help" => println!("{USAGE}"),
        [terminator, ..] if terminator == "--" => return false,
        [command, rest @ ..] => {
            let options = rest.split(|argument| argument == "--").next().unwrap();
            let (subject, long) =
                if command == "workflow" && options.first().is_some_and(|a| a == "help") {
                    (options.get(1), true)
                } else if let Some(flag) = options.iter().find(|argument| is_help(argument)) {
                    (
                        options.iter().find(|argument| !is_help(argument)),
                        *flag == "--help",
                    )
                } else {
                    return false;
                };
            let subject = subject.and_then(|value| value.to_str()).unwrap_or_default();
            command_help(command.to_str().unwrap_or_default(), subject, long);
        }
    }
    println!("\nHelp supplied by the installed launcher (repository pin not loaded):");
    runtime::print_version();
    true
}

fn command_help(command: &str, subject: &str, long: bool) {
    let mut cli = match command {
        "build" | "dev" | "doctor" | "plan" | "setup" | "test" => lifecycle::cli(command),
        "changed-paths" => changed_paths::cli(),
        "check" => check_cli(),
        "fleet" => fleet::cli(),
        "godot" => godot::cli(subject),
        "init" => enrollment::init_cli(),
        "merge" if subject == "status" => reconciliation::status_cli(),
        "merge" => reconciliation::cli(),
        "operations" => fleet::operations_options(),
        "package" => publication::package_cli(subject == "--verify-addon"),
        "recipe" | "stack" if subject == "security" => security::cli(),
        "release" => publication::release_cli(subject),
        "upgrade" => fleet::cli()
            .bin_name("akros upgrade")
            .about("Plan or apply reviewed workspace changes")
            .mut_arg("operation", |arg| arg.hide(true))
            .mut_arg("step", |arg| arg.hide(true))
            .override_usage("akros upgrade <plan|apply> --inventory <FILE> [OPTIONS]"),
        "workflow" => {
            let mut cli = workflow::cli();
            cli.build();
            cli.find_subcommand(subject).cloned().unwrap_or(cli)
        }
        _ => {
            println!(
                "{}",
                match command {
                    "clean" => clean::USAGE,
                    "fix" => fix::USAGE,
                    "inspect" => inspect::USAGE,
                    "recipe" | "stack" => {
                        "Usage: akros recipe plan [--format json] | test | security [OPTIONS]"
                    }
                    "runtime-inputs" => "Usage: akros runtime-inputs <MANIFEST>",
                    "template" => "Usage: akros template <PATH>",
                    "version" | "--version" | "-V" => {
                        "Usage: akros version\n\nShow the version of the repository evaluator.\nUse akros --self-version to show the launcher's version."
                    }
                    "--which" =>
                        "Usage: akros --which\n\nReport the expected pin and whether it is available locally.",
                    "--fetch" =>
                        "Usage: akros --fetch\n\nInstall the verified repository pin in the local cache.",
                    "--self-version" =>
                        "Usage: akros --self-version\n\nShow the version of the installed launcher.",
                    _ => USAGE,
                }
            );
            return;
        }
    };
    print_clap(&mut cli, long);
}

fn print_clap(cli: &mut Command, long: bool) {
    let _ = if long {
        cli.print_long_help()
    } else {
        cli.print_help()
    };
    println!();
}
