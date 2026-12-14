mod cargo;

use super::{Ecosystem, Observation, Report, Requirement, Source, mise_version};
use crate::fleet::graph::manifests::read;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

pub(super) fn collect(checkout: &Path, key: &str, report: &mut Report) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    let mut cargo = BTreeMap::new();
    let paths = match paths(checkout) {
        Ok(paths) => paths,
        Err(code) => {
            report.diagnostic(key, None, None, code);
            return files;
        }
    };
    for path in paths {
        if path.chars().any(char::is_control) || !akros_config::is_relative_path(&path) {
            report.diagnostic(key, None, None, "invalid_manifest_path");
            continue;
        }
        let contents = match read(checkout, &path) {
            Ok(Some(contents)) => contents,
            Ok(None) => continue,
            Err(_) => {
                report.diagnostic(key, Some(&path), None, "unreadable_manifest");
                continue;
            }
        };
        files.insert(
            path.clone(),
            format!("{:x}", Sha256::digest(contents.as_bytes())),
        );
        if path.rsplit('/').next() == Some("package.json") {
            match serde_json::from_str::<serde_json::Map<String, Value>>(&contents) {
                Ok(document) => package_json(key, &path, &document, report),
                Err(_) => report.diagnostic(key, Some(&path), None, "invalid_package_json"),
            }
            continue;
        }
        match toml::from_str::<toml::Table>(&contents) {
            Ok(document) if path.rsplit('/').next() == Some("Cargo.toml") => {
                cargo.insert(path, document);
            }
            Ok(document) => mise(key, &path, &document, report),
            Err(_) => report.diagnostic(key, Some(&path), None, "invalid_toml"),
        }
    }
    cargo::scan(key, &cargo, report);
    files
}

fn paths(checkout: &Path) -> Result<BTreeSet<String>, &'static str> {
    let result = Command::new("git")
        .current_dir(checkout)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            ":(glob)**/Cargo.toml",
            ":(glob)**/package.json",
            ":(glob)**/mise.toml",
            ":(glob)**/.mise.toml",
            ":(glob)**/.mise/config.toml",
            ":(glob)**/.config/mise/config.toml",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .output()
        .map_err(|_| "manifest_discovery_failed")?;
    if !result.status.success() {
        return Err("manifest_discovery_failed");
    }
    let names = std::str::from_utf8(&result.stdout).map_err(|_| "invalid_manifest_path")?;
    Ok(names
        .split_terminator('\0')
        .filter(|path| {
            !path.split('/').any(|part| {
                matches!(
                    part,
                    ".gdam" | ".git" | "node_modules" | "target" | "vendor"
                )
            })
        })
        .map(str::to_owned)
        .collect())
}

fn package_json(
    key: &str,
    path: &str,
    document: &serde_json::Map<String, Value>,
    report: &mut Report,
) {
    for section in [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ] {
        let Some(table) = document.get(section) else {
            continue;
        };
        let Some(dependencies) = table.as_object() else {
            report.diagnostic(key, Some(path), Some(section), "invalid_dependency_table");
            continue;
        };
        for (name, requirement) in dependencies {
            let Some(text) = requirement.as_str().filter(|_| npm_name(name)) else {
                report.diagnostic(
                    key,
                    Some(path),
                    Some(section),
                    "invalid_dependency_declaration",
                );
                continue;
            };
            let (name_actual, requirement) = npm_requirement(name, text);
            report.record(
                Ecosystem::Npm,
                name_actual,
                Observation {
                    checkout: key.to_owned(),
                    source: source(path, section, name),
                    inherited_from: None,
                    requirement,
                },
            );
        }
    }
}

fn npm_requirement<'a>(name: &'a str, text: &'a str) -> (&'a str, Requirement) {
    if let Some(alias) = text.strip_prefix("npm:") {
        let (package, requirement) = alias
            .rsplit_once('@')
            .filter(|(name, _)| !name.is_empty())
            .unwrap_or((alias, "latest"));
        if npm_name(package) {
            return (package, Requirement::registry(Ecosystem::Npm, requirement));
        }
        return (name, Requirement::redacted("unsupported_alias"));
    }
    let classification = if text.starts_with("workspace:") {
        "workspace_dependency"
    } else if ["file:", "link:", "portal:", "./", "../", "/"]
        .into_iter()
        .any(|prefix| text.starts_with(prefix))
    {
        "local_dependency"
    } else if [
        "git:",
        "git+",
        "github:",
        "gitlab:",
        "bitbucket:",
        "ssh:",
        "https:",
        "http:",
    ]
    .into_iter()
    .any(|prefix| text.starts_with(prefix))
        || text.contains('/')
    {
        "remote_dependency"
    } else {
        return (name, Requirement::registry(Ecosystem::Npm, text));
    };
    (name, Requirement::redacted(classification))
}

fn mise(key: &str, path: &str, document: &toml::Table, report: &mut Report) {
    let Some(tools) = document.get("tools") else {
        return;
    };
    let Some(tools) = tools.as_table() else {
        report.diagnostic(key, Some(path), Some("tools"), "invalid_tool_table");
        return;
    };
    for (name, value) in tools {
        if !tool_name(name) {
            report.diagnostic(key, Some(path), Some("tools"), "redacted_tool_identity");
            continue;
        }
        let values = value
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(value));
        let supported: Vec<_> = values.iter().filter_map(tool_selector).collect();
        let kind = if values.is_empty() || supported.len() != values.len() {
            "unsupported_tool_selector"
        } else if supported.iter().all(|value| mise_version(value).is_some()) {
            "exact_pins"
        } else {
            "tool_selectors"
        };
        report.record(
            Ecosystem::Mise,
            name,
            Observation {
                checkout: key.to_owned(),
                source: source(path, "tools", name),
                inherited_from: None,
                requirement: Requirement {
                    kind,
                    values: supported.into_iter().map(str::to_owned).collect(),
                    range: None,
                },
            },
        );
    }
}

fn tool_selector(value: &toml::Value) -> Option<&str> {
    let version = value
        .as_str()
        .or_else(|| value.get("version").and_then(toml::Value::as_str))?;
    if matches!(version, "latest" | "lts" | "stable" | "nightly" | "system")
        || mise_version(version).is_some()
    {
        return Some(version);
    }
    let numeric = version.strip_prefix('v').unwrap_or(version);
    let segments: Vec<_> = numeric.split('.').collect();
    (segments.len() <= 2 && segments.iter().all(|part| part.parse::<u64>().is_ok()))
        .then_some(version)
}

fn tool_name(name: &str) -> bool {
    match name.split_once(':') {
        Some((provider, package))
            if name_segment(provider)
                && !matches!(
                    provider,
                    "path" | "file" | "link" | "local" | "url" | "http" | "https" | "ssh" | "git"
                ) =>
        {
            let package = package.strip_prefix('@').unwrap_or(package);
            package.split('/').all(name_segment)
        }
        None => name_segment(name),
        _ => false,
    }
}

fn npm_name(name: &str) -> bool {
    if let Some(scoped) = name.strip_prefix('@') {
        scoped
            .split_once('/')
            .is_some_and(|(scope, package)| name_segment(scope) && name_segment(package))
    } else {
        name_segment(name)
    }
}

fn name_segment(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'~'))
}

fn source(path: &str, section: &str, name: &str) -> Source {
    Source {
        manifest: path.to_owned(),
        section: section.to_owned(),
        name: name.to_owned(),
    }
}
