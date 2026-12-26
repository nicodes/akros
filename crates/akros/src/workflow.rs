use akros_config::{CONFIG_PATH, Config, Pin, ReleaseTag};
use akros_init::workflow::{Workflow, render, update};
use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{env, process};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_DECLARATIONS_BYTES: u64 = 1024 * 1024;

pub(super) fn cli() -> Command {
    let local_command = |name, description| {
        Command::new(name).about(description).arg(
            Arg::new("declarations-only")
                .long("declarations-only")
                .action(ArgAction::SetTrue)
                .hide(true),
        )
    };
    Command::new("akros workflow")
        .about("Manage workflows declared in akros.toml")
        .after_help(
            "For source-bound Godot app CI, set ci = \"godot-app-source-bound\" under [workflows].\n\
             For Godot add-on CI, set ci = \"godot-addon\", \"godot-addon-20-minutes\", or \"godot-addon-40-minutes-setup-token\" under [workflows].\n\
             For prepared application CI, set kind = \"prepared-application\" and qualification_reports = \"browser-integration-e2e\" or \"security-integration\" under [workflows.ci].\n\
             For website CI, set kind = \"website-check\" and context = \"test\" or \"ci\" under [workflows.ci].\n\
             For the fixed website Test workflow with inline merge preparation, set kind = \"website-check-inline\" under [workflows.ci].\n\
             For macOS 15 native CI with the Windows x86-64 compile cache on pushes and pull requests to main, set ci = \"rust-cli-native-six-platform-macos-15-windows-cache\" under [workflows].\n\
             For four-target Linux and macOS CI, set kind = \"rust-cli-native-four-platform\" and advisory_env under [workflows.ci].\n\
             For Godot add-on Security, set kind = \"godot-addon\", daily_at_utc, timeout_minutes, and preparation under [workflows.security].\n\
             For pull-request Source checks, set source_checks = \"bash-script\" under [workflows] and check in scripts/source-checks.sh.\n\
             For website advisory Security with Mise setup, set kind = \"website-advisory\", daily_at_utc, and task = \"test:security\" or \"vuln\" under [workflows.security].\n\
             For Preview signal, set preview_signal = \"blacksmith-2vcpu-ubuntu-2404\" or \"ubuntu-24.04\" under [workflows].",
        )
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(local_command("render", "Write declared workflow files"))
        .subcommand(local_command("check", "Check declared workflow files for drift"))
        .subcommand(
            Command::new("update")
                .about("Prepare a workflow update using a verified Akros release")
                .long_about("Preview a workflow-only update. Verify the exact target release and render its declared workflows in a temporary directory. Use --apply to write the pin, declarations, workflows and their Git line-ending rules together. Use a target release that supports this command.")
                .arg(Arg::new("release").long("release").value_name("TAG").required(true))
                .arg(Arg::new("sha").long("sha").value_name("COMMIT").required(true))
                .arg(
                    Arg::new("declarations")
                        .long("declarations")
                        .value_name("FILE")
                        .value_parser(value_parser!(PathBuf))
                        .help("Read a replacement [workflows] table from a TOML file"),
                )
                .arg(Arg::new("apply").long("apply").action(ArgAction::SetTrue)),
        )
}

pub(super) fn run(arguments: &[OsString]) -> Result<()> {
    let matches = cli().try_get_matches_from(
        std::iter::once(OsStr::new("akros workflow"))
            .chain(arguments.iter().map(OsString::as_os_str)),
    )?;
    let current = env::current_dir()?;
    let root = akros_check::find_root(&current)
        .ok_or("No akros.toml found in this directory or its parents")?;
    let (action, options) = matches.subcommand().unwrap();
    if action == "update" {
        return run_update(root, options);
    }
    let config = if options.get_flag("declarations-only") {
        Config::parse(&read_declarations(&root.join(CONFIG_PATH))?)?
    } else {
        Config::load(root)?
    };
    if action == "render" {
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

fn run_update(root: &Path, options: &ArgMatches) -> Result<()> {
    let target = Pin::from_release(
        options.get_one::<String>("sha").unwrap(),
        ReleaseTag::parse(options.get_one::<String>("release").unwrap())?,
    )?;
    let declarations = options
        .get_one::<PathBuf>("declarations")
        .map(|path| read_declarations(path))
        .transpose()?;
    let write = options.get_flag("apply");
    let paths = update(root, &target, declarations.as_deref(), write, |staged| {
        let binary = crate::runtime::install_verified(&staged.join("release-cache"), &target)?;
        for command in ["render", "check"] {
            crate::process_output::bounded(
                process::Command::new(&binary)
                    .current_dir(staged)
                    .args(["workflow", command, "--declarations-only"])
                    .env_remove("AKROS_DEV")
                    .env_remove("AKROS_ALLOW_DOWNLOAD"),
                Duration::from_secs(30),
            )?;
        }
        Ok(())
    })?;
    for path in paths {
        println!("{path}");
    }
    Ok(())
}

fn read_declarations(path: &Path) -> Result<String> {
    let mut contents = String::new();
    crate::regular_file::open(path, MAX_DECLARATIONS_BYTES)?
        .take(MAX_DECLARATIONS_BYTES + 1)
        .read_to_string(&mut contents)?;
    if contents.len() as u64 > MAX_DECLARATIONS_BYTES {
        return Err(format!("{} exceeds 1 MiB", path.display()).into());
    }
    Ok(contents)
}
