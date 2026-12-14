use super::{Pins, revision, scope};
use akros_config::{CONFIG_PATH, Config, Rule, parse_yaml};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::Path;

const DIRECTORY: &str = ".github/workflows";
const CI: &str = ".github/workflows/ci.yml";
const LIMIT: u64 = 1024 * 1024;
const PHASE_NAMES: &[(&str, &str)] = &[
    ("mise run setup", "Setup"),
    ("mise run build", "Build"),
    ("mise run test", "Test"),
];

fn finding(code: &str, path: &str, message: impl ToString, action: &str) -> Value {
    json!({"code": code, "path": path, "message": message.to_string(), "next_action": action})
}

fn load_config(path: &Path) -> Result<Option<Config>, String> {
    match path.join(CONFIG_PATH).symlink_metadata() {
        Ok(metadata) if metadata.is_file() => Config::load(path)
            .map(Some)
            .map_err(|error| error.to_string()),
        Ok(_) => Err("Expected a regular akros.toml".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn files(path: &Path) -> Result<Vec<String>, String> {
    for directory in [".github", DIRECTORY] {
        match path.join(directory).symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(format!("Expected a real {directory} directory")),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("{directory}: {error}")),
        }
    }
    let directory = path.join(DIRECTORY);
    let fail = |error: std::io::Error| format!("{DIRECTORY}: {error}");
    let mut files = Vec::new();
    for entry in fs::read_dir(directory).map_err(fail)? {
        let name = entry
            .map_err(fail)?
            .file_name()
            .into_string()
            .map_err(|_| format!("Non-UTF8 filename in {DIRECTORY}"))?;
        if name.ends_with(".yml") || name.ends_with(".yaml") {
            files.push(format!("{DIRECTORY}/{name}"));
        }
    }
    files.sort();
    Ok(files)
}

fn read_workflow(root: &Path, path: &str) -> Result<String, std::io::Error> {
    let mut source = String::new();
    crate::regular_file::open(&root.join(path), LIMIT)?
        .take(LIMIT + 1)
        .read_to_string(&mut source)?;
    if source.len() as u64 > LIMIT {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "Workflow exceeds 1 MiB",
        ));
    }
    Ok(source)
}

fn triggers(value: &Value) -> BTreeSet<&str> {
    match value {
        Value::String(event) => BTreeSet::from([event.as_str()]),
        Value::Array(events) => events.iter().filter_map(Value::as_str).collect(),
        Value::Object(events) => events.keys().map(String::as_str).collect(),
        _ => BTreeSet::new(),
    }
}

fn runner_candidates<'a>(runner: &'a Value, matrix: &'a Value) -> BTreeSet<&'a str> {
    let Some(runner) = runner.as_str() else {
        return BTreeSet::new();
    };
    let Some(expression) = runner
        .strip_prefix("${{")
        .and_then(|s| s.strip_suffix("}}"))
    else {
        return BTreeSet::from([runner]);
    };
    let Some(axis) = expression.trim().strip_prefix("matrix.") else {
        return BTreeSet::new();
    };
    matrix[axis]
        .as_array()
        .into_iter()
        .flatten()
        .chain(
            matrix["include"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| row.get(axis)),
        )
        .filter_map(Value::as_str)
        .collect()
}

fn phase_name(step: &Value) -> Option<(&'static str, &'static str)> {
    let run = step["run"].as_str()?.trim();
    PHASE_NAMES
        .iter()
        .find(|&&(command, _)| command == run)
        .copied()
}

fn phases(job: &Value) -> Vec<Value> {
    job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, step)| {
            let (run, expected) = phase_name(step)?;
            Some(json!({
                "step": index + 1,
                "command": run,
                "name": step["name"],
                "expected_name": expected,
                "if": step["if"],
                "working_directory": step["working-directory"],
            }))
        })
        .collect()
}

fn workflow(root: &Path, path: &str) -> Result<Value, Value> {
    let source = read_workflow(root, path)
        .map_err(|error| finding("workflow_unreadable", path, error, "restore_workflow_file"))?;
    let document = parse_yaml(path, &source).map_err(|error| {
        let mut row = finding(
            "workflow_yaml_invalid",
            path,
            &error,
            "correct_workflow_yaml",
        );
        row["line"] = json!(error.line());
        row
    })?;
    let jobs = document["jobs"]
        .as_object()
        .filter(|jobs| !jobs.is_empty())
        .ok_or_else(|| {
            finding(
                "workflow_jobs_invalid",
                path,
                "Expected a nonempty jobs mapping",
                "declare_workflow_jobs",
            )
        })?;
    let jobs: Vec<_> = jobs
        .iter()
        .map(|(id, job)| {
            let permission_source = if job.get("permissions").is_some() {
                "job"
            } else if document.get("permissions").is_some() {
                "workflow"
            } else {
                "repository_default"
            };
            json!({
                "id": id,
                "name": job["name"].as_str().unwrap_or(id),
                "if": job["if"],
                "needs": job["needs"],
                "uses": job["uses"],
                "runs_on": job["runs-on"],
                "runner_input": job["with"]["runner"],
                "runner_candidates": runner_candidates(&job["runs-on"], &job["strategy"]["matrix"]),
                "strategy": job["strategy"],
                "permissions": job["permissions"],
                "permission_source": permission_source,
                "phases": phases(job),
            })
        })
        .collect();
    Ok(json!({
        "path": path,
        "sha256": format!("{:x}", Sha256::digest(source.as_bytes())),
        "variant": (path == CI).then(|| ci_variant(document.clone())),
        "name": document["name"].as_str().unwrap_or(path),
        "run_name": document["run-name"],
        "triggers": triggers(&document["on"]),
        "trigger_configuration": document["on"],
        "permissions": document["permissions"],
        "jobs": jobs,
    }))
}

fn ci_variant(mut definition: Value) -> String {
    // Preserve the full YAML meaning except for the phase labels this convention changes.
    for job in definition["jobs"]
        .as_object_mut()
        .into_iter()
        .flat_map(|jobs| jobs.values_mut())
    {
        for step in job
            .get_mut("steps")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if phase_name(step).is_some()
                && let Some(step) = step.as_object_mut()
            {
                step.remove("name");
            }
        }
    }
    let bytes = serde_json::to_vec(&definition).expect("workflow report contains JSON values");
    format!("{:x}", Sha256::digest(bytes))
}

fn phase_findings(ci: &Value) -> Vec<Value> {
    let mut findings = Vec::new();
    for job in ci["jobs"].as_array().into_iter().flatten() {
        let id = job["id"].as_str().unwrap_or_default();
        let escaped_id = id.replace('~', "~0").replace('/', "~1");
        for phase in job["phases"].as_array().into_iter().flatten() {
            if phase["name"] == phase["expected_name"] {
                continue;
            }
            let step = phase["step"].as_u64().unwrap_or(1);
            findings.push(json!({
                "code": "ci_phase_step_name",
                "path": CI,
                "sha256": ci["sha256"],
                "job": id,
                "step": step,
                "pointer": format!("/jobs/{escaped_id}/steps/{}/name", step - 1),
                "command": phase["command"],
                "actual": phase["name"],
                "expected": phase["expected_name"],
                "next_action": "set_step_name",
            }));
        }
    }
    findings
}

fn repository(root: &Path, key: &str) -> Result<Value, Value> {
    let path = scope::repository(root, key)
        .map_err(|error| finding("checkout_unavailable", key, error, "restore_checkout"))?;
    let source = revision(&path)
        .map_err(|error| finding("source_unavailable", key, error, "resolve_source"))?;
    let config = load_config(&path).map_err(|error| {
        finding(
            "configuration_unreadable",
            CONFIG_PATH,
            error,
            "correct_configuration",
        )
    })?;
    let files = files(&path).map_err(|error| {
        finding(
            "workflow_directory_unreadable",
            DIRECTORY,
            error,
            "restore_workflow_directory",
        )
    })?;
    let mut workflows = Vec::new();
    let mut blockers = Vec::new();
    for file in &files {
        match workflow(&path, file) {
            Ok(report) => workflows.push(report),
            Err(issue) => blockers.push(issue),
        }
    }
    let mut findings = Vec::new();
    let mut variant = Value::Null;
    let mut runner_exemptions = Vec::new();
    if let Some(config) = &config {
        let ci_exempt = config.check.allow.iter().any(|item| {
            item.rule == Rule::Structure
                && item.path == CI
                && item.job.is_none()
                && item.task.is_none()
        });
        if !files.iter().any(|file| file == CI) && !ci_exempt {
            findings.push(finding(
                "ci_workflow_missing",
                CI,
                "No CI workflow at the enrolled path",
                "add_ci_workflow",
            ));
        }
        runner_exemptions = config
            .check
            .allow
            .iter()
            .filter(|item| {
                item.rule == Rule::Runners && item.path.starts_with(".github/workflows/")
            })
            .map(|item| json!({"path": item.path, "job": item.job, "reason": item.reason}))
            .collect();
    }
    if let Some(ci) = workflows.iter().find(|flow| flow["path"] == CI) {
        variant = ci["variant"].clone();
        if config.is_some() {
            findings.extend(phase_findings(ci));
        }
    }
    let status = if !blockers.is_empty() {
        "blocked"
    } else if !findings.is_empty() {
        "divergent"
    } else if config.is_some() {
        "aligned"
    } else {
        "native"
    };
    Ok(json!({
        "path": key,
        "source": source,
        "ok": matches!(status, "aligned" | "native"),
        "status": status,
        "recipes": config.as_ref().map_or(json!([]), Config::recipe_report),
        "stack": config.as_ref().filter(|c| c.version == 1).map(|c| c.stack.as_str()),
        "delivery": config.as_ref().and_then(|c| c.delivery).map(|_| "komizo"),
        "blacksmith_opt_in": config.as_ref().map(|c| c.check.blacksmith),
        "runner_exemptions": runner_exemptions,
        "ci_variant": variant,
        "workflows": workflows,
        "findings": findings,
        "blockers": blockers,
    }))
}

#[derive(Default, serde::Serialize)]
struct RecipeGroup<'a> {
    components: Vec<Value>,
    optional_ingredients: BTreeMap<&'a str, Vec<Value>>,
    ci_variants: BTreeMap<&'a str, BTreeSet<&'a str>>,
}

fn recipe_groups(projects: &[Value]) -> BTreeMap<&str, RecipeGroup<'_>> {
    let mut groups = BTreeMap::<_, RecipeGroup<'_>>::new();
    for project in projects {
        let path = project["path"].as_str().unwrap_or_default();
        for recipe in project["recipes"].as_array().into_iter().flatten() {
            let name = recipe["name"].as_str().unwrap_or_default();
            let group = groups.entry(name).or_default();
            let component = json!({"repository": path, "id": recipe["id"], "path": recipe["path"]});
            for ingredient in recipe["ingredients"].as_array().into_iter().flatten() {
                let Some(name) = ingredient["name"].as_str() else {
                    continue;
                };
                group
                    .optional_ingredients
                    .entry(name)
                    .or_default()
                    .push(component.clone());
            }
            group.components.push(component);
            if let Some(variant) = project["ci_variant"].as_str() {
                group.ci_variants.entry(variant).or_default().insert(path);
            }
        }
    }
    groups
}

pub(super) fn report(root: &Path, members: &BTreeMap<String, Pins>) -> Result<Value, String> {
    let projects: Vec<_> = members
        .keys()
        .map(|key| {
            repository(root, key).unwrap_or_else(
                |issue| json!({"path": key, "ok": false, "status": "blocked", "blockers": [issue]}),
            )
        })
        .collect();
    let count = |status: &str| {
        projects
            .iter()
            .filter(|project| project["status"] == status)
            .count()
    };
    let workflows = projects
        .iter()
        .flat_map(|project| project["workflows"].as_array().into_iter().flatten());
    let jobs = workflows
        .clone()
        .flat_map(|flow| flow["jobs"].as_array().into_iter().flatten());
    let phase_names = PHASE_NAMES.iter().copied().collect::<BTreeMap<_, _>>();
    Ok(json!({
        "version": 1,
        "operation": "workflows",
        "scope": "working_tree",
        "root": root,
        "ok": count("blocked") == 0 && count("divergent") == 0,
        "conventions": {"path": CI, "step_names": phase_names},
        "summary": {
            "selected": projects.len(),
            "aligned": count("aligned"),
            "divergent": count("divergent"),
            "blocked": count("blocked"),
            "native": count("native"),
            "workflows": workflows.count(),
            "jobs": jobs.count(),
            "phase_name_findings": projects.iter()
                .flat_map(|project| project["findings"].as_array().into_iter().flatten())
                .filter(|finding| finding["code"] == "ci_phase_step_name")
                .count(),
        },
        "recipes": recipe_groups(&projects),
        "projects": projects,
    }))
}

#[cfg(test)]
mod tests;
