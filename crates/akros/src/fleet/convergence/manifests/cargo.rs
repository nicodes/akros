use super::{Ecosystem, Observation, Report, Requirement, source};
use std::collections::BTreeMap;
use toml::{Table, Value};

const DEPENDENCY_TABLES: &[&str] = &[
    "dependencies",
    "dev-dependencies",
    "build-dependencies",
    "dev_dependencies",
    "build_dependencies",
];

pub(super) fn scan(key: &str, documents: &BTreeMap<String, Table>, report: &mut Report) {
    for (path, document) in documents {
        let workspace = workspace_for(path, document, documents);
        let mut scan = Manifest {
            key,
            path,
            workspace,
            report,
        };
        scan.scope(document, "");
        if let Some(workspace) = document.get("workspace").and_then(Value::as_table) {
            scan.dependencies(workspace, "dependencies", "workspace.dependencies", false);
        }
        if let Some(targets) = document.get("target") {
            match targets.as_table() {
                Some(targets) => {
                    for (target, table) in targets {
                        if let Some(table) = table.as_table() {
                            let target = safe_target_label(target);
                            scan.scope(table, &format!("target.{target}."));
                        } else {
                            scan.diagnostic("target", "invalid_dependency_table");
                        }
                    }
                }
                None => scan.diagnostic("target", "invalid_dependency_table"),
            }
        }
    }
}

struct Manifest<'a, 'r> {
    key: &'a str,
    path: &'a str,
    workspace: Option<(&'a str, &'a Table)>,
    report: &'r mut Report,
}

impl Manifest<'_, '_> {
    fn scope(&mut self, document: &Table, prefix: &str) {
        for field in DEPENDENCY_TABLES {
            self.dependencies(document, field, &format!("{prefix}{field}"), true);
        }
    }

    fn dependencies(&mut self, document: &Table, field: &str, section: &str, can_inherit: bool) {
        let Some(table) = document.get(field) else {
            return;
        };
        let Some(dependencies) = table.as_table() else {
            self.diagnostic(section, "invalid_dependency_table");
            return;
        };
        for (name, requirement) in dependencies {
            if !crate_name(name) {
                self.diagnostic(section, "invalid_dependency_name");
                continue;
            }
            let origin = if let Some(inherit) = requirement.get("workspace") {
                if !can_inherit || inherit.as_bool() != Some(true) {
                    self.diagnostic(section, "invalid_workspace_inheritance");
                    continue;
                }
                let Some((workspace, specification)) = self
                    .workspace
                    .and_then(|(workspace, table)| Some((workspace, table.get(name)?)))
                else {
                    self.diagnostic(section, "unresolved_workspace_dependency");
                    continue;
                };
                if specification.get("workspace").is_some() {
                    self.diagnostic(section, "invalid_workspace_inheritance");
                    continue;
                }
                Some((workspace, specification))
            } else {
                None
            };
            let specification = origin.map_or(requirement, |(_, specification)| specification);
            let Some((package, requirement)) = cargo_requirement(name, specification) else {
                self.diagnostic(section, "invalid_dependency_declaration");
                continue;
            };
            self.report.record(
                Ecosystem::Cargo,
                package,
                Observation {
                    checkout: self.key.to_owned(),
                    source: source(self.path, section, name),
                    inherited_from: origin
                        .map(|(workspace, _)| source(workspace, "workspace.dependencies", name)),
                    requirement,
                },
            );
        }
    }

    fn diagnostic(&mut self, section: &str, code: &'static str) {
        self.report
            .diagnostic(self.key, Some(self.path), Some(section), code);
    }
}

fn workspace_for<'a>(
    path: &'a str,
    document: &'a Table,
    documents: &'a BTreeMap<String, Table>,
) -> Option<(&'a str, &'a Table)> {
    let workspace = if document.contains_key("workspace") {
        path
    } else if let Some(value) = document
        .get("package")
        .and_then(|package| package.get("workspace"))
    {
        let workspace = workspace_manifest(path, value.as_str()?)?;
        documents.get_key_value(&workspace)?.0
    } else {
        let mut ancestor = parent(path);
        loop {
            let parent = ancestor?;
            let manifest = if parent.is_empty() {
                "Cargo.toml".to_owned()
            } else {
                format!("{parent}/Cargo.toml")
            };
            if let Some((path, value)) = documents.get_key_value(&manifest)
                && value.contains_key("workspace")
            {
                break path;
            }
            ancestor = self::parent(parent);
        }
    };
    let dependencies = documents
        .get(workspace)?
        .get("workspace")?
        .get("dependencies")?
        .as_table()?;
    Some((workspace, dependencies))
}

fn parent(path: &str) -> Option<&str> {
    if path.is_empty() {
        None
    } else {
        Some(path.rsplit_once('/').map_or("", |(parent, _)| parent))
    }
}

fn workspace_manifest(path: &str, target: &str) -> Option<String> {
    if target.is_empty()
        || target.starts_with('/')
        || target.contains(['\\', ':'])
        || target.chars().any(char::is_control)
    {
        return None;
    }
    let mut parts: Vec<_> = parent(path)?
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    parts.push("Cargo.toml");
    Some(parts.join("/"))
}

fn cargo_requirement<'a>(
    name: &'a str,
    specification: &'a Value,
) -> Option<(&'a str, Requirement)> {
    if let Some(version) = specification.as_str() {
        return Some((name, Requirement::registry(Ecosystem::Cargo, version)));
    }
    let table = specification.as_table()?;
    let package = match table.get("package") {
        Some(value) => value.as_str().filter(|name| crate_name(name))?,
        None => name,
    };
    let requirement = if table.contains_key("path") {
        Requirement::redacted("local_dependency")
    } else if table.contains_key("git") {
        Requirement::redacted("git_dependency")
    } else if table.contains_key("registry") || table.contains_key("registry-index") {
        Requirement::redacted("alternate_registry")
    } else {
        Requirement::registry(Ecosystem::Cargo, table.get("version")?.as_str()?)
    };
    Some((package, requirement))
}

fn crate_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn safe_target_label(target: &str) -> &str {
    if target
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"_-.,=()\" ".contains(&byte))
    {
        target
    } else {
        "[redacted]"
    }
}
