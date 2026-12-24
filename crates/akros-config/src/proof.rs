//! The workflow contract shared by `akros check` and the merge robot.

use crate::{accepts_dispatch_inputs, expression, is_commit_sha};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

pub const CI: &str = ".github/workflows/ci.yml";
pub const DEPLOY: &str = ".github/workflows/deploy.yml";
const DEPLOY_SOURCE_GUARD: &str =
    "github.ref == 'refs/heads/main' && (inputs.source == '' || inputs.source == github.sha)";
const KOMIZO_WORKFLOWS: &str = "nicodes/komizo/.github/workflows/";
pub const NOTIFY: &str = "nicodes/komizo/.github/workflows/notify.yml";
const NOTIFY_CONDITION: &str =
    "!cancelled() && (needs.deploy.result == 'success' || contains(needs.*.result, 'failure'))";

/// Identify calls that must satisfy the terminal notification contract, including bad pins or case.
pub fn calls_notification(job: &Value) -> bool {
    job["uses"].as_str().is_some_and(|reference| {
        let path = reference
            .split_once('@')
            .map_or(reference, |(path, _)| path);
        path.eq_ignore_ascii_case(NOTIFY)
    })
}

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
            if !calls_notification(job) && required_success(job) && needs_gated(job, &gated) {
                gated.insert(id);
            }
        }
        if gated.len() == count {
            break;
        }
    }
    let mut follow_ups = BTreeSet::new();
    let mut notification = None;
    let mut ungated = Vec::new();
    for (id, job) in jobs {
        if gated.contains(id.as_str()) {
            continue;
        }
        if calls_notification(job) {
            if notification.is_some() {
                return Err("Call the terminal Komizo notification only once in deploy.yml".into());
            }
            notification = Some(id);
        } else if job.get("uses").is_none()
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
    if !ungated.is_empty() {
        return Err(format!(
            "Require successful {test_id} before publishing or deploying in these deploy.yml jobs: {}. Keep their success checks and do not ignore failure",
            ungated.join(", ")
        ));
    }
    if let Some(id) = notification {
        let name = jobs[id]["name"].as_str().unwrap_or(id);
        if name.contains("${{") || test_name == format!("{name} / Notify") {
            return Err(format!(
                "Give Komizo notification job {id} a literal name distinct from the Deploy proof check"
            ));
        }
        check_notification(deploy, jobs, &gated, test_id, id)?;
    }
    Ok((test_name, follow_ups))
}

fn check_notification(
    deploy: &Value,
    jobs: &Map<String, Value>,
    gated: &BTreeSet<&str>,
    test_id: &str,
    id: &str,
) -> Result<(), String> {
    let reject = |message: &str| Err(format!("Komizo notification job {id}: {message}"));
    let job = &jobs[id];
    let dependencies = ["build-test", "publish", "deploy"];
    let actual_needs = needs(job);
    if test_id != "build-test"
        || job["needs"].as_array().map(Vec::len) != Some(dependencies.len())
        || !dependencies
            .iter()
            .all(|id| gated.contains(id) && actual_needs.contains(id))
        || jobs
            .values()
            .any(|job| needs(job).iter().any(|need| need.eq_ignore_ascii_case(id)))
        || normalized_condition(job).as_deref() != Some(NOTIFY_CONDITION)
        || triggers(deploy.get("on"))
            .iter()
            .any(|event| !matches!(*event, "push" | "workflow_dispatch"))
    {
        return reject(
            "run after build-test, publish and deploy on Deploy success or upstream failure, except on cancellation. Keep all other jobs independent of the notification",
        );
    }

    let Some(pin) = job["uses"]
        .as_str()
        .and_then(|reference| reference.strip_prefix(NOTIFY)?.strip_prefix('@'))
        .filter(|pin| is_commit_sha(pin))
    else {
        return reject(
            "pin the exact nicodes/komizo/.github/workflows/notify.yml path to a full commit SHA",
        );
    };
    let with = &job["with"];
    if with["komizo-ref"] != pin
        || [
            ("attest", "attest-packet-private.yml"),
            ("publish", "publish-packet.yml"),
            ("deploy", "deploy-packet.yml"),
        ]
        .iter()
        .any(|&(id, file)| {
            jobs.get(id).is_none_or(|job| {
                job["uses"] != format!("{KOMIZO_WORKFLOWS}{file}@{pin}")
                    || job["with"]["komizo-ref"] != pin
            })
        })
    {
        return reject(
            "use one full Komizo commit for notify, attest, publish and deploy, and pass it as komizo-ref in each call",
        );
    }
    let publication_needs = needs(&jobs["publish"]);
    if !needs(&jobs["attest"]).contains(&"build-test")
        || !publication_needs.contains(&"build-test")
        || !publication_needs.contains(&"attest")
        || !needs(&jobs["deploy"]).contains(&"publish")
        || jobs["attest"]["with"]["packet-artifact-id"] != "${{ needs.build-test.outputs.packet }}"
        || jobs["publish"]["with"]["packet-artifact-id"] != "${{ needs.build-test.outputs.packet }}"
        || jobs["publish"]["with"]["proof-artifact-id"]
            != "${{ needs.attest.outputs.proof-artifact-id }}"
        || jobs["deploy"]["with"]["publication-artifact-id"]
            != "${{ needs.publish.outputs.publication-artifact-id }}"
    {
        return reject(
            "keep the tested packet, attestation and publication linked through the existing delivery jobs",
        );
    }

    let environment = &jobs["deploy"]["with"]["environment"];
    if with["validation"] != "${{ needs.build-test.result }}"
        || with["publication"] != "${{ needs.publish.result }}"
        || with["deployment"] != "${{ needs.deploy.result }}"
        || with["revision"] != "${{ github.sha }}"
        || !with["environment"].as_str().is_some_and(|name| {
            name.eq_ignore_ascii_case("production")
                && environment
                    .as_str()
                    .is_some_and(|deployed| deployed.eq_ignore_ascii_case(name))
        })
        || !with["deployment-url"]
            .as_str()
            .is_some_and(|url| url.starts_with("https://"))
    {
        return reject(
            "pass the three upstream results, github.sha, the existing production environment and a literal HTTPS application URL",
        );
    }
    if !with.as_object().is_some_and(|inputs| {
        inputs.iter().all(|(key, value)| match key.as_str() {
            "komizo-ref" | "validation" | "publication" | "deployment" | "revision"
            | "environment" => true,
            "deployment-url" | "notify-runner" | "notify-step-timeouts" => {
                value.as_str().is_some_and(|text| !text.contains("${{"))
            }
            "notify-timeout" => value.is_u64(),
            _ => false,
        })
    }) {
        return reject(
            "use only the supported notification inputs and pass literal runner, timeout and URL values",
        );
    }
    const WEBHOOK: &str = "DISCORD_WEBHOOK_URL";
    if !job["permissions"].as_object().is_some_and(|permissions| {
        permissions.len() == 1 && job["permissions"]["contents"] == "read"
    }) || !job.get("secrets").is_none_or(|secrets| {
        secrets.as_object().is_some_and(|secrets| {
            secrets.is_empty()
                || secrets.len() == 1
                    && secrets
                        .get(WEBHOOK)
                        .is_some_and(|value| value == "${{ secrets.DISCORD_WEBHOOK_URL }}")
        })
    }) || job.as_object().is_none_or(|fields| {
        fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "name" | "if" | "needs" | "permissions" | "uses" | "with" | "secrets"
            )
        })
    }) {
        return reject(
            "grant only contents: read and pass only the explicitly named optional DISCORD_WEBHOOK_URL secret",
        );
    }
    Ok(())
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
    if normalized_condition(job).as_deref() != Some(DEPLOY_SOURCE_GUARD)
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

fn normalized_condition(job: &Value) -> Option<String> {
    let tokens = expression::tokenize(job["if"].as_str()?)?;
    Some(expression::render(expression::strip(&tokens)))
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
