use akros_config::Config;
use akros_init::workflow::{Workflow, render};
use clap::Command;
use std::env;
use std::ffi::{OsStr, OsString};

pub(super) fn run(arguments: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let command = Command::new("akros workflow")
        .about("Manage CI, merge, release and deploy workflows declared in akros.toml")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(Command::new("render").about("Write declared workflow files"))
        .subcommand(Command::new("check").about("Check declared workflow files for drift"));
    let matches = command.try_get_matches_from(
        std::iter::once(OsStr::new("akros workflow"))
            .chain(arguments.iter().map(OsString::as_os_str)),
    )?;
    let current = env::current_dir()?;
    let root = akros_check::find_root(&current)
        .ok_or("No akros.toml found in this directory or its parents")?;
    let config = Config::load(root)?;
    if matches.subcommand_name() == Some("render") {
        for path in render(root, &config)? {
            println!("{path}");
        }
    } else {
        for workflow in Workflow::ALL {
            if let Some(drift) = workflow.check(root, &config)? {
                return Err(
                    format!("{}: {drift}. Run akros workflow render.", workflow.path()).into(),
                );
            }
        }
    }
    Ok(())
}
