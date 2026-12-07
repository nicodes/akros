use super::Result;
use crate::publication::{options, required};
use regex::Regex;
use serde::Deserialize;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Seek};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;
const DEFERRED_ENTRY: &str = include_str!("deferred_test.gd");

pub(super) fn game_check(arguments: &[OsString]) -> Result<()> {
    let separator = arguments.iter().position(|argument| argument == "--");
    let (flags, trailing) = arguments.split_at(separator.unwrap_or(arguments.len()));
    let options = options(
        "akros godot test",
        flags,
        &[
            "--project",
            "--source",
            "--sentinel",
            "--forbidden-diagnostics",
            "--deferred-autoloads",
            "--timeout",
        ],
    )?;
    let project = Path::new(required(&options, "--project")?).canonicalize()?;
    let source = Path::new(required(&options, "--source")?).canonicalize()?;
    let relative = source
        .strip_prefix(&project)
        .map_err(|_| "Godot check source must stay inside its project directory")?;
    if !project.join("project.godot").is_file() || !source.is_file() {
        return Err("Expected a Godot project and a regular check source".into());
    }
    let timeout = options
        .get("--timeout")
        .map_or("180", String::as_str)
        .parse()?;
    if !(1..=3600).contains(&timeout) {
        return Err("Godot check timeout must be between 1 and 3600 seconds".into());
    }
    let sentinel = options.get("--sentinel").map(String::as_str);
    if sentinel.is_some_and(|value| !diagnostic_text(value)) {
        return Err("Godot check sentinel must be bounded and nonempty".into());
    }
    let forbidden: Vec<String> = options
        .get("--forbidden-diagnostics")
        .map(|value| {
            if value.len() > 32768 {
                return Err("Godot diagnostic policy exceeds its size limit".into());
            }
            Ok::<_, Box<dyn std::error::Error>>(serde_json::from_str(value)?)
        })
        .transpose()?
        .unwrap_or_default();
    if forbidden.len() > 64 || forbidden.iter().any(|value| !diagnostic_text(value)) {
        return Err("Godot check diagnostics must be bounded nonempty strings".into());
    }
    let deferred = options
        .get("--deferred-autoloads")
        .map_or(Ok(false), |value| value.parse())?;
    let script = match source.extension().and_then(|suffix| suffix.to_str()) {
        Some("gd") => true,
        Some("tscn" | "scn") => false,
        _ => return Err("Godot checks require a script or scene".into()),
    };
    let extra = trailing.get(1..).unwrap_or_default();
    let profile = tempfile::tempdir()?;
    let mut command =
        Command::new(env::var_os("GODOT_BIN").unwrap_or_else(|| OsString::from("godot")));
    command.arg("--headless").arg("--path").arg(&project);
    if deferred {
        if !script || !extra.is_empty() {
            return Err("Deferred Godot checks require a script and no arguments".into());
        }
        let script = profile.path().join("deferred_test.gd");
        fs::write(&script, DEFERRED_ENTRY)?;
        let resource = relative
            .to_str()
            .ok_or("Expected a UTF-8 Godot resource path")?;
        command
            .args(["--script"])
            .arg(script)
            .arg("--")
            .arg(format!("res://{}", resource.replace('\\', "/")));
    } else {
        command
            .args(script.then_some("--script"))
            .arg(&source)
            .args(extra);
    }
    command
        .env("XDG_DATA_HOME", profile.path().join("data"))
        .env("XDG_CONFIG_HOME", profile.path().join("config"))
        .env("XDG_CACHE_HOME", profile.path().join("cache"));
    #[cfg(windows)]
    command
        .env("APPDATA", profile.path().join("roaming"))
        .env("LOCALAPPDATA", profile.path().join("local"));
    let (status, output) = native_output(command, timeout)?;
    if !status.success() {
        return Err("Godot check exited unsuccessfully".into());
    }
    check_game_output(&output, sentinel, &forbidden)
}

fn diagnostic_text(value: &str) -> bool {
    !value.is_empty() && value.len() <= 1024 && !value.contains('\0')
}

fn check_game_output(output: &str, sentinel: Option<&str>, forbidden: &[String]) -> Result<()> {
    let ansi = Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]")?;
    let output = ansi.replace_all(output, "");
    let failed = Regex::new(r"(?m)SCRIPT ERROR:|^\s*(?:ERROR:|FAIL:)")?;
    let forbidden = forbidden
        .iter()
        .map(|pattern| Regex::new(pattern))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if failed.is_match(&output) || forbidden.iter().any(|pattern| pattern.is_match(&output)) {
        return Err("Godot check reported a forbidden diagnostic".into());
    }
    if sentinel.is_some_and(|value| !output.contains(value)) {
        return Err("Godot check did not report its sentinel".into());
    }
    Ok(())
}

pub(super) fn run(arguments: &[OsString]) -> Result<()> {
    let separator = arguments.iter().position(|argument| argument == "--");
    let (flags, trailing) = arguments.split_at(separator.unwrap_or(arguments.len()));
    let options = options(
        "akros godot suite",
        flags,
        &[
            "--project",
            "--script",
            "--sentinel",
            "--sentinel-regex",
            "--assertions-regex",
            "--timeout",
            "--editor",
            "--allow-error-policy",
            "--audio-driver",
        ],
    )?;
    let project = Path::new(options.get("--project").map_or(".", String::as_str)).canonicalize()?;
    let script = Path::new(required(&options, "--script")?).canonicalize()?;
    if !project.is_dir() || !script.is_file() || !script.starts_with(&project) {
        return Err("Expected a regular Godot test script inside the project directory".into());
    }
    let success = match (options.get("--sentinel"), options.get("--sentinel-regex")) {
        (Some(text), None) if !text.is_empty() && !text.contains(['\n', '\r']) => {
            Success::Exact(text)
        }
        (None, Some(pattern)) => Success::Count(assertion_regex(pattern)?),
        _ => return Err("Expected one literal or positively counted Godot sentinel".into()),
    };
    let assertions = options
        .get("--assertions-regex")
        .map(|value| assertion_regex(value))
        .transpose()?;
    let timeout: u64 = options
        .get("--timeout")
        .map_or("30", String::as_str)
        .parse()?;
    if !(1..=3600).contains(&timeout) {
        return Err("Godot test timeout must be between 1 and 3600 seconds".into());
    }

    let binary = env::var_os("GODOT_BIN").unwrap_or_else(|| OsString::from("godot"));
    let editor = options
        .get("--editor")
        .map_or(Ok(false), |value| value.parse())?;
    let allowed = options
        .get("--allow-error-policy")
        .map(|value| allowed_editor_errors(&binary, editor, value))
        .transpose()?
        .unwrap_or_default();
    let home = tempfile::tempdir()?;
    let mut command = Command::new(binary);
    if let Some(driver) = options.get("--audio-driver") {
        if driver.is_empty() || driver.len() > 64 || driver.chars().any(char::is_control) {
            return Err("Expected a single literal Godot audio driver".into());
        }
        command.args(["--audio-driver", driver]);
    }
    command
        .arg("--headless")
        .args(editor.then_some("--editor"))
        .arg("--path")
        .arg(&project)
        .arg("--script")
        .arg(&script)
        .args(trailing.get(1..).unwrap_or_default())
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("XDG_CACHE_HOME", home.path().join("cache"));
    #[cfg(windows)]
    command
        .env("USERPROFILE", home.path())
        .env("APPDATA", home.path().join("roaming"))
        .env("LOCALAPPDATA", home.path().join("local"));
    let (status, output) = native_output(command, timeout)?;
    if !status.success() {
        return Err("Godot test exited unsuccessfully".into());
    }
    check_output(&output, &success, assertions.as_ref(), &allowed)
}

pub(super) fn suite(arguments: &[OsString]) -> Result<()> {
    let flags = options(
        "akros godot shard",
        arguments,
        &["--project", "--directory", "--sentinel-prefix", "--timeout"],
    )?;
    let project = flags.get("--project").map_or(".", String::as_str);
    let directory = Path::new(required(&flags, "--directory")?).canonicalize()?;
    let prefix = required(&flags, "--sentinel-prefix")?;
    if prefix.is_empty()
        || prefix.contains(['\n', '\r'])
        || !directory.starts_with(Path::new(project).canonicalize()?)
    {
        return Err(
            "Godot suite requires a directory inside the project and an exact sentinel prefix"
                .into(),
        );
    }
    let mut scripts = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().ends_with("_test.gd") {
            if !entry.file_type()?.is_file() {
                return Err("Godot suite scripts must be regular files".into());
            }
            scripts.push(entry.path());
        }
    }
    if !(1..=256).contains(&scripts.len()) {
        return Err("Godot suite requires between 1 and 256 reached test scripts".into());
    }
    scripts.sort();
    for script in &scripts {
        let label = script
            .file_stem()
            .and_then(|value| value.to_str())
            .ok_or("Expected a UTF-8 Godot test name")?;
        run(&[
            "--project".into(),
            project.into(),
            "--script".into(),
            script.as_os_str().into(),
            "--sentinel".into(),
            format!("{prefix} {label}").into(),
            "--timeout".into(),
            flags.get("--timeout").map_or("30", String::as_str).into(),
        ])?;
    }
    println!("Godot assertions reached: {0}/{0}", scripts.len());
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditorErrorPolicy {
    version: String,
    lines: Vec<String>,
}

fn allowed_editor_errors(binary: &OsString, editor: bool, value: &str) -> Result<Vec<Regex>> {
    if !editor || value.len() > 8192 {
        return Err("Error allowances require one bounded editor test policy".into());
    }
    let policy: EditorErrorPolicy = serde_json::from_str(value)?;
    let reviewed = semver::Version::parse(&policy.version)?;
    if !reviewed.pre.is_empty()
        || !reviewed.build.is_empty()
        || !(1..=16).contains(&policy.lines.len())
    {
        return Err(
            "Editor allowances require a stable version and a finite diagnostic list".into(),
        );
    }
    let mut command = Command::new(binary);
    command.arg("--version");
    let (status, version) = native_output(command, 15)?;
    if !status.success() || !version.trim().starts_with(&format!("{reviewed}.stable.")) {
        return Err("Editor diagnostic policy requires the reviewed Godot version".into());
    }
    policy
        .lines
        .iter()
        .map(|line| {
            if !line.starts_with("^ERROR: ") || !line.ends_with('$') || line.contains(['\n', '\r'])
            {
                return Err("Editor allowances require anchored engine diagnostics".into());
            }
            Ok(Regex::new(&format!(r"\A(?:{line})\z"))?)
        })
        .collect()
}

pub(super) fn native_output(mut command: Command, timeout: u64) -> Result<(ExitStatus, String)> {
    let mut log = tempfile::tempfile()?;
    command
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn()?;
    let status = wait(&mut child, &log, Duration::from_secs(timeout));
    log.rewind()?;
    let mut bytes = Vec::new();
    log.take(MAX_LOG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_LOG_BYTES {
        return Err("Godot exceeded its output limit".into());
    }
    let output = String::from_utf8_lossy(&bytes).into_owned();
    print!("{output}");
    Ok((status?, output))
}

fn wait(child: &mut Child, log: &std::fs::File, timeout: Duration) -> Result<ExitStatus> {
    let started = Instant::now();
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(error) => break Err(error.into()),
        }
        match log.metadata() {
            Ok(metadata) if metadata.len() > MAX_LOG_BYTES => {
                break Err("Godot test exceeded its output limit".into());
            }
            Ok(_) => {}
            Err(error) => break Err(error.into()),
        }
        if started.elapsed() >= timeout {
            break Err("Godot test exceeded its deadline".into());
        }
        thread::sleep(Duration::from_millis(20));
    };
    #[cfg(unix)]
    let _ = rustix::process::kill_process_group(
        rustix::process::Pid::from_child(child),
        rustix::process::Signal::KILL,
    );
    let _ = child.kill();
    child.wait()?;
    result
}

fn assertion_regex(value: &str) -> Result<Regex> {
    if value.len() > 1024 || !value.starts_with('^') || !value.ends_with('$') {
        return Err("Godot assertion counter requires a bounded anchored expression".into());
    }
    let regex = Regex::new(&format!(r"\A(?:{value})\z"))?;
    if regex.captures_len() != 2 {
        return Err("Godot assertion counter requires one capture group".into());
    }
    Ok(regex)
}

enum Success<'a> {
    Exact(&'a str),
    Count(Regex),
}

fn check_output(
    output: &str,
    success: &Success<'_>,
    assertions: Option<&Regex>,
    allowed: &[Regex],
) -> Result<()> {
    let ansi = Regex::new(r"\x1b\[[0-9;]*m")?;
    let diagnostics = Regex::new(r"(?:^|\s)(?:ERROR:|FAIL:)")?;
    let output = ansi.replace_all(output, "");
    if output.lines().any(|line| {
        diagnostics.is_match(line) && !allowed.iter().any(|pattern| pattern.is_match(line))
    }) {
        return Err("Godot test reported an engine error".into());
    }
    match success {
        Success::Exact(sentinel) if output.lines().filter(|line| line == sentinel).count() != 1 => {
            return Err("Godot test must report its exact sentinel once".into());
        }
        Success::Count(pattern) => check_count(&output, pattern)?,
        _ => (),
    }
    if let Some(assertions) = assertions {
        check_count(&output, assertions)?;
    }
    Ok(())
}

fn check_count(output: &str, pattern: &Regex) -> Result<()> {
    let mut counts = output.lines().filter_map(|line| pattern.captures(line));
    if counts
        .next()
        .and_then(|capture| capture.get(1).map(|value| value.as_str()))
        .is_none_or(|value| {
            !value.bytes().all(|byte| byte.is_ascii_digit())
                || value.bytes().all(|byte| byte == b'0')
        })
        || counts.next().is_some()
    {
        return Err("Godot test must report one positive assertion count".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r_stack_godot_native_test_requires_a_unique_success_and_positive_count() {
        let count = assertion_regex(r"^TEST_ASSERTIONS_REACHED:([0-9]+)$").unwrap();
        let valid = "\x1b[32mTEST_ASSERTIONS_REACHED:1\x1b[0m\r\nTEST_FAILURES:0\r\n";
        let success = Success::Exact("TEST_FAILURES:0");
        assert!(check_output(valid, &success, Some(&count), &[]).is_ok());
        for invalid in [
            "TEST_ASSERTIONS_REACHED:0\nTEST_FAILURES:0",
            "TEST_ASSERTIONS_REACHED:1\nTEST_ASSERTIONS_REACHED:2\nTEST_FAILURES:0",
            "TEST_ASSERTIONS_REACHED:1\nTEST_FAILURES:0\nTEST_FAILURES:0",
            "TEST_ASSERTIONS_REACHED:1\nTEST_FAILURES:0\n\x1b[31mSCRIPT ERROR: Parse Error\x1b[0m",
            "TEST_ASSERTIONS_REACHED:1\nTEST_FAILURES:2",
        ] {
            assert!(check_output(invalid, &success, Some(&count), &[]).is_err());
        }
    }
}
