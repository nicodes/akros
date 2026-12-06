use super::Result;
use regex::Regex;
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::io::{Read, Seek};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;

pub(super) fn run(arguments: &[OsString]) -> Result<()> {
    let separator = arguments.iter().position(|argument| argument == "--");
    let (flags, trailing) = arguments.split_at(separator.unwrap_or(arguments.len()));
    let mut pairs = flags.chunks_exact(2);
    let mut options = BTreeMap::new();
    for pair in &mut pairs {
        let name = pair[0].to_str().ok_or("Expected a UTF-8 test option")?;
        let value = pair[1]
            .to_str()
            .ok_or("Expected a UTF-8 test option value")?;
        if !matches!(
            name,
            "--project" | "--script" | "--sentinel" | "--assertions-regex" | "--timeout"
        ) || options.insert(name, value).is_some()
        {
            return Err(format!("Unexpected or repeated Godot test option {name}").into());
        }
    }
    if !pairs.remainder().is_empty() {
        return Err("Expected a value for the last Godot test option".into());
    }
    let project = Path::new(options.get("--project").copied().unwrap_or(".")).canonicalize()?;
    let script = Path::new(options.get("--script").ok_or("Expected --script")?).canonicalize()?;
    if !project.is_dir() || !script.is_file() || !script.starts_with(&project) {
        return Err("Expected a regular Godot test script inside the project directory".into());
    }
    let sentinel = options.get("--sentinel").ok_or("Expected --sentinel")?;
    if sentinel.is_empty() || sentinel.contains(['\n', '\r']) {
        return Err("Expected a single-line Godot test sentinel".into());
    }
    let assertions = options
        .get("--assertions-regex")
        .map(|value| assertion_regex(value))
        .transpose()?;
    let timeout: u64 = options.get("--timeout").copied().unwrap_or("30").parse()?;
    if !(1..=3600).contains(&timeout) {
        return Err("Godot test timeout must be between 1 and 3600 seconds".into());
    }

    let home = tempfile::tempdir()?;
    let binary = env::var_os("GODOT_BIN").unwrap_or_else(|| OsString::from("godot"));
    let mut command = Command::new(binary);
    command
        .arg("--headless")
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
    check_output(&output, sentinel, assertions.as_ref())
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

fn check_output(output: &str, sentinel: &str, assertions: Option<&Regex>) -> Result<()> {
    let ansi = Regex::new(r"\x1b\[[0-9;]*m")?;
    let diagnostics = Regex::new(r"(?:^|\s)(?:ERROR:|FAIL:)")?;
    let output = ansi.replace_all(output, "");
    if output.lines().any(|line| diagnostics.is_match(line)) {
        return Err("Godot test reported an engine error".into());
    }
    if output.lines().filter(|line| *line == sentinel).count() != 1 {
        return Err("Godot test must report its exact sentinel once".into());
    }
    if let Some(assertions) = assertions {
        let mut counts = output.lines().filter_map(|line| assertions.captures(line));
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
        assert!(check_output(valid, "TEST_FAILURES:0", Some(&count)).is_ok());
        for invalid in [
            "TEST_ASSERTIONS_REACHED:0\nTEST_FAILURES:0",
            "TEST_ASSERTIONS_REACHED:1\nTEST_ASSERTIONS_REACHED:2\nTEST_FAILURES:0",
            "TEST_ASSERTIONS_REACHED:1\nTEST_FAILURES:0\nTEST_FAILURES:0",
            "TEST_ASSERTIONS_REACHED:1\nTEST_FAILURES:0\n\x1b[31mSCRIPT ERROR: Parse Error\x1b[0m",
            "TEST_ASSERTIONS_REACHED:1\nTEST_FAILURES:2",
        ] {
            assert!(check_output(invalid, "TEST_FAILURES:0", Some(&count)).is_err());
        }
    }
}
