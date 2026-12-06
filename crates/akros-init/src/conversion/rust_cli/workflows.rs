use super::{Pin, Result, Stack, boolean, read_yaml, section, supported, text, timeout};
use std::collections::BTreeSet;
use std::path::Path;
use toml::{Table, Value};

const CI: &str = include_str!("../../../../../templates/rust-cli/native/ci-job.yml");
const RELEASE: &str = include_str!("../../../../../templates/rust-cli/native/release.yml");
const SECURITY: &str = include_str!("../../../../../templates/rust-cli/native/security.yml");

pub(super) struct Pipeline {
    pub ci: String,
    pub release: String,
    pub security: String,
}

pub(super) fn render(
    root: &Path,
    manifest: &Table,
    pin: &Pin,
    binary: &str,
    prefix: &str,
) -> Result<Pipeline> {
    let package = section(manifest, "package")?;
    let targets = package
        .get("native_targets")
        .and_then(Value::as_array)
        .ok_or("Expected native release targets")?;
    let publication = section(manifest, "publication")?;
    let first_version = match text(publication, "initial")?.unwrap_or("first") {
        "first" => "FIRST_VERSION=0.0.1",
        "bump" => {
            "case \"$BUMP\" in patch) FIRST_VERSION=0.0.1 ;; minor) FIRST_VERSION=0.1.0 ;; major) FIRST_VERSION=1.0.0 ;; *) exit 1 ;; esac"
        }
        _ => return Err("Unsupported initial release policy".into()),
    };
    let validation_timeout = timeout(publication, "validation_timeout", 45)?;
    let acceptance_timeout = timeout(publication, "acceptance_timeout", 30)?;
    let version_file = match text(publication, "cargo_manifest")? {
        Some("Cargo.toml") => " --version-file Cargo.toml",
        None => "",
        _ => return Err("Expected Cargo.toml as the native release manifest".into()),
    };
    let baseline = match text(publication, "initial_version")? {
        Some(version)
            if version.split('.').count() == 3
                && version.split('.').all(|part| {
                    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                }) =>
        {
            format!(" --baseline {version}")
        }
        None => String::new(),
        _ => return Err("Expected an exact stable release baseline".into()),
    };
    let (metadata, metadata_argument) = if boolean(package, "release_metadata")? == Some(true) {
        (
            "\n          jq -nc --arg revision \"$GITHUB_SHA\" --arg version \"$TAG\" '{revision: $revision, version: $version}' > release.json",
            " --metadata release.json",
        )
    } else {
        ("", "")
    };
    let ci = section(manifest, "ci")?;
    supported(ci, &["single_job", "timeout_minutes"], "Rust CLI CI")?;
    let host_timeout = timeout(ci, "timeout_minutes", 45)?;
    let legacy_ci = read_yaml(root, ".github/workflows/build-and-test.yml")?;
    let previous = legacy_ci["jobs"]["build-test"]["strategy"]["matrix"]["include"]
        .as_array()
        .ok_or("Expected the native matrix in the generated build-and-test workflow")?;
    let mut ci_targets = String::new();
    let mut release_targets = String::new();
    let mut archive_names = BTreeSet::new();
    for value in targets {
        let value = value
            .as_table()
            .ok_or("Expected a native release target table")?;
        supported(
            value,
            &[
                "runner",
                "target",
                "timeout_minutes",
                "platform",
                "arch",
                "extension",
                "checks",
            ],
            "native release target",
        )?;
        let target = text(value, "target")?.ok_or("Missing native Rust target")?;
        let (runners, platform, architecture, extension) = match target {
            "x86_64-unknown-linux-musl" => (&["ubuntu-24.04"][..], "Linux", "x86_64", "tar.gz"),
            "aarch64-unknown-linux-musl" => (&["ubuntu-24.04-arm"][..], "Linux", "arm64", "tar.gz"),
            "x86_64-apple-darwin" => (&["macos-15-intel"][..], "Darwin", "x86_64", "tar.gz"),
            "aarch64-apple-darwin" => (&["macos-15", "macos-26"][..], "Darwin", "arm64", "tar.gz"),
            "x86_64-pc-windows-msvc" => (&["windows-2025"][..], "Windows", "x86_64", "zip"),
            "aarch64-pc-windows-msvc" => (&["windows-11-arm"][..], "Windows", "arm64", "zip"),
            _ => return Err(format!("Unsupported native release target {target}").into()),
        };
        let runner = text(value, "runner")?
            .filter(|runner| runners.contains(runner))
            .ok_or_else(|| format!("Expected a matching native runner for {target}"))?;
        if text(value, "arch")? != Some(architecture)
            || text(value, "platform")? != Some(platform)
            || text(value, "extension")? != Some(extension)
        {
            return Err(
                format!("Expected a matching runner and archive declaration for {target}").into(),
            );
        }
        let archive = format!("{binary}_{platform}_{architecture}.{extension}");
        let release_timeout = timeout(value, "timeout_minutes", validation_timeout)?;
        let ci_timeout = previous
            .iter()
            .find(|row| row["runner"] == runner && row["target"] == target)
            .and_then(|row| row["timeout_minutes"].as_i64())
            .filter(|budget| (1..=180).contains(budget))
            .ok_or_else(|| format!("Missing a validated CI time budget for {target}"))?;
        if !archive_names.insert(archive.clone()) {
            return Err("Native artifact names must be distinct".into());
        }
        ci_targets.push_str(&row(target, runner, platform, architecture, ci_timeout));
        release_targets.push_str(&row(
            target,
            runner,
            platform,
            architecture,
            release_timeout,
        ));
        release_targets.push_str(&format!("            extension: {extension}\n"));
    }
    if archive_names.is_empty() {
        return Err("At least one native archive must be declared".into());
    }
    let legacy_security = read_yaml(root, ".github/workflows/security.yml")?;
    let schedule = legacy_security["on"]["schedule"]
        .as_array()
        .ok_or("Expected the existing security schedule")?;
    let [schedule] = schedule.as_slice() else {
        return Err("Expected one existing security schedule".into());
    };
    let cron = schedule["cron"]
        .as_str()
        .filter(|cron| {
            cron.split_ascii_whitespace().count() == 5
                && cron
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b' ' | b'*' | b'-' | b'/' | b','))
        })
        .ok_or("Expected a literal security schedule")?;
    let mut ci = crate::template(Stack::RustCli, ".github/workflows/ci.yml", pin)?.replace(
        "timeout-minutes: 45",
        &format!("timeout-minutes: {host_timeout}"),
    );
    if legacy_ci["on"]["merge_group"].is_object() {
        ci = ci.replace(
            "  push:\n",
            "  merge_group:\n    types: [checks_requested]\n  push:\n",
        );
    }
    ci.push_str(&CI.replace("@MATRIX@", ci_targets.trim_end()));
    let release = RELEASE
        .replace("@MATRIX@", release_targets.trim_end())
        .replace("@FIRST_VERSION@", first_version)
        .replace("@ACCEPTANCE_TIMEOUT@", &acceptance_timeout.to_string())
        .replace("@VERSION_FILE@", version_file)
        .replace("@BASELINE@", &baseline)
        .replace("@METADATA@", metadata)
        .replace("@METADATA_ARGUMENT@", metadata_argument)
        .replace("@PREFIX@", prefix)
        .replace("@BINARY@", binary)
        .replace(
            "@ARCHIVE_NAMES@",
            &archive_names.into_iter().collect::<Vec<_>>().join(" "),
        );
    let security = SECURITY.replace("@CRON@", cron);
    Ok(Pipeline {
        ci,
        release,
        security,
    })
}

fn row(target: &str, runner: &str, platform: &str, architecture: &str, minutes: i64) -> String {
    format!(
        "          - target: {target}\n            runner: {runner}\n            platform: {platform}\n            arch: {architecture}\n            timeout_minutes: {minutes}\n"
    )
}
