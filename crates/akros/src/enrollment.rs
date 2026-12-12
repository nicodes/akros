use akros_config::{Config, Pin, Stack};
use clap::{Arg, ArgAction, Command, error::ErrorKind};
use std::env;
use std::ffi::{OsStr, OsString};
use std::process::ExitCode;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn initialize(arguments: &[OsString]) -> Result<()> {
    let mut command = Command::new("akros init")
        .about("Scaffold a repository or convert its legacy configuration")
        .arg(
            Arg::new("stack")
                .long("stack")
                .value_parser([
                    "rust-cli",
                    "godot-game",
                    "godot-addon",
                    "react-native",
                    "github-actions",
                ])
                .required_unless_present("from-cookbook"),
        )
        .arg(
            Arg::new("from-cookbook")
                .long("from-cookbook")
                .action(ArgAction::SetTrue)
                .conflicts_with_all(["stack", "force"]),
        )
        .arg(
            Arg::new("yes")
                .long("yes")
                .requires("from-cookbook")
                .action(ArgAction::SetTrue),
        )
        .arg(Arg::new("version").long("version").value_name("TAG"))
        .arg(Arg::new("force").long("force").action(ArgAction::SetTrue));
    let arguments = command.try_get_matches_from_mut(
        std::iter::once(OsStr::new("akros init")).chain(arguments.iter().map(OsString::as_os_str)),
    )?;
    let version = arguments.get_one::<String>("version").map(String::as_str);
    if arguments.get_flag("from-cookbook") && !arguments.get_flag("yes") {
        if version.is_some() {
            return Err(command
                .error(
                    ErrorKind::MissingRequiredArgument,
                    "Specify --yes to apply a conversion with --version",
                )
                .into());
        }
        let plan = akros_init::inspect_conversion(&env::current_dir()?)?;
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }
    if arguments.get_flag("from-cookbook") {
        let pin = akros_init::resolve(version)?;
        let root = env::current_dir()?;
        for path in akros_init::apply_conversion(&root, &pin)? {
            println!("{}", path.strip_prefix(&root)?.display());
        }
        let findings = akros_check::check(&root)?;
        for finding in &findings {
            eprintln!("{finding}");
        }
        if findings
            .iter()
            .any(|finding| finding.severity == akros_check::Severity::Error)
        {
            return Err(
                "Conversion files were written and still need the fixes listed above".into(),
            );
        }
        return Ok(());
    }
    let stack = arguments
        .get_one::<String>("stack")
        .and_then(|value| Stack::parse(value))
        .ok_or("akros init requires --stack")?;
    let root = env::current_dir()?;
    let pin = akros_init::resolve(version)?;
    for path in akros_init::initialize(&root, stack, &pin, arguments.get_flag("force"))? {
        println!("{}", path.strip_prefix(&root)?.display());
    }
    Ok(())
}

pub(super) fn template(path: &OsStr) -> Result<()> {
    let path = path.to_str().ok_or("template paths must use UTF-8")?;
    let current = env::current_dir()?;
    let root = akros_check::find_root(&current)
        .ok_or("No akros.toml found in this directory or its parents")?;
    let config = Config::load(root)?;
    let pin = Pin::load(root)?;
    let render = if config.stack_version.is_some() {
        akros_init::managed_template
    } else {
        akros_init::template
    };
    print!("{}", render(config.stack, path, &pin)?);
    Ok(())
}

pub(super) fn finish(result: Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.is::<clap::Error>() => {
            let error = error.downcast::<clap::Error>().unwrap();
            let _ = error.print();
            ExitCode::from(if error.use_stderr() { 64 } else { 0 })
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
