use crate::{Check, Rule};
use akros_config::read_yaml;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Output, Stdio};

const DEPENDABOT: &str = ".github/dependabot.yml";
const AKROS_PATTERN: &str = "nicodes/akros*";
const RETIRED_REFERENCES: &[&str] = &[
    concat!("nicodes", "/tools"),
    concat!("nicodes", "/cookbook"),
    concat!("nicodes", "/komizo-actions"),
    "cookbook_ref",
    "tools_ref",
    "COOKBOOK_ROOT",
    "TOOLS_ROOT",
];

pub(super) fn git_files(root: &Path, options: &[&str]) -> std::io::Result<Output> {
    Command::new("git")
        .args(["-c", "core.fsmonitor=false", "ls-files"])
        .args(options)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stderr(Stdio::null())
        .current_dir(root)
        .output()
}

pub(super) fn paths(root: &Path) -> Result<BTreeSet<String>, Box<dyn std::error::Error>> {
    let output = git_files(root, &["-z", "--cached", "--others", "--exclude-standard"])?;
    if !output.status.success() {
        return Err("cannot inventory the repository with git ls-files".into());
    }
    Ok(String::from_utf8(output.stdout)?
        .split('\0')
        .filter(|path| !path.is_empty() && root.join(path).exists())
        .map(str::to_owned)
        .collect())
}

pub(super) fn check(check: &mut Check<'_>, paths: &BTreeSet<String>) {
    let mise_locks = crate::mise_pypi::check(check, paths);
    check_dependabot(check, paths, &mise_locks);
    for path in paths {
        if dockerfile(path) {
            check_dockerfile(check, path);
        } else if compose_file(path) {
            check_compose(check, path);
        }
        check_legacy_references(check, path);
    }
}

fn check_dependabot(
    check: &mut Check<'_>,
    paths: &BTreeSet<String>,
    mise_locks: &BTreeSet<String>,
) {
    let dependabot = match read_yaml(check.root, DEPENDABOT) {
        Ok(dependabot) => dependabot,
        Err(error) => {
            check.report(Rule::Dependabot, DEPENDABOT, error.to_string());
            return;
        }
    };
    if dependabot.get("version").and_then(Value::as_u64) != Some(2) {
        check.report(
            Rule::Dependabot,
            DEPENDABOT,
            "Use Dependabot configuration version 2",
        );
    }
    let Some(updates) = dependabot.get("updates").and_then(Value::as_array) else {
        check.report(
            Rule::Dependabot,
            DEPENDABOT,
            "Declare Dependabot updates for the app",
        );
        return;
    };
    crate::dependency_paths::check(check, paths, mise_locks, updates, DEPENDABOT);
    let ecosystem = |name| {
        updates.iter().filter(move |entry| {
            entry.get("package-ecosystem").and_then(Value::as_str) == Some(name)
        })
    };
    let action_updates = ecosystem("github-actions").any(|entry| {
        includes(entry.get("directories"), "/")
            && includes(entry.get("directories"), "/.akros")
            && entry.pointer("/schedule/interval").and_then(Value::as_str) == Some("daily")
            && includes(entry.pointer("/cooldown/exclude"), AKROS_PATTERN)
            && entry
                .get("groups")
                .and_then(Value::as_object)
                .is_some_and(|groups| {
                    groups.values().any(|group| {
                        group
                            .get("patterns")
                            .and_then(Value::as_array)
                            .is_some_and(|patterns| {
                                patterns.len() == 1 && patterns[0].as_str() == Some(AKROS_PATTERN)
                            })
                    })
                })
    });
    if !action_updates {
        check.report(Rule::Dependabot, DEPENDABOT, "Configure daily GitHub Actions updates for / and /.akros, with a separate Akros group and cooldown exclusion");
    }
    for (name, required) in [
        (
            "cargo",
            paths.iter().any(|path| basename(path) == "Cargo.lock"),
        ),
        (
            "npm",
            paths
                .iter()
                .any(|path| basename(path) == "package-lock.json"),
        ),
        ("bun", paths.iter().any(|path| basename(path) == "bun.lock")),
        ("docker", paths.iter().any(|path| dockerfile(path))),
    ] {
        if required && ecosystem(name).next().is_none() {
            check.report(
                Rule::Dependabot,
                DEPENDABOT,
                format!("Add updates for the {name} ecosystem"),
            );
        }
    }
}

fn includes(value: Option<&Value>, expected: &str) -> bool {
    value
        .and_then(Value::as_array)
        .is_some_and(|values| values.iter().any(|value| value.as_str() == Some(expected)))
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn dockerfile(path: &str) -> bool {
    let name = basename(path);
    name.starts_with("Dockerfile") || name.ends_with(".Dockerfile")
}

fn compose_file(path: &str) -> bool {
    let name = basename(path);
    (name.starts_with("compose") || name.starts_with("docker-compose"))
        && (name.ends_with(".yaml") || name.ends_with(".yml"))
}

fn check_dockerfile(check: &mut Check<'_>, path: &str) {
    let Ok(source) = std::fs::read_to_string(check.root.join(path)) else {
        check.report(
            Rule::Images,
            path,
            "Read the Dockerfile to verify its base images",
        );
        return;
    };
    let mut stages = BTreeSet::new();
    for (line, content) in source.lines().enumerate() {
        let mut words = content.split_ascii_whitespace();
        if words
            .next()
            .is_none_or(|word| !word.eq_ignore_ascii_case("FROM"))
        {
            continue;
        }
        let Some(image) = words.find(|word| !word.starts_with("--")) else {
            check.report_at(Rule::Images, path, line + 1, "Specify a FROM image");
            continue;
        };
        if image != "scratch"
            && !stages.contains(image.to_ascii_lowercase().as_str())
            && !official_digest(image)
        {
            check.report_at(
                Rule::Images,
                path,
                line + 1,
                format!("Use an official upstream image pinned by digest for {image}"),
            );
        }
        if words
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("AS"))
            && let Some(alias) = words.next()
        {
            stages.insert(alias.to_ascii_lowercase());
        }
    }
}

fn check_compose(check: &mut Check<'_>, path: &str) {
    let document = match read_yaml(check.root, path) {
        Ok(document) => document,
        Err(error) => {
            check.report(Rule::Images, path, error.to_string());
            return;
        }
    };
    if let Some(services) = document.get("services").and_then(Value::as_object) {
        for (name, service) in services {
            if let Some(image) = service.get("image")
                && image.as_str().is_none_or(|image| !official_digest(image))
            {
                check.report(
                    Rule::Images,
                    path,
                    format!("Pin {name}'s official upstream image by digest"),
                );
            }
        }
    }
}

fn official_digest(image: &str) -> bool {
    let Some((reference, digest)) = image.rsplit_once("@sha256:") else {
        return false;
    };
    let reference = ["docker.io/library/", "index.docker.io/library/", "library/"]
        .iter()
        .find_map(|prefix| reference.strip_prefix(prefix))
        .unwrap_or(reference);
    let name = reference
        .split_once(':')
        .map_or(reference, |(name, _)| name);
    !name.is_empty()
        && !reference.contains('/')
        && name
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_'))
        && digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9'))
}

fn check_legacy_references(check: &mut Check<'_>, path: &str) {
    let full_path = check.root.join(path);
    let Ok(metadata) = full_path.symlink_metadata() else {
        return;
    };
    if !metadata.is_file() {
        return;
    }
    let Ok(file) = File::open(full_path) else {
        check.report(
            Rule::Zero,
            path,
            "Read the file to check for obsolete dependencies",
        );
        return;
    };
    let mut input = BufReader::new(file);
    match input.fill_buf() {
        Ok(bytes) if bytes.contains(&0) => return,
        Err(error) => {
            check.report(
                Rule::Zero,
                path,
                format!("Read the file to check for obsolete dependencies ({error})"),
            );
            return;
        }
        _ => {}
    }
    let mut content = Vec::new();
    while let Ok(size) = input.read_until(b'\n', &mut content) {
        if size == 0 {
            break;
        }
        if let Some(reference) = RETIRED_REFERENCES.iter().find(|reference| {
            content
                .windows(reference.len())
                .any(|bytes| bytes == reference.as_bytes())
        }) {
            check.report(
                Rule::Zero,
                path,
                format!("Remove the obsolete reference {reference}"),
            );
            break;
        }
        content.clear();
    }
}
