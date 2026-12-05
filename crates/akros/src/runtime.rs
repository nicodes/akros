mod asset;

use akros_config::Pin;
use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const BUILD_SHA: &str = match option_env!("AKROS_BUILD_SHA") {
    Some(value) => value,
    None => "",
};

pub(super) fn print_version() {
    let version = option_env!("AKROS_RELEASE_TAG").unwrap_or(env!("CARGO_PKG_VERSION"));
    if BUILD_SHA.is_empty() {
        println!("akros {version}");
    } else {
        println!("akros {version} ({BUILD_SHA})");
    }
}

pub(super) fn dispatch(arguments: &[OsString]) -> Option<ExitCode> {
    if matches!(arguments, [flag] if flag == "--self-version") {
        print_version();
        return Some(ExitCode::SUCCESS);
    }
    let fetch = matches!(arguments, [flag] if flag == "--fetch");
    let which = matches!(arguments, [flag] if flag == "--which");
    let current = match env::current_dir() {
        Ok(current) => current,
        Err(error) => return failure(78, error),
    };
    let Some(root) = akros_check::find_root(&current) else {
        return if fetch || which {
            failure(78, "No akros.toml found in this directory or its parents")
        } else {
            None
        };
    };
    let pin = match read_pin(root) {
        Ok(pin) => pin,
        Err(error) => return failure(78, error),
    };
    if BUILD_SHA == pin.sha() {
        if which {
            let path = match env::current_exe() {
                Ok(path) => path,
                Err(error) => return failure(69, error),
            };
            println!("{} {}", pin.tag().as_str(), path.display());
        }
        return (which || fetch).then_some(ExitCode::SUCCESS);
    }
    if env::var_os("AKROS_DELEGATED").is_some_and(|value| value == "1") {
        return failure(
            78,
            "The delegated Akros binary does not match the repository pin",
        );
    }
    let cache = match cache_dir() {
        Ok(cache) => cache,
        Err(error) => return failure(69, error),
    };
    let expected = cache.join("bin").join(pin.sha()).join(asset::BINARY_NAME);
    if which {
        println!("{} {}", pin.tag().as_str(), expected.display());
        return Some(ExitCode::SUCCESS);
    }
    if !asset::cached(&cache, &pin) {
        let permitted =
            fetch || env::var_os("AKROS_ALLOW_DOWNLOAD").is_some_and(|value| value == "1");
        if !permitted {
            return failure(
                69,
                format!(
                    "Akros {} ({}) is unavailable; run mise run setup",
                    pin.tag().as_str(),
                    pin.sha()
                ),
            );
        }
        if let Err(error) = asset::install(&cache, &pin) {
            return failure(77, error);
        }
    }
    if fetch {
        return Some(ExitCode::SUCCESS);
    }
    let mut command = Command::new(expected);
    command
        .args(arguments)
        .env("AKROS_APP_ROOT", root)
        .env("AKROS_PIN_SHA", pin.sha())
        .env("AKROS_PIN_TAG", pin.tag().as_str())
        .env("AKROS_DELEGATED", "1");
    delegate(command)
}

fn read_pin(root: &Path) -> Result<Pin, akros_config::Error> {
    let pin = Pin::load(root)?;
    if env::var_os("CI").is_none()
        && env::var_os("AKROS_DEV").is_some_and(|value| value == "1")
        && let Ok(override_sha) = env::var("AKROS_PIN_SHA")
        && override_sha != pin.sha()
    {
        eprintln!("warning: using the Akros development pin override");
        return Pin::from_release(&override_sha, pin.tag().clone());
    }
    Ok(pin)
}

fn cache_dir() -> Result<PathBuf, &'static str> {
    if let Some(path) = env::var_os("AKROS_CACHE").filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    if let Some(path) = env::var_os("XDG_CACHE_HOME").filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(path).join("akros"));
    }
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env::var_os(key)
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(path).join(".cache/akros"))
        .ok_or("Set AKROS_CACHE to a private cache directory")
}

fn failure(code: u8, message: impl std::fmt::Display) -> Option<ExitCode> {
    eprintln!("error: {message}");
    Some(ExitCode::from(code))
}

#[cfg(unix)]
fn delegate(mut command: Command) -> Option<ExitCode> {
    use std::os::unix::process::CommandExt;
    failure(69, command.exec())
}

#[cfg(not(unix))]
fn delegate(mut command: Command) -> Option<ExitCode> {
    match command.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(error) => failure(69, error),
    }
}
