//! The workflow contract shared by `akros check` and the merge robot.

use crate::{accepts_dispatch_inputs, expression};
use serde_json::Value;
use std::collections::BTreeSet;

pub const CI: &str = ".github/workflows/ci.yml";
pub const DEPLOY: &str = ".github/workflows/deploy.yml";
const DEPLOY_SOURCE_GUARD: &str =
    "github.ref == 'refs/heads/main' && (inputs.source == '' || inputs.source == github.sha)";

pub fn triggers(value: Option<&Value>) -> BTreeSet<&str> {
    match value {
        Some(Value::String(event)) => [event.as_str()].into_iter().collect(),
        Some(Value::Array(events)) => events.iter().filter_map(Value::as_str).collect(),
        Some(Value::Object(events)) => events.keys().map(String::as_str).collect(),
        _ => BTreeSet::new(),
    }
}

/// Accept a literal main branch without negations, rather than interpreting GitHub globs.
pub fn includes_main(branches: &Value) -> bool {
    branches.as_array().is_some_and(|patterns| {
        patterns.iter().any(|pattern| pattern == "main")
            && patterns.iter().all(|pattern| {
                pattern
                    .as_str()
                    .is_some_and(|pattern| !pattern.starts_with('!'))
            })
    })
}

/// The literal display name of the job whose success must be visible on the Deploy run.
pub fn deploy_job(deploy: &Value) -> Result<&str, String> {
    deploy_contract(deploy).map(|(test_name, _)| test_name)
}

/// The proof job's display name and the IDs of follow-up jobs that may report failure.
pub fn deploy_contract(deploy: &Value) -> Result<(&str, BTreeSet<&str>), String> {
    let on = &deploy["on"];
    let pushes_main = triggers(Some(on)).contains("push")
        && match &on["push"] {
            Value::Null => true,
            Value::Object(filters) => {
                filters.is_empty()
                    || filters
                        .keys()
                        .all(|key| matches!(key.as_str(), "branches" | "tags" | "tags-ignore"))
                        && includes_main(&filters["branches"])
            }
            _ => false,
        };
    if !pushes_main {
        return Err(
            "Trigger deploy.yml on every push to main (use branches: [main] without path filters)"
                .into(),
        );
    }
    if !accepts_dispatch_inputs(deploy, &["source"]) {
        return Err("Allow deploy.yml to be dispatched with the exact source SHA".into());
    }
    let jobs = deploy["jobs"]
        .as_object()
        .ok_or("Declare jobs in deploy.yml")?;
    let mut candidates = jobs.iter().filter(|(_, job)| tests_source(deploy, job));
    let (test_id, test) = candidates.next().ok_or(
        "Give deploy.yml a read-only job guarded for main and the dispatched source that checks out this revision and runs mise run setup, mise run build and mise run test in order, without skipping or ignoring failures",
    )?;
    let test_name = test["name"].as_str().unwrap_or(test_id);
    if candidates.next().is_some()
        || test_name.is_empty()
        || test_name.contains("${{")
        || jobs
            .iter()
            .any(|(id, job)| id != test_id && job["name"].as_str().unwrap_or(id) == test_name)
    {
        return Err(
            "Give deploy.yml one unambiguous build-and-test job with a unique literal name".into(),
        );
    }

    // A dependency protects delivery only if GitHub still requires its success.
    let needs_gated = |job: &Value, gated: &BTreeSet<&str>| {
        needs(job)
            .iter()
            .any(|need| gated.iter().any(|id| need.eq_ignore_ascii_case(id)))
    };
    let mut gated = BTreeSet::from([test_id.as_str()]);
    loop {
        let count = gated.len();
        for (id, job) in jobs {
            if required_success(job) && needs_gated(job, &gated) {
                gated.insert(id);
            }
        }
        if gated.len() == count {
            break;
        }
    }
    let mut follow_ups = BTreeSet::new();
    let mut ungated = Vec::new();
    for (id, job) in jobs {
        if gated.contains(id.as_str()) {
            continue;
        }
        if job.get("uses").is_none()
            && no_deployment(job)
            && job["steps"]
                .as_array()
                .is_some_and(|steps| !steps.is_empty())
            && limited_permissions(job, true)
            && needs_gated(job, &gated)
            && !gated.iter().any(|gated_id| {
                needs(&jobs[*gated_id])
                    .iter()
                    .any(|need| need.eq_ignore_ascii_case(id))
            })
        {
            follow_ups.insert(id.as_str());
        } else {
            ungated.push(id.as_str());
        }
    }
    if ungated.is_empty() {
        Ok((test_name, follow_ups))
    } else {
        Err(format!(
            "Require successful {test_id} before publishing or deploying in these deploy.yml jobs: {}. Keep their success checks and do not ignore failure",
            ungated.join(", ")
        ))
    }
}

fn limited_permissions(job: &Value, issues_write: bool) -> bool {
    job["permissions"].as_object().is_some_and(|permissions| {
        permissions.iter().all(|(key, scope)| {
            matches!(scope.as_str(), Some("read" | "none"))
                || issues_write && key == "issues" && scope == "write"
        })
    })
}

fn no_deployment(job: &Value) -> bool {
    // An environment normally creates a deployment even with a read-only token.
    job.get("environment")
        .is_none_or(|environment| environment["deployment"] == false)
}

fn needs(job: &Value) -> Vec<&str> {
    match &job["needs"] {
        Value::String(name) => vec![name],
        Value::Array(names) => names.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn strict(value: &Value) -> bool {
    value
        .get("continue-on-error")
        .is_none_or(|ignore| ignore == false)
}

fn required_success(node: &Value) -> bool {
    strict(node)
        && match node.get("if") {
            None | Some(Value::Bool(_)) => true,
            Some(Value::String(condition)) => {
                expression::tokenize(condition).is_some_and(|tokens| {
                    !expression::calls(&tokens, &["always", "failure", "cancelled", "success"])
                        || expression::conjuncts(&tokens)
                            .iter()
                            .any(|term| expression::render(term).eq_ignore_ascii_case("success()"))
                })
            }
            _ => false,
        }
}

fn tests_source(workflow: &Value, job: &Value) -> bool {
    let condition = job["if"]
        .as_str()
        .and_then(expression::tokenize)
        .map(|tokens| expression::render(expression::strip(&tokens)));
    if condition.as_deref() != Some(DEPLOY_SOURCE_GUARD)
        || job.get("continue-on-error").is_some()
        || !limited_permissions(job, false)
        || !no_deployment(job)
        || ["needs", "uses", "strategy"]
            .iter()
            .any(|key| job.get(key).is_some())
        || !job["runs-on"].is_string()
        || !run_defaults(&workflow["defaults"]["run"])
        || !run_defaults(&job["defaults"]["run"])
        || skips_tasks(workflow)
        || skips_tasks(job)
    {
        return false;
    }
    let Some((checkout, steps)) = job["steps"]
        .as_array()
        .and_then(|steps| steps.split_first())
    else {
        return false;
    };
    if !checkout["uses"]
        .as_str()
        .is_some_and(|action| action.starts_with("actions/checkout@"))
        || checkout["with"]["persist-credentials"] != false
        || checkout["with"]
            .get("ref")
            .is_some_and(|reference| reference != "${{ github.sha }}")
        || checkout["with"]
            .get("repository")
            .is_some_and(|repository| repository != "${{ github.repository }}")
        || checkout["with"].get("path").is_some()
        || checkout.get("if").is_some()
        || !strict(checkout)
    {
        return false;
    }
    let mut steps = steps.iter();
    ["mise run setup", "mise run build", "mise run test"]
        .into_iter()
        .all(|command| {
            steps.any(|step| {
                step["run"].as_str().map(str::trim) == Some(command)
                    && step.get("if").is_none()
                    && step.get("continue-on-error").is_none()
                    && run_defaults(step)
                    && !skips_tasks(step)
            })
        })
}

fn skips_tasks(node: &Value) -> bool {
    node["env"].as_object().is_some_and(|env| {
        env.keys()
            .any(|key| key.eq_ignore_ascii_case("MISE_TASK_SKIP_DEPENDS"))
    })
}

fn run_defaults(value: &Value) -> bool {
    // A custom shell can swallow a failed command, and another directory can select other tasks.
    value
        .get("shell")
        .is_none_or(|shell| matches!(shell.as_str(), Some("bash" | "sh")))
        && value
            .get("working-directory")
            .is_none_or(|directory| directory == ".")
}
