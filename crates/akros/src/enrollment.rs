use akros_config::{Config, Pin, Stack};
use std::env;
use std::ffi::{OsStr, OsString};
use std::process::ExitCode;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn initialize(arguments: &[OsString]) -> Result<()> {
    if matches!(arguments, [flag] if flag == "--from-cookbook") {
        let plan = akros_init::inspect_conversion(&env::current_dir()?)?;
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }
    if let [flag, yes, rest @ ..] = arguments
        && flag == "--from-cookbook"
        && yes == "--yes"
    {
        let version = match rest {
            [] => None,
            [flag, tag] if flag == "--version" => {
                Some(tag.to_str().ok_or("Expected a UTF-8 release tag")?)
            }
            _ => return Err("usage: akros init --from-cookbook --yes [--version <tag>]".into()),
        };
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
    let mut stack = None;
    let mut version = None;
    let mut force = false;
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some("--stack") if stack.is_none() => {
                stack = Some(match arguments.next().and_then(|value| value.to_str()) {
                    Some("rust-cli") => Stack::RustCli,
                    _ => return Err("expected --stack rust-cli".into()),
                });
            }
            Some("--version") if version.is_none() => {
                version = Some(
                    arguments
                        .next()
                        .and_then(|value| value.to_str())
                        .ok_or("expected a version after --version")?,
                );
            }
            Some("--force") if !force => force = true,
            _ => {
                return Err(
                    "usage: akros init --stack rust-cli [--version <tag>] [--force]".into(),
                );
            }
        }
    }
    let stack = stack.ok_or("akros init requires --stack rust-cli")?;
    let root = env::current_dir()?;
    let pin = akros_init::resolve(version)?;
    for path in akros_init::initialize(&root, stack, &pin, force)? {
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
    print!("{}", akros_init::template(config.stack, path, &pin)?);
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
