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
        "Give deploy.yml a job that verifies the dispatched source, checks out this revision and runs mise run setup, mise run build and mise run test in order, without skipping or ignoring failures",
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

    // A dependency protects delivery only if GitHub still requires its success. Keep
    // notification jobs and independent attestation out of this success chain.
    let mut gated = BTreeSet::from([test_id.as_str()]);
    loop {
        let count = gated.len();
        for (id, job) in jobs {
            if required_success(job) && needs(job).iter().any(|need| gated.contains(need)) {
                gated.insert(id);
            }
        }
        if gated.len() == count {
            break;
        }
    }
    let mut ungated = Vec::new();
    for (id, job) in jobs {
        if gated.contains(id.as_str()) || independent_attestation(job) {
            continue;
        }
        let notification = id == "notify"
            && job.get("uses").is_none()
            && job.get("environment").is_none()
            && job["steps"].as_array().is_some_and(|steps| {
                steps.iter().all(|step| {
                    step.get("uses").is_none()
                        || step["uses"] == "./.akros"
                        || step["uses"]
                            .as_str()
                            .is_some_and(|action| action.starts_with("actions/checkout@"))
                })
            })
            && job["permissions"].as_object().is_some_and(|permissions| {
                permissions
                    .values()
                    .all(|scope| matches!(scope.as_str(), Some("read" | "none")))
            })
            && needs(job).iter().any(|need| gated.contains(need))
            && !jobs.values().any(|other| {
                needs(other)
                    .iter()
                    .any(|need| need.eq_ignore_ascii_case(id))
            });
        if !notification {
            ungated.push(id.as_str());
        }
    }
    if ungated.is_empty() {
        Ok(test_name)
    } else {
        Err(format!(
            "Require successful {test_id} before publishing or deploying in these deploy.yml jobs: {}. Keep their success checks and do not ignore failure",
            ungated.join(", ")
        ))
    }
}

fn independent_attestation(job: &Value) -> bool {
    let Some(pin) = job["uses"].as_str().and_then(|reference| {
        reference.strip_prefix("nicodes/komizo/.github/workflows/attest-packet-private.yml@")
    }) else {
        return false;
    };
    pin.len() == 40
        && pin
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && job["with"]["komizo-ref"] == pin
        && job.get("steps").is_none()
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
    let guarded = condition.as_deref() == Some(DEPLOY_SOURCE_GUARD);
    if !(guarded || condition.as_deref() == Some("github.ref == 'refs/heads/main'"))
        || !strict(job)
        || ["needs", "uses", "strategy", "environment"]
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
    let commands = ["mise run setup", "mise run build", "mise run test"];
    let mut next = 0;
    let mut checked_source = guarded;
    for step in steps {
        // The delivery template checks a supplied source before running the tasks.
        if next == 0 && source_assertion(step) {
            checked_source = true;
            continue;
        }
        if next == commands.len() {
            if !required_success(step) {
                return false;
            }
            continue;
        }
        if !strict(step) || step.get("if").is_some() {
            return false;
        }
        if step["uses"] == "./.akros"
            && next == 0
            && step["with"].get("task").is_none_or(|task| task == "setup")
        {
            continue;
        }
        if !checked_source
            || step["run"].as_str().map(str::trim) != Some(commands[next])
            || !run_defaults(step)
            || skips_tasks(step)
        {
            return false;
        }
        next += 1;
    }
    next == commands.len()
}

fn skips_tasks(node: &Value) -> bool {
    node["env"].as_object().is_some_and(|env| {
        env.keys()
            .any(|key| key.eq_ignore_ascii_case("MISE_TASK_SKIP_DEPENDS"))
    })
}

fn source_assertion(step: &Value) -> bool {
    strict(step)
        && run_defaults(step)
        && step.get("uses").is_none()
        && step["if"]
            .as_str()
            .and_then(expression::tokenize)
            .is_some_and(|tokens| expression::compares(&tokens, "inputs.source", "!=", ""))
        && step["env"]["EXPECTED_SOURCE"] == "${{ inputs.source }}"
        && step["run"].as_str().map(str::trim)
            == Some("test \"$GITHUB_SHA\" = \"$EXPECTED_SOURCE\"")
}

fn run_defaults(value: &Value) -> bool {
    value
        .get("shell")
        .is_none_or(|shell| matches!(shell.as_str(), Some("bash" | "sh")))
        && value
            .get("working-directory")
            .is_none_or(|directory| directory == ".")
}
