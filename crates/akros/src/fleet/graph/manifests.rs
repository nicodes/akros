use super::{Evidence, Graph};
use crate::regular_file;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const MAX_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;

pub(super) fn collect<'a>(
    root: &Path,
    projects: &BTreeMap<&'a str, PathBuf>,
    graph: &mut Graph<'a>,
) -> Result<(), String> {
    let mut origins = BTreeMap::<String, BTreeSet<&str>>::new();
    for (&project, checkout) in projects {
        if let Some(identity) = origin(checkout).map_err(|error| format!("{project}: {error}"))? {
            origins.entry(identity).or_default().insert(project);
        }
    }

    for (&project, checkout) in projects {
        for path in paths(checkout).map_err(|error| format!("{project}: {error}"))? {
            let location = || format!("{project}/{path}");
            let Some(source) =
                read(checkout, &path).map_err(|error| format!("{}: {error}", location()))?
            else {
                continue;
            };
            let (kind, references) =
                references(&path, &source).map_err(|error| format!("{}: {error}", location()))?;
            for reference in references {
                let (dependency, value) = match reference {
                    Reference::Origin(identity, value) => match origins.get(&identity) {
                        Some(matches) if matches.len() == 1 => (matches.first().copied(), value),
                        Some(matches) => {
                            return Err(format!(
                                "{}: repository reference matches multiple selected checkouts: {}",
                                location(),
                                matches.iter().copied().collect::<Vec<_>>().join(", ")
                            ));
                        }
                        None => (None, value),
                    },
                    Reference::Local(local) => {
                        let dependency = local_project(root, checkout, &path, &local, projects);
                        // Relative paths are useful in evidence. An absolute path can expose
                        // private machine details unnecessarily, so show its selected checkout.
                        let value = if Path::new(&local).is_absolute() {
                            dependency.unwrap_or_default().to_owned()
                        } else {
                            local
                        };
                        (dependency, value)
                    }
                };
                if let Some(dependency) = dependency.filter(|dependency| *dependency != project) {
                    graph.add(
                        project,
                        dependency,
                        Evidence {
                            kind,
                            path: Some(path.clone()),
                            reference: value,
                        },
                    );
                }
            }
        }
    }
    Ok(())
}

fn git(checkout: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(checkout)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1");
    command
}

fn origin(checkout: &Path) -> Result<Option<String>, String> {
    let result = git(checkout)
        .args([
            "config",
            "--local",
            "--no-includes",
            "--get",
            "remote.origin.url",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    match result.status.code() {
        Some(0) => Ok(git_identity(
            std::str::from_utf8(&result.stdout)
                .map_err(|_| "Expected a UTF-8 origin URL")?
                .trim(),
        )),
        Some(1) if result.stderr.is_empty() => Ok(None),
        _ => Err("Could not read the checkout's local Git configuration".into()),
    }
}

fn git_identity(url: &str) -> Option<String> {
    let source = url.strip_prefix("git+").unwrap_or(url);
    let source = source.split(['#', '?']).next()?;
    let (authority, project) = if let Some((scheme, rest)) = source.split_once("://") {
        if !matches!(scheme, "https" | "http" | "git" | "ssh") {
            return None;
        }
        rest.split_once('/')?
    } else {
        // Git also accepts the SCP-style spelling, for example git@host:owner/repo.git.
        source.split_once(':')?
    };
    let host = authority.rsplit('@').next()?.to_ascii_lowercase();
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
    {
        return None;
    }
    let project = project.trim_end_matches('/');
    let project = project.strip_suffix(".git").unwrap_or(project);
    if project.split('/').any(|segment| !name_segment(segment)) {
        return None;
    }
    let project = if host == "github.com" {
        project.to_ascii_lowercase()
    } else {
        project.to_owned()
    };
    Some(format!("{host}/{project}"))
}

fn name_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !matches!(segment, "." | "..")
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn paths(checkout: &Path) -> Result<BTreeSet<String>, String> {
    let result = git(checkout)
        .args([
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
            ":(glob)**/gdam.toml",
            ":(glob)**/gdam.json",
            ":(glob)**/gdam.lock",
            ":(glob)**/gdam.link.toml",
            ":(glob)**/action.yml",
            ":(glob)**/action.yaml",
            ":(glob).github/workflows/*.yml",
            ":(glob).github/workflows/*.yaml",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    if !result.status.success() {
        return Err("Could not list dependency manifests".into());
    }
    let paths = std::str::from_utf8(&result.stdout).map_err(|_| "Expected UTF-8 manifest paths")?;
    Ok(paths
        .split_terminator('\0')
        .filter(|path| {
            !path
                .split('/')
                .any(|part| matches!(part, ".gdam" | "node_modules" | "target"))
        })
        .map(str::to_owned)
        .collect())
}

pub(in crate::fleet) fn read(checkout: &Path, path: &str) -> Result<Option<String>, String> {
    if !akros_config::is_relative_path(path) {
        return Err("Expected a repository-relative manifest path".into());
    }
    let mut directory = checkout.to_path_buf();
    for part in path
        .rsplit_once('/')
        .into_iter()
        .flat_map(|(parent, _)| parent.split('/'))
    {
        directory.push(part);
        match directory.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            _ => return Err("Expected a manifest path without directory symlinks".into()),
        }
    }
    let file = match regular_file::open(&checkout.join(path), MAX_MANIFEST_BYTES) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let mut text = String::new();
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    if text.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("Dependency manifest exceeds 8 MiB".into());
    }
    Ok(Some(text))
}

fn local_project<'a>(
    root: &Path,
    checkout: &Path,
    manifest: &str,
    local: &str,
    projects: &BTreeMap<&'a str, PathBuf>,
) -> Option<&'a str> {
    let mut absolute = PathBuf::new();
    let path = checkout.join(manifest).parent()?.join(local);
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                absolute.pop();
            }
            _ => absolute.push(component),
        }
    }
    if !absolute.starts_with(root) {
        return None;
    }
    projects
        .iter()
        .filter(|(_, checkout)| absolute.starts_with(checkout))
        .max_by_key(|(_, checkout)| checkout.components().count())
        .map(|(&project, _)| project)
}

enum Reference {
    Origin(String, String),
    Local(String),
}

fn git_reference(source: &str) -> Option<Reference> {
    let identity = git_identity(source)?;
    // Avoid reproducing URL userinfo and query parameters in the report.
    Some(Reference::Origin(identity.clone(), identity))
}

fn github_reference(name: &str, value: &str) -> Option<Reference> {
    let (owner, repository) = name.split_once('/')?;
    if !name_segment(owner) || !name_segment(repository) {
        return None;
    }
    Some(Reference::Origin(
        format!("github.com/{}", name.to_ascii_lowercase()),
        value.to_owned(),
    ))
}

fn references(path: &str, source: &str) -> Result<(&'static str, Vec<Reference>), String> {
    let file = path.rsplit('/').next().unwrap_or(path);
    let toml = || akros_config::parse_toml(path, source).map_err(|error| error.to_string());
    let json = || serde_json::from_str::<Value>(source).map_err(|error| error.to_string());
    let references = match file {
        "Cargo.toml" => ("cargo", cargo(&toml()?)),
        "package.json" => ("package", package(&json()?)),
        "mise.toml" | ".mise.toml" => ("mise", mise(&toml()?)),
        "gdam.toml" => ("godot_addon", godot_toml(&toml()?, false)),
        "gdam.link.toml" => ("godot_addon", godot_toml(&toml()?, true)),
        "gdam.json" => ("godot_addon", godot_json(&json()?, false)),
        "gdam.lock" => ("godot_lock", godot_json(&json()?, true)),
        _ => {
            let workflow =
                akros_config::parse_yaml(path, source).map_err(|error| error.to_string())?;
            ("github_action", actions(&workflow))
        }
    };
    Ok(references)
}

fn cargo(document: &toml::Value) -> Vec<Reference> {
    let mut tables = vec![document];
    tables.extend(document.get("workspace"));
    if let Some(targets) = document.get("target").and_then(toml::Value::as_table) {
        tables.extend(targets.values());
    }
    tables
        .into_iter()
        .flat_map(|table| {
            ["dependencies", "build-dependencies", "dev-dependencies"]
                .into_iter()
                .filter_map(|field| table.get(field).and_then(toml::Value::as_table))
                .flat_map(|dependencies| dependencies.values())
                .filter_map(|specification| {
                    if let Some(path) = specification.get("path").and_then(toml::Value::as_str) {
                        Some(Reference::Local(path.to_owned()))
                    } else {
                        git_reference(specification.get("git")?.as_str()?)
                    }
                })
        })
        .collect()
}

fn package(document: &Value) -> Vec<Reference> {
    [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ]
    .into_iter()
    .filter_map(|field| document[field].as_object())
    .flat_map(|dependencies| dependencies.values())
    .filter_map(Value::as_str)
    .filter_map(|version| {
        if let Some(local) = version
            .strip_prefix("file:")
            .or_else(|| version.strip_prefix("link:"))
        {
            Some(Reference::Local(local.to_owned()))
        } else if let Some(reference) = version.strip_prefix("github:") {
            github_reference(reference.split('#').next()?, version)
        } else if version.starts_with("git+")
            || version.starts_with("git://")
            || version.split('#').next()?.ends_with(".git")
        {
            git_reference(version)
        } else {
            github_reference(version.split('#').next()?, version)
        }
    })
    .collect()
}

fn mise(document: &toml::Value) -> Vec<Reference> {
    document
        .get("tools")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter_map(|(name, _)| github_reference(name.strip_prefix("github:")?, name))
        .collect()
}

fn godot_toml(document: &toml::Value, links: bool) -> Vec<Reference> {
    document
        .get("addons")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter_map(|(name, specification)| {
            if links {
                if specification.get("enabled").and_then(toml::Value::as_bool) != Some(true) {
                    return None;
                }
                return Some(Reference::Local(
                    specification.get("path")?.as_str()?.to_owned(),
                ));
            }
            let tag = specification.get("tag").and_then(toml::Value::as_str);
            godot_reference(name, tag)
        })
        .collect()
}

fn godot_json(document: &Value, lock: bool) -> Vec<Reference> {
    document[if lock { "requirements" } else { "addons" }]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, specification)| {
            let tag = if lock {
                specification.as_str()
            } else {
                specification["tag"].as_str()
            };
            godot_reference(name, tag)
        })
        .collect()
}

fn godot_reference(name: &str, tag: Option<&str>) -> Option<Reference> {
    let value = tag.map_or_else(|| name.to_owned(), |tag| format!("{name}@{tag}"));
    github_reference(name.strip_prefix('@').unwrap_or(name), &value)
}

fn actions(document: &Value) -> Vec<Reference> {
    fn steps(value: &Value) -> impl Iterator<Item = &Value> {
        value.as_array().into_iter().flatten()
    }

    let jobs = document["jobs"]
        .as_object()
        .into_iter()
        .flat_map(|jobs| jobs.values());
    let mut uses: Vec<_> = steps(&document["runs"]["steps"]).collect();
    for job in jobs {
        uses.push(job);
        uses.extend(steps(&job["steps"]));
    }
    uses.into_iter()
        .filter_map(|value| {
            let uses = value["uses"].as_str()?;
            let (location, pin) = uses.rsplit_once('@')?;
            let mut segments = location.split('/');
            let owner = segments.next()?;
            let project = segments.next()?;
            if pin.is_empty() {
                return None;
            }
            github_reference(&format!("{owner}/{project}"), uses)
        })
        .collect()
}
