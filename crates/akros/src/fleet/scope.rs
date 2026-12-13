use super::{Pins, read};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Inventory {
    version: u32,
    #[serde(default)]
    dependencies: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    identities: BTreeMap<String, akros_config::Project>,
    projects: Option<Vec<String>>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    profiles: BTreeMap<String, Pins>,
    #[serde(default)]
    assignments: BTreeMap<String, Vec<String>>,
}

pub(super) struct Selection {
    pub members: BTreeMap<String, Pins>,
    pub dependencies: BTreeMap<String, Vec<String>>,
    pub identities: BTreeMap<String, akros_config::Project>,
}

impl Inventory {
    pub fn load(path: Option<&Path>, root: &Path) -> Result<Selection, String> {
        let source = match path {
            Some(file) => read(file)?,
            None => "version = 1".to_owned(),
        };
        let policy: Self = toml::from_str(&source)
            .map_err(|e| format!("Invalid fleet inventory: {}", e.message()))?;
        if policy.version != 1 {
            return Err("Expected fleet inventory version 1".into());
        }
        let mut members = BTreeSet::new();
        let excluded = policy
            .exclude
            .into_iter()
            .map(|s| valid(&s).map(|_| s))
            .collect::<Result<BTreeSet<_>, _>>()?;
        if let Some(projects) = policy.projects {
            for key in projects {
                valid(&key)?;
                if omitted(&key, &excluded) {
                    return Err(format!("Explicit project {key} is excluded"));
                }
                if !members.insert(key.clone()) {
                    return Err(format!("Repeated project {key}"));
                }
            }
        } else {
            discover(root, ".", &excluded, &mut members)?;
        }
        if members.is_empty() {
            return Err("No enrolled checkouts selected".into());
        }
        let mut selected: BTreeMap<_, _> =
            members.into_iter().map(|key| (key, Pins::new())).collect();
        for (key, profiles) in policy.assignments {
            let pins = selected
                .get_mut(&key)
                .ok_or_else(|| format!("Assignment for unselected project {key}"))?;
            for name in profiles {
                let profile = policy
                    .profiles
                    .get(&name)
                    .ok_or_else(|| format!("Unknown profile {name}"))?;
                for (tool, version) in profile {
                    if matches!(
                        tool.as_str(),
                        "github:nicodes/akros" | "github:nicodes/komizo"
                    ) {
                        return Err("Use the release workflow to update provider identities".into());
                    }
                    if pins
                        .insert(tool.clone(), version.clone())
                        .is_some_and(|v| &v != version)
                    {
                        return Err(format!("Conflicting {tool} requirements for {key}"));
                    }
                }
            }
        }
        for (consumer, dependencies) in &policy.dependencies {
            for key in std::iter::once(consumer).chain(dependencies) {
                if !selected.contains_key(key) {
                    return Err(format!("Dependency references unselected checkout {key}"));
                }
            }
        }
        for (key, project) in &policy.identities {
            if !selected.contains_key(key) {
                return Err(format!("Identity for unselected checkout {key}"));
            }
            project.validate().map_err(|e| e.to_string())?;
        }
        Ok(Selection {
            members: selected,
            dependencies: policy.dependencies,
            identities: policy.identities,
        })
    }
}

fn valid(key: &str) -> Result<(), String> {
    if key == "." {
        return Ok(());
    }
    if key
        .split('/')
        .any(|s| s.is_empty() || matches!(s, "." | ".." | ".git"))
        || key.contains(['\\', ':'])
        || key.chars().any(char::is_control)
        || !Path::new(key)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(format!("Expected a relative project path: {key}"));
    }
    Ok(())
}

fn omitted(key: &str, excluded: &BTreeSet<String>) -> bool {
    excluded
        .iter()
        .any(|p| p == "." || Path::new(key).starts_with(p))
}

fn discover(
    dir: &Path,
    key: &str,
    excluded: &BTreeSet<String>,
    members: &mut BTreeSet<String>,
) -> Result<(), String> {
    if omitted(key, excluded) {
        return Ok(());
    }
    let exists = |name: &str| match dir.join(name).symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{key}/{name}: {e}")),
    };
    if exists(".git")? {
        if exists("akros.toml")? {
            valid(key)?;
            members.insert(key.to_owned());
        }
        return Ok(());
    }
    if key.split('/').count() > 64 {
        return Err(format!("Discovery depth exceeded at {key}"));
    }
    let fail = |e| format!("Cannot scan {key}: {e}");
    for entry in fs::read_dir(dir).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        if !entry.file_type().map_err(fail)?.is_dir() {
            continue;
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("Non-UTF8 directory beneath {key}"))?;
        if name.starts_with('.') || matches!(name.as_str(), "target" | "node_modules" | "vendor") {
            continue;
        }
        let child = if key == "." {
            name
        } else {
            format!("{key}/{name}")
        };
        discover(&entry.path(), &child, excluded, members)?;
    }
    Ok(())
}

pub(super) fn repository(root: &Path, key: &str) -> Result<PathBuf, String> {
    valid(key)?;
    let mut path = root.to_path_buf();
    if key != "." {
        for component in key.split('/') {
            path.push(component);
            if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                return Err("Expected an existing checkout without directory symlinks".into());
            }
        }
    }
    if !path
        .join(".git")
        .symlink_metadata()
        .is_ok_and(|m| m.is_dir() || m.is_file())
    {
        return Err("Expected a Git checkout".into());
    }
    Ok(path)
}

pub(super) fn checkout(root: &Path, key: &str) -> Result<PathBuf, String> {
    let path = repository(root, key)?;
    if !path
        .join("akros.toml")
        .symlink_metadata()
        .is_ok_and(|m| m.is_file())
    {
        return Err("Expected a regular akros.toml".into());
    }
    Ok(path)
}
