use crate::{Check, Rule, tasks::versions};
use akros_config::read_toml;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::Path;
use toml::Value;

const LOCK: &str = "mise.lock";
const PROJECT: &str = "mise-pypi-tool-environment";

pub(super) fn check(check: &mut Check<'_>, paths: &BTreeSet<String>) -> BTreeSet<String> {
    let root = check.root;
    let read_config = |path: &str| {
        (paths.contains(path) && regular_file(root, path))
            .then(|| read_toml(root, path).ok())
            .flatten()
    };
    let mise = read_config("mise.toml");
    let lock = read_config(LOCK);
    let mut claimed = BTreeSet::new();
    let mut verified = BTreeSet::new();
    let tools = lock.as_ref().and_then(|lock| lock.get("tools"));
    for (tool, rows) in tools.and_then(Value::as_table).into_iter().flatten() {
        let Some((backend @ ("pipx" | "pypi"), package)) = tool.split_once(':') else {
            continue;
        };
        let Some(rows) = rows.as_array() else {
            continue;
        };
        for row in rows.iter().filter(|row| row.get("uv").is_some()) {
            let version = row.get("version").and_then(Value::as_str).unwrap_or("");
            let directory = format!(".mise/locks/{backend}-{package}/{version}");
            let lockfile = format!("{directory}/uv.lock");
            let uv = &row["uv"];
            if component(package) && component(version) {
                claimed.insert(lockfile.clone());
            }
            let pins = mise
                .as_ref()
                .and_then(|mise| mise.get("tools"))
                .and_then(|tools| tools.get(tool))
                .map_or_else(Vec::new, versions);
            let matching_rows = rows
                .iter()
                .filter(|row| row.get("version").and_then(Value::as_str) == Some(version))
                .count();
            let problem = if matching_rows != 1
                || row.get("backend").and_then(Value::as_str) != Some(tool)
                || !component(package)
                || !version.starts_with(|ch: char| ch.is_ascii_digit())
                || !component(version)
                || pins.iter().filter(|&&pin| pin == version).count() != 1
                || uv.get("path").and_then(Value::as_str) != Some(&directory)
            {
                "expected one matching exact tool pin and its default uv sidecar path"
            } else if let Err(problem) = verify(root, paths, &directory, package, version, uv) {
                problem
            } else {
                verified.insert(lockfile);
                continue;
            };
            check.report_required(Rule::DependabotPaths, LOCK, 1, format!("{tool}: {problem}"));
        }
    }

    for path in paths {
        if let Some(directory) = path.strip_suffix("/uv.lock")
            && let Some(tool_directory) = directory.strip_prefix(".mise/locks/")
            && (tool_directory.starts_with("pipx-") || tool_directory.starts_with("pypi-"))
            && !claimed.contains(path)
            && read_config(&format!("{directory}/pyproject.toml"))
                .is_some_and(|manifest| project_name(&manifest) == Some(PROJECT))
        {
            check.report_required(
                Rule::DependabotPaths,
                LOCK,
                1,
                format!("Generated sidecar {path} has no matching Mise lock entry"),
            );
        }
    }
    verified
}

fn verify(
    root: &Path,
    paths: &BTreeSet<String>,
    directory: &str,
    package: &str,
    version: &str,
    uv: &Value,
) -> Result<(), &'static str> {
    let lock = format!("{directory}/uv.lock");
    let manifest = format!("{directory}/pyproject.toml");
    if [&lock, &manifest]
        .iter()
        .any(|path| !paths.contains(*path) || !regular_file(root, path))
    {
        return Err("expected a repository-owned uv.lock and pyproject.toml without symlinks");
    }
    let doc = read_toml(root, &manifest).map_err(|_| "cannot read the generated pyproject.toml")?;
    let dependency = format!("{package}=={version}");
    let project = doc.get("project").and_then(Value::as_table);
    if project_name(&doc) != Some(PROJECT) || project.is_none_or(|project| {
        project.get("version").and_then(Value::as_str) != Some("0.0.0")
            || project.get("requires-python").and_then(Value::as_str) != Some(">=3.8")
            || !matches!(project.get("dependencies").and_then(Value::as_array).map(Vec::as_slice),
                    Some([value]) if value.as_str() == Some(&dependency))
    }) {
        return Err("generated pyproject.toml does not match the pinned tool");
    }

    let mut hasher = Sha256::new();
    let mut file = File::open(root.join(lock)).map_err(|_| "cannot read the generated uv.lock")?;
    std::io::copy(&mut file, &mut hasher).map_err(|_| "cannot read the generated uv.lock")?;
    if uv.get("digest").and_then(Value::as_str) != Some(&format!("sha256:{:x}", hasher.finalize()))
    {
        return Err("uv.lock SHA-256 does not match its Mise lock entry");
    }
    Ok(())
}

fn project_name(doc: &Value) -> Option<&str> {
    doc.get("project")?.get("name")?.as_str()
}

fn component(value: &str) -> bool {
    value.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'.' | b'-' | b'_' | b'+' | b'!'))
}

fn regular_file(root: &Path, path: &str) -> bool {
    let mut location = root.to_owned();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if matches!(part, "" | "." | "..") || part.contains(['\\', ':']) {
            return false;
        }
        location.push(part);
        if !fs::symlink_metadata(&location).is_ok_and(|metadata| {
            if parts.peek().is_some() {
                metadata.is_dir()
            } else {
                metadata.is_file()
            }
        }) {
            return false;
        }
    }
    true
}
