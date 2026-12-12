use akros_config::{Config, Delivery, Pin, Stack};
use clap::{Arg, ArgAction, Command, error::ErrorKind};
use std::env;
use std::ffi::{OsStr, OsString};
use std::process::ExitCode;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn initialize(arguments: &[OsString]) -> Result<()> {
    let mut command = Command::new("akros init")
        .about("Scaffold a repository")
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
                .required(true),
        )
        .arg(Arg::new("with-komizo").long("with-komizo").action(ArgAction::SetTrue)
             .help("Add the Komizo client and delivery workflows to a Godot game or React Native app"))
        .arg(Arg::new("version").long("version").value_name("TAG"))
        .arg(Arg::new("force").long("force").action(ArgAction::SetTrue));
    let arguments = command.try_get_matches_from_mut(
        std::iter::once(OsStr::new("akros init")).chain(arguments.iter().map(OsString::as_os_str)),
    )?;
    let version = arguments.get_one::<String>("version").map(String::as_str);
    let stack = arguments
        .get_one::<String>("stack")
        .and_then(|value| Stack::parse(value))
        .ok_or("akros init requires --stack")?;
    let delivery = arguments
        .get_flag("with-komizo")
        .then_some(Delivery::Komizo);
    if delivery.is_some() && !stack.supports_delivery() {
        return Err(command
            .error(
                ErrorKind::ArgumentConflict,
                "--with-komizo requires godot-game or react-native",
            )
            .into());
    }
    let root = env::current_dir()?;
    let pin = akros_init::resolve(version)?;
    for path in akros_init::initialize(&root, stack, delivery, &pin, arguments.get_flag("force"))? {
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
    print!("{}", render(config.stack, config.delivery, path, &pin)?);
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
