use crate::{Check, Rule};
use globset::{GlobBuilder, GlobMatcher};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

pub(super) fn check(
    check: &mut Check<'_>,
    paths: &BTreeSet<String>,
    mise_locks: &BTreeSet<String>,
    updates: &[Value],
    config_path: &str,
) {
    let entries: Vec<_> = updates
        .iter()
        .filter_map(|entry| {
            let ecosystem = entry["package-ecosystem"].as_str()?;
            let patterns: Vec<_> = entry["directory"]
                .as_str()
                .into_iter()
                .chain(
                    entry["directories"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str),
                )
                .collect();
            let selectors: Vec<_> = patterns
                .into_iter()
                .filter_map(|pattern| {
                    if let Some(selector) = selector(pattern) {
                        if !pattern.contains(['*', '?', '[', '{'])
                            && !paths
                                .iter()
                                .any(|path| manifest(ecosystem, path, &selector))
                        {
                            check.report(
                                Rule::DependabotPaths,
                                config_path,
                                format!("{ecosystem} directory {pattern} has no manifest"),
                            );
                        }
                        Some(selector)
                    } else {
                        check.report(
                            Rule::DependabotPaths,
                            config_path,
                            format!("{ecosystem} directory {pattern} is invalid"),
                        );
                        None
                    }
                })
                .collect();
            Some((ecosystem, selectors))
        })
        .collect();

    for path in paths {
        let Some(ecosystem) = lockfile(basename(path)) else {
            continue;
        };
        let mise_owned = mise_locks.contains(path);
        let directory = parent(path);
        let owners = entries
            .iter()
            .filter(|(name, selectors)| {
                (name == &ecosystem || ecosystem == "npm" && matches!(*name, "pnpm" | "yarn"))
                    && selectors
                        .iter()
                        .any(|selector| selector.is_match(directory))
            })
            .count();
        if mise_owned && owners != 0 {
            check.report_required(
                Rule::DependabotPaths,
                path,
                1,
                format!(
                    "Mise owns this lockfile, but {owners} {ecosystem} update entries also cover it"
                ),
            );
        } else if !mise_owned
            && owners != 1
            && !check.config.check.allow.iter().any(|entry| {
                entry.rule == Rule::DependabotPaths && Path::new(path).starts_with(&entry.path)
            })
        {
            check.report(
                Rule::DependabotPaths,
                path,
                format!("Expected one {ecosystem} update entry for this lockfile, found {owners}"),
            );
        }
    }
}

fn selector(pattern: &str) -> Option<GlobMatcher> {
    let relative = pattern.strip_prefix('/')?.trim_end_matches('/');
    if relative.split('/').any(|part| matches!(part, "." | "..")) {
        return None;
    }
    GlobBuilder::new(relative)
        .literal_separator(true)
        .build()
        .ok()
        .map(|glob| glob.compile_matcher())
}

fn manifest(ecosystem: &str, path: &str, directory: &GlobMatcher) -> bool {
    if ecosystem == "github-actions" {
        return path
            .strip_prefix(".github/workflows/")
            .is_some_and(|file| !file.contains('/') && yaml(file) && directory.is_match(""))
            || matches!(basename(path), "action.yml" | "action.yaml")
                && directory.is_match(parent(path));
    }
    let file = basename(path);
    let matched = match ecosystem {
        "bun" | "npm" | "pnpm" | "yarn" => file == "package.json",
        "cargo" => file == "Cargo.toml",
        "composer" => file == "composer.json",
        "docker" => {
            file.starts_with("Dockerfile")
                || file.ends_with(".Dockerfile")
                || (file.starts_with("compose") || file.starts_with("docker-compose")) && yaml(file)
        }
        "gomod" => file == "go.mod",
        "gradle" => file == "build.gradle" || file == "build.gradle.kts",
        "maven" => file == "pom.xml",
        "nuget" => file.ends_with("proj") || file == "packages.config",
        "pip" => {
            matches!(
                file,
                "pyproject.toml" | "setup.py" | "setup.cfg" | "Pipfile"
            ) || file.starts_with("requirements") && file.ends_with(".txt")
        }
        "pub" => file == "pubspec.yaml",
        "bundler" => file == "Gemfile",
        "terraform" => file.ends_with(".tf"),
        "uv" => file == "pyproject.toml",
        "swift" => file == "Package.swift",
        _ => true,
    };
    matched && directory.is_match(parent(path))
}

fn lockfile(file: &str) -> Option<&'static str> {
    Some(match file {
        "Cargo.lock" => "cargo",
        "package-lock.json" | "npm-shrinkwrap.json" | "pnpm-lock.yaml" | "yarn.lock" => "npm",
        "bun.lock" | "bun.lockb" => "bun",
        "composer.lock" => "composer",
        "go.sum" => "gomod",
        "Gemfile.lock" => "bundler",
        "gradle.lockfile" => "gradle",
        "packages.lock.json" => "nuget",
        "Pipfile.lock" | "poetry.lock" => "pip",
        "pubspec.lock" => "pub",
        ".terraform.lock.hcl" => "terraform",
        "uv.lock" => "uv",
        "Package.resolved" => "swift",
        _ => return None,
    })
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

fn yaml(name: &str) -> bool {
    name.ends_with(".yml") || name.ends_with(".yaml")
}
