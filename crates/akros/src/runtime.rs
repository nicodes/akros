mod asset;

use akros_config::{Pin, ReleaseTag};
use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

pub(super) const BUILD_SHA: &str = match option_env!("AKROS_BUILD_SHA") {
    Some(value) => value,
    None => "",
};

pub(super) const VERSION: &str = match option_env!("AKROS_RELEASE_TAG") {
    Some(value) => value,
    None => env!("CARGO_PKG_VERSION"),
};

pub(super) fn print_version() {
    println!("{}", identity());
}

fn identity() -> String {
    if BUILD_SHA.is_empty() {
        format!("akros {VERSION}")
    } else {
        format!("akros {VERSION} ({BUILD_SHA})")
    }
}

fn report_evaluator(authored: &Pin, selected: Option<&Pin>, evaluator: Option<&Path>) {
    let found = if selected == Some(authored) {
        evaluator.is_some()
    } else {
        BUILD_SHA == authored.sha()
            || cache_dir().is_ok_and(|cache| asset::cached(&cache, authored))
    };
    eprintln!("Installed launcher: {}", identity());
    eprintln!(
        "Repository pin: {} ({})",
        authored.tag().as_str(),
        authored.sha()
    );
    eprintln!(
        "Repository pin local availability: {}",
        if found { "available" } else { "unavailable" }
    );
    match (selected, evaluator) {
        (Some(pin), Some(path)) => eprintln!(
            "Evaluator for pinned commands: {} ({}) at {}",
            pin.tag().as_str(),
            pin.sha(),
            path.display()
        ),
        (None, Some(path)) => eprintln!(
            "Evaluator for pinned commands: local development launcher at {}",
            path.display()
        ),
        (_, None) => eprintln!("Evaluator for pinned commands: none (selected pin unavailable)"),
    }
}

pub(super) fn install_verified(
    cache: &Path,
    pin: &Pin,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    asset::install(cache, pin)?;
    Ok(cache.join("bin").join(pin.sha()).join(asset::BINARY_NAME))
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
        Err(error) => return failure(arguments, None, 78, error),
    };
    let Some(root) = akros_check::find_root(&current) else {
        return if fetch || which {
            failure(
                arguments,
                None,
                78,
                "No akros.toml found in this directory or its parents",
            )
        } else {
            None
        };
    };
    let authored = match Pin::load(root) {
        Ok(pin) => pin,
        Err(error) => return failure(arguments, None, 78, error),
    };
    let target = Some(&authored);
    let pin = match development_target(
        &authored,
        BUILD_SHA,
        env::var_os("CI").is_some(),
        env::var_os("AKROS_DEV").is_some_and(|value| value == "1"),
        env::var("AKROS_PIN_SHA").ok().as_deref(),
        env::var("AKROS_PIN_TAG").ok().as_deref(),
    ) {
        Ok(Some(pin)) => {
            if pin != authored {
                eprintln!("warning: using the Akros development release override");
            }
            pin
        }
        Ok(None) => {
            eprintln!("warning: using the locally built Akros override");
            if which {
                let path = match env::current_exe() {
                    Ok(path) => path,
                    Err(error) => return failure(arguments, target, 69, error),
                };
                println!("development {} {}", BUILD_SHA, path.display());
                report_evaluator(&authored, None, Some(&path));
            }
            return (which || fetch).then_some(ExitCode::SUCCESS);
        }
        Err(error) => return failure(arguments, target, 78, error),
    };
    if BUILD_SHA == pin.sha() {
        if which {
            let path = match env::current_exe() {
                Ok(path) => path,
                Err(error) => return failure(arguments, target, 69, error),
            };
            println!("{} {}", pin.tag().as_str(), path.display());
            report_evaluator(&authored, Some(&pin), Some(&path));
        }
        return (which || fetch).then_some(ExitCode::SUCCESS);
    }
    if env::var_os("AKROS_DELEGATED").is_some_and(|value| value == "1") {
        return failure(
            arguments,
            target,
            78,
            "The delegated Akros binary does not match the repository pin",
        );
    }
    let cache = match cache_dir() {
        Ok(cache) => cache,
        Err(error) => return failure(arguments, target, 69, error),
    };
    let expected = cache.join("bin").join(pin.sha()).join(asset::BINARY_NAME);
    if which {
        println!("{} {}", pin.tag().as_str(), expected.display());
        let evaluator = asset::cached(&cache, &pin).then_some(expected.as_path());
        report_evaluator(&authored, Some(&pin), evaluator);
        return Some(ExitCode::SUCCESS);
    }
    // Older delegates can treat the separator itself as another path to remove.
    if matches!(arguments, [command, paths @ ..] if command == "clean" && paths.iter().any(|path| path == "--"))
    {
        return failure(
            arguments,
            target,
            64,
            "Cannot safely delegate cleanup with --. Update the launcher and repository pin to the same release that supports this syntax before retrying.",
        );
    }
    if !asset::cached(&cache, &pin) {
        let permitted =
            fetch || env::var_os("AKROS_ALLOW_DOWNLOAD").is_some_and(|value| value == "1");
        if !permitted {
            return failure(
                arguments,
                target,
                69,
                format!(
                    "Akros {} ({}) is unavailable; run mise run setup",
                    pin.tag().as_str(),
                    pin.sha()
                ),
            );
        }
        if let Err(error) = asset::install(&cache, &pin) {
            return failure(
                arguments,
                target,
                if asset::download_failed(error.as_ref()) {
                    69
                } else {
                    77
                },
                error,
            );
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
    delegate(command, arguments, target)
}

fn development_target(
    authored: &Pin,
    build: &str,
    ci: bool,
    enabled: bool,
    sha: Option<&str>,
    tag: Option<&str>,
) -> Result<Option<Pin>, Box<dyn std::error::Error>> {
    let Some(sha) = sha.filter(|sha| !ci && enabled && *sha != authored.sha()) else {
        return Ok(Some(authored.clone()));
    };
    if build == sha {
        Pin::from_release(sha, authored.tag().clone())?;
        return Ok(None);
    }
    let tag = tag.ok_or(
        "Set AKROS_PIN_TAG to the matching release or use a local Akros build at the override SHA",
    )?;
    let pin = Pin::from_release(sha, ReleaseTag::parse(tag)?)?;
    Ok(Some(pin))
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

fn failure(
    arguments: &[OsString],
    target: Option<&Pin>,
    code: u8,
    message: impl std::fmt::Display,
) -> Option<ExitCode> {
    let separated = |format: &OsString, value: &OsString| format == "--format" && value == "json";
    let error = message.to_string();
    if crate::workflow::dispatch_failure(arguments, target, &error) {
        return Some(ExitCode::from(code));
    }
    match arguments {
        [command, format, value] if command == "check" && separated(format, value) => {
            println!(
                "{}",
                serde_json::json!({"version": 1, "ok": false, "error": error, "findings": []})
            );
        }
        [command, format] if command == "check" && format == "--format=json" => {
            println!(
                "{}",
                serde_json::json!({"version": 1, "ok": false, "error": error, "findings": []})
            );
        }
        [command, plan, format, value]
            if (command == "recipe" || command == "stack")
                && plan == "plan"
                && separated(format, value) =>
        {
            println!(
                "{}",
                serde_json::json!({"version": 1, "ok": false, "error": error})
            );
        }
        [command, rest @ ..]
            if matches!(command.to_str(), Some("setup" | "build" | "test" | "dev"))
                && (rest.iter().any(|v| v == "--format=json")
                    || rest.windows(2).any(|w| separated(&w[0], &w[1]))) =>
        {
            println!(
                "{}",
                serde_json::json!({"version":1,"ok":false,"error":error})
            );
        }
        _ => eprintln!("error: {error}"),
    }
    Some(ExitCode::from(code))
}

#[cfg(unix)]
fn delegate(
    mut command: Command,
    arguments: &[OsString],
    target: Option<&Pin>,
) -> Option<ExitCode> {
    use std::os::unix::process::CommandExt;
    failure(arguments, target, 69, command.exec())
}

#[cfg(not(unix))]
fn delegate(
    mut command: Command,
    arguments: &[OsString],
    target: Option<&Pin>,
) -> Option<ExitCode> {
    match command.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(error) => failure(arguments, target, 69, error),
    }
}

pub(super) fn stack_task(task: &str) -> Command {
    let mut command = Command::new("mise");
    // Each task starts a fresh dispatch through the installed launcher.
    command
        .args(["run", task])
        .env_remove("AKROS_DELEGATED")
        .env("AKROS_RUNNING_TESTS", "1");
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_tasks_reset_dispatch_but_keep_the_recursion_guard() {
        let command = stack_task("test:lint");
        assert!(
            command
                .get_envs()
                .any(|(name, value)| name == "AKROS_DELEGATED" && value.is_none())
        );
        assert!(
            command
                .get_envs()
                .any(|(name, value)| name == "AKROS_RUNNING_TESTS" && value == Some("1".as_ref()))
        );
    }

    #[test]
    fn a_development_override_uses_the_local_build_or_an_explicit_release() {
        let authored =
            Pin::from_release(&"1".repeat(40), ReleaseTag::parse("v0.0.1").unwrap()).unwrap();
        let developer_sha = "2".repeat(40);
        assert_eq!(
            development_target(
                &authored,
                &developer_sha,
                false,
                true,
                Some(&developer_sha),
                None
            )
            .unwrap(),
            None
        );
        assert!(
            development_target(&authored, "", false, true, Some(&developer_sha), None).is_err()
        );
        let release = development_target(
            &authored,
            "",
            false,
            true,
            Some(&developer_sha),
            Some("v0.0.2"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(release.tag().as_str(), "v0.0.2");
        assert_eq!(release.sha(), developer_sha);
        assert_eq!(
            development_target(
                &authored,
                &developer_sha,
                true,
                true,
                Some(&developer_sha),
                None
            )
            .unwrap(),
            Some(authored)
        );
    }
}
