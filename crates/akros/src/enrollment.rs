use akros_config::{Config, Delivery, Pin, Stack};
use akros_init::workflow::Workflow;
use clap::{Arg, ArgAction, ArgGroup, Command, error::ErrorKind};
use std::env;
use std::ffi::{OsStr, OsString};
use std::process::ExitCode;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn init_cli() -> Command {
    Command::new("akros init")
        .about("Scaffold a repository")
        .group(ArgGroup::new("profile").args(["recipe", "stack"]).required(true))
        .arg(
            Arg::new("recipe")
                .long("recipe")
                .value_name("TYPE[:PATH]")
                .action(ArgAction::Append)
                .help("Add a recipe at a repository-relative path (defaults to .); repeat to compose recipes"),
        )
        .arg(
            Arg::new("stack")
                .long("stack")
                .value_parser([
                    "rust-cli",
                    "godot-game",
                    "godot-addon",
                    "react-native",
                    "github-actions",
                ]),
        )
        .arg(Arg::new("with-komizo").long("with-komizo").action(ArgAction::SetTrue)
             .help("Add the Komizo client and delivery workflows"))
        .arg(Arg::new("version").long("version").value_name("TAG"))
        .arg(Arg::new("force").long("force").action(ArgAction::SetTrue))
}

pub(super) fn initialize(arguments: &[OsString]) -> Result<()> {
    let mut command = init_cli();
    let arguments = command.try_get_matches_from_mut(
        std::iter::once(OsStr::new("akros init")).chain(arguments.iter().map(OsString::as_os_str)),
    )?;
    let version = arguments.get_one::<String>("version").map(String::as_str);
    let stack = arguments
        .get_one::<String>("stack")
        .and_then(|value| Stack::parse(value));
    let delivery = arguments
        .get_flag("with-komizo")
        .then_some(Delivery::Komizo);
    if delivery.is_some() && stack.is_some_and(|stack| !stack.supports_delivery()) {
        return Err(command
            .error(
                ErrorKind::ArgumentConflict,
                "--with-komizo requires godot-game or react-native",
            )
            .into());
    }
    let recipes = arguments
        .get_many::<String>("recipe")
        .into_iter()
        .flatten()
        .map(|spec| {
            akros_init::parse_recipe_spec(spec)
                .map_err(|error| command.error(ErrorKind::InvalidValue, error.to_string()))
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if stack.is_none()
        && let Some(version) = version
    {
        require_recipe_release(version)
            .map_err(|error| command.error(ErrorKind::InvalidValue, error.to_string()))?;
    }
    let root = env::current_dir()?;
    let pin = akros_init::resolve(version)?;
    let force = arguments.get_flag("force");
    let paths = match stack {
        Some(stack) => akros_init::initialize(&root, stack, delivery, &pin, force)?,
        None => {
            require_recipe_release(pin.tag().as_str())?;
            akros_init::initialize_recipes(&root, &recipes, delivery, &pin, force)?
        }
    };
    for path in paths {
        println!("{}", path.strip_prefix(&root)?.display());
    }
    Ok(())
}

fn require_recipe_release(tag: &str) -> Result<()> {
    let version = tag
        .strip_prefix('v')
        .ok_or("Expected a release tag in vX.Y.Z format")?;
    if semver::Version::parse(version)? < semver::Version::new(0, 7, 0) {
        return Err(
            format!("Recipes require Akros v0.7.0 or newer, but {tag} was selected").into(),
        );
    }
    Ok(())
}

pub(super) fn template(path: &OsStr) -> Result<()> {
    let path = path.to_str().ok_or("template paths must use UTF-8")?;
    let current = env::current_dir()?;
    let root = akros_check::find_root(&current)
        .ok_or("No akros.toml found in this directory or its parents")?;
    let config = Config::load(root)?;
    if let Some(workflow) = Workflow::ALL
        .into_iter()
        .find(|workflow| workflow.path() == path)
        && let Some(workflow) = workflow.template(&config)
    {
        print!("{workflow}");
        return Ok(());
    }
    let pin = Pin::load(root)?;
    if config.version == 2 {
        print!(
            "{}",
            akros_init::recipe_template(&config.recipes, config.delivery, path, &pin)?
        );
        return Ok(());
    }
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
