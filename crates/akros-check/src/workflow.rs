use crate::trusted::{self, TRUSTED};
use crate::{Check, DeliveryCause, Rule, Scope, delivery_refs};
use akros_config::expression::{self, Token};
use akros_config::proof::{self, triggers};
use akros_config::{accepts_dispatch_inputs, is_commit_sha, read_yaml};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

const ROOT: &str = ".github/workflows/";
const PUBLIC_RUNNERS: &[&str] = &[
    "ubuntu-22.04",
    "ubuntu-24.04",
    "ubuntu-24.04-arm",
    "macos-15-intel",
    "macos-15",
    "macos-26",
    "windows-2025",
    "windows-11-arm",
];
const BLACKSMITH_RUNNERS: &[&str] = &[
    "blacksmith-4vcpu-ubuntu-2204",
    "blacksmith-2vcpu-ubuntu-2404",
    "blacksmith-4vcpu-ubuntu-2404",
];
const FLEX: &str = ";scheduling=flex";

pub(super) fn check(check: &mut Check<'_>, paths: &BTreeSet<String>, unavailable: &BTreeSet<&str>) {
    for required in check.config.stack.required_workflows(check.config.delivery) {
        let path = format!("{ROOT}{required}");
        if !paths.contains(&path) && !unavailable.contains(path.as_str()) {
            check.report(
                Rule::Structure,
                &path,
                "Add the required workflow for this stack",
            );
        }
    }
    let deploy_follow_ups = check_main_proof(check, unavailable);
    for path in paths {
        if let Some(name) = path.strip_prefix(ROOT)
            && !name.contains('/')
            && (name.ends_with(".yml") || name.ends_with(".yaml"))
        {
            check_workflow(check, path, name, &deploy_follow_ups);
        } else if path.starts_with(".github/actions/")
            && (path.ends_with("/action.yml") || path.ends_with("/action.yaml"))
        {
            match read_yaml(check.root, path) {
                Ok(document) => {
                    if references_akros(&document) {
                        check.report(Rule::NoReuse, path, "Use the repository's Akros action pin");
                    }
                    for step in document["runs"]["steps"].as_array().into_iter().flatten() {
                        if let Some(action) = step["uses"].as_str() {
                            check_use(check, path, action);
                        }
                    }
                }
                Err(error) => check.report_at(
                    Rule::Parse,
                    path,
                    error.line().unwrap_or(1),
                    error.to_string(),
                ),
            }
        }
    }
    if !unavailable.contains(".github/workflows/merge.yml") {
        check_merge_coverage(check, paths);
    }
}

fn check_main_proof(check: &mut Check<'_>, unavailable: &BTreeSet<&str>) -> BTreeSet<String> {
    if unavailable.contains(proof::DEPLOY) {
        return BTreeSet::new();
    }
    let uses_deploy = !unavailable.contains(proof::CI)
        && read_yaml(check.root, proof::CI)
            .is_ok_and(|ci| !triggers(ci.get("on")).contains("push"));
    if uses_deploy && check.config.delivery.is_none() {
        check.report_required(Rule::Structure, proof::CI, 1,
            "Configure delivery in akros.toml to use Deploy as main proof when ci.yml has no push trigger");
        return BTreeSet::new();
    }
    let Ok(deploy) = read_yaml(check.root, proof::DEPLOY) else {
        if uses_deploy {
            check.report_required(Rule::Structure, proof::CI, 1,
                "Provide a readable deploy.yml to use Deploy as main proof when ci.yml has no push trigger");
        }
        return BTreeSet::new();
    };
    if !uses_deploy {
        if !deploy["jobs"]
            .as_object()
            .is_some_and(|jobs| jobs.values().any(proof::calls_notification))
        {
            return BTreeSet::new();
        }
        if check.config.delivery.is_none() {
            check.report_required(
                Rule::Structure,
                proof::DEPLOY,
                1,
                "Configure Komizo delivery in akros.toml to use the terminal notification",
            );
            return BTreeSet::new();
        }
    }
    let follow_ups = match proof::deploy_contract(&deploy) {
        Ok((_, follow_ups)) => follow_ups,
        Err(message) => {
            check.report_required(Rule::Structure, proof::DEPLOY, 1, message);
            return BTreeSet::new();
        }
    };
    if !uses_deploy {
        return BTreeSet::new();
    }
    let name = deploy["name"].as_str().unwrap_or(proof::DEPLOY);
    let path = ".github/workflows/merge.yml";
    if !unavailable.contains(path)
        && let Ok(merge) = read_yaml(check.root, path)
        && !watches_main_completion(&merge, name)
    {
        check.report_required(
            Rule::Structure,
            path,
            1,
            format!("Watch {name} completion in merge.yml for main proof"),
        );
    }
    follow_ups.into_iter().map(str::to_owned).collect()
}

fn watches_main_completion(merge: &Value, name: &str) -> bool {
    let run = &merge["on"]["workflow_run"];
    watches(merge, name)
        && run.get("types").is_none_or(|types| {
            types
                .as_array()
                .is_some_and(|types| types.iter().any(|event| event == "completed"))
        })
        && run.get("branches-ignore").is_none()
        && run.get("branches").is_none_or(proof::includes_main)
}

fn check_workflow(
    check: &mut Check<'_>,
    path: &str,
    name: &str,
    deploy_follow_ups: &BTreeSet<String>,
) {
    let document = match read_yaml(check.root, path) {
        Ok(document) => document,
        Err(error) => {
            check.report_at(
                Rule::Parse,
                path,
                error.line().unwrap_or(1),
                error.to_string(),
            );
            return;
        }
    };
    let owned = owned_workflow(name);
    let triggers = triggers(document.get("on"));
    if triggers.contains("pull_request_target") {
        check.report(
            Rule::PullRequestTarget,
            path,
            "Use a read-only pull_request workflow",
        );
    }
    if triggers.contains("pull_request") && grants_write(&document["permissions"]) {
        check.report_required(
            Rule::Permissions,
            path,
            1,
            "Pull request workflows must be read-only",
        );
    } else if document
        .get("permissions")
        .and_then(Value::as_object)
        .is_none_or(|permissions| !permissions.is_empty())
    {
        check.report(
            Rule::Permissions,
            path,
            "Set workflow permissions to an empty mapping and declare permission per job",
        );
    }
    if references_akros_in_workflow(&document) {
        check.report(
            Rule::NoReuse,
            path,
            "Reach Akros through the local ./.akros composite action",
        );
    }
    if let Some(environment) = document.get("env")
        && secret_reference(environment, false)
    {
        check.report(
            Rule::Secrets,
            path,
            "Keep named secret expressions inside the job that needs them",
        );
    }
    let Some(jobs) = document.get("jobs").and_then(Value::as_object) else {
        check.report(Rule::Structure, path, "Declare workflow jobs as a mapping");
        return;
    };
    if jobs.is_empty() {
        check.report(Rule::Structure, path, "Declare at least one workflow job");
    }
    if VERIFY_WORKFLOWS.contains(&name) {
        check_verification(check, path, name, &document);
    }
    if owned {
        check_triggers(check, path, name, &document, &triggers);
        check_dispatch(check, path, name, &document);
    }
    if name == "merge.yml" && triggers.contains("workflow_run") {
        check_merge_skips(check, path, jobs);
    }
    for (job_name, job) in jobs {
        let follow_up = path == proof::DEPLOY && deploy_follow_ups.contains(job_name);
        check_job(check, path, name, job_name, job, follow_up, &triggers);
    }
    if name == "preview.yml"
        && let Some((job_name, _)) = jobs.iter().find(|(_, job)| accepts_preview(job))
    {
        check_preview_queue(check, path, job_name);
        check_queued_jobs(check, path, job_name, &document, jobs);
    }
    if name == "ci.yml" {
        check_cache_mode(check, path, &document, jobs);
        trusted::check(check, path, jobs, |job| {
            let steps = job["steps"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            aggregates_ci(name, job, steps)
        });
    }
}

/// Jobs on `main` restore what earlier runs saved, so only the trusted run may save. Every other
/// CI job, including the dependency validation dispatch, must be read-only. Other workflows keep
/// GitHub's trigger defaults and are not covered.
fn check_cache_mode(
    check: &mut Check<'_>,
    path: &str,
    document: &Value,
    jobs: &Map<String, Value>,
) {
    let workflow = document["cache-mode"].as_str();
    for (name, job) in jobs {
        if trusted::is_trusted(job) {
            continue;
        }
        let message = match job["cache-mode"].as_str().or(workflow) {
            Some("read" | "none") => continue,
            Some(mode) if job.get("cache-mode").is_some() => format!(
                "Remove cache-mode: {mode} from {name}, or make {name} the trusted-run copy of a job, limited to if: {TRUSTED}"
            ),
            _ => format!(
                "Set cache-mode: read at the top of ci.yml so {name} cannot save caches. To save caches, copy the job as <job>-main with if: {TRUSTED} and cache-mode: write"
            ),
        };
        check.report_scoped(Rule::CacheMode, path, 1, Some(Scope::Job(name)), message);
    }
}

/// The job condition without an expression wrapper, with whitespace collapsed.
fn job_condition(job: &Value) -> String {
    let condition = job
        .get("if")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let condition = condition
        .strip_prefix("${{")
        .and_then(|inner| inner.strip_suffix("}}"))
        .unwrap_or(condition);
    condition.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn check_merge_coverage(check: &mut Check<'_>, paths: &BTreeSet<String>) {
    let path = ".github/workflows/merge.yml";
    if check.config.merge.required_checks.is_empty() {
        return;
    }
    let Ok(merge) = read_yaml(check.root, path) else {
        return;
    };
    let watched: BTreeSet<_> = merge
        .pointer("/on/workflow_run/workflows")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let required = check.config.merge.required_checks.clone();
    for workflow in paths
        .iter()
        .filter(|workflow| workflow.starts_with(ROOT) && *workflow != path)
    {
        let Ok(document) = read_yaml(check.root, workflow) else {
            continue;
        };
        let name = document["name"].as_str().unwrap_or(workflow);
        if watched.contains(name) {
            continue;
        }
        if let Some(jobs) = document["jobs"].as_object() {
            for (id, job) in jobs {
                let display = job["name"].as_str().unwrap_or(id);
                for required in &required {
                    if display == required
                        || display.contains("${{")
                            && display.split('\'').any(|literal| literal == required)
                    {
                        check.report(
                            Rule::MergeChecks,
                            path,
                            format!("Watch {name} for the required check {required}"),
                        );
                    }
                }
            }
        }
    }
}

const WORKFLOW_RUN_EVENT: &str = "github.event_name != 'workflow_run'";
const NOT_SKIPPED: &str = "github.event.workflow_run.conclusion != 'skipped'";
const CONCLUSION: &str = "github.event.workflow_run.conclusion";

enum Condition {
    /// `if: false`: the job never starts.
    Never,
    /// The tokens of the condition; empty when there is none or it is `true`.
    Expression(Vec<Token>),
    /// A condition that is neither a boolean nor an expression the tokenizer reads.
    Unreadable,
}

fn condition_of(job: &Value) -> Condition {
    match job.get("if") {
        None | Some(Value::Bool(true)) => Condition::Expression(Vec::new()),
        Some(Value::Bool(false)) => Condition::Never,
        Some(Value::String(condition)) => {
            expression::tokenize(condition).map_or(Condition::Unreadable, Condition::Expression)
        }
        Some(_) => Condition::Unreadable,
    }
}

fn is_event_branch(term: &[Token]) -> bool {
    expression::compares(term, "github.event_name", "!=", "workflow_run")
}

fn is_guard(term: &[Token]) -> bool {
    expression::compares(term, CONCLUSION, "!=", "skipped")
        || expression::compares(term, CONCLUSION, "==", "success")
}

/// Whether a condition, read as a top-level conjunction, has a term that is the guard, or a term
/// `github.event_name != 'workflow_run' || X` with exactly those two branches in either order,
/// where X read as a top-level conjunction has the guard as a term. The guard is
/// `github.event.workflow_run.conclusion != 'skipped'` or `== 'success'`, operands in either order.
fn guards_skipped_runs(tokens: &[Token]) -> bool {
    let has_guard = |tokens: &[Token]| expression::conjuncts(tokens).into_iter().any(is_guard);
    expression::conjuncts(tokens).into_iter().any(|term| {
        is_guard(term)
            || match expression::split(term, "||").as_slice() {
                [first, second] => {
                    (is_event_branch(first) && has_guard(second))
                        || (is_event_branch(second) && has_guard(first))
                }
                _ => false,
            }
    })
}

/// GitHub fires `workflow_run` when a watched run completes, including a run whose jobs were all
/// skipped, such as CI for a draft pull request. A skipped run gives the robot nothing to act on,
/// so each merge job should exclude it in its own condition to allocate no runner.
///
/// A job counts as guarded when its condition has `if: false`, when [`guards_skipped_runs`]
/// recognises its condition, or when it needs a guarded job and calls no status function
/// (`always()`, `failure()` or `cancelled()`) that would start it after that job is skipped.
/// Every other job is reported, including equivalent hand-written guards this reading does not
/// recognise; those can be exempted for the job with `[[check.allow]]`.
fn check_merge_skips(check: &mut Check<'_>, path: &str, jobs: &Map<String, Value>) {
    let conditions = jobs
        .iter()
        .map(|(name, job)| (name.as_str(), condition_of(job)))
        .collect::<Vec<_>>();
    let mut guarded = BTreeSet::new();
    loop {
        let count = guarded.len();
        for (name, condition) in &conditions {
            let (own, overrides) = match condition {
                Condition::Never => (true, true),
                Condition::Expression(tokens) => (
                    guards_skipped_runs(tokens),
                    expression::calls(tokens, &["always", "failure", "cancelled"]),
                ),
                Condition::Unreadable => (false, true),
            };
            // A job that needs a guarded job is skipped with it unless a status function overrides
            // the implicit success() check.
            let inherited = !overrides
                && match &jobs[*name]["needs"] {
                    Value::String(need) => guarded.contains(need.as_str()),
                    Value::Array(needs) => needs
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|need| guarded.contains(need)),
                    _ => false,
                };
            if own || inherited {
                guarded.insert(*name);
            }
        }
        if guarded.len() == count {
            break;
        }
    }
    for (name, condition) in &conditions {
        if guarded.contains(name) {
            continue;
        }
        let message = match condition {
            Condition::Expression(tokens) => format!(
                "Set the if condition of job {name} to {} so a skipped watched run, such as CI for a draft pull request, starts no runner",
                merge_skip_replacement(tokens)
            ),
            Condition::Never | Condition::Unreadable => format!(
                "Write the if condition of job {name} as an expression that excludes a watched run that concluded skipped, such as CI for a draft pull request, so it starts no runner"
            ),
        };
        check.report_scoped(Rule::MergeSkipped, path, 1, Some(Scope::Job(name)), message);
    }
}

/// The condition to print for an unguarded job. [`guards_skipped_runs`] accepts each form.
fn merge_skip_replacement(tokens: &[Token]) -> String {
    if tokens.is_empty() {
        return format!("{WORKFLOW_RUN_EVENT} || {NOT_SKIPPED}");
    }
    let branches = expression::split(tokens, "||");
    let rest = branches
        .iter()
        .filter(|branch| !is_event_branch(branch))
        .map(|branch| {
            if expression::split(branch, "||").len() > 1 {
                format!("({})", expression::render(branch))
            } else {
                expression::render(branch)
            }
        })
        .collect::<Vec<_>>();
    if rest.len() < branches.len() && !rest.is_empty() {
        let rest = if rest.len() > 1 {
            format!("({})", rest.join(" || "))
        } else {
            rest.into_iter().next().unwrap_or_default()
        };
        return format!("{WORKFLOW_RUN_EVENT} || ({NOT_SKIPPED} && {rest})");
    }
    format!(
        "({WORKFLOW_RUN_EVENT} || {NOT_SKIPPED}) && ({})",
        expression::render(expression::strip(tokens))
    )
}

fn komizo_provider(action: &str) -> Option<&str> {
    action.strip_prefix("nicodes/komizo/.github/workflows/")
}

const VERIFY_WORKFLOWS: &[&str] = &["verify-production.yml", "verify-public-release.yml"];

/// The merge robot dispatches Deploy with the workflow token, and GitHub never fires
/// `workflow_run` for runs that token created. The robot therefore dispatches verification
/// itself with the merged `source`, and verification waits for that Deploy run.
fn check_verification(check: &mut Check<'_>, path: &str, name: &str, document: &Value) {
    if !accepts_dispatch_inputs(document, &["source"]) {
        check.report(
            Rule::Dispatch,
            path,
            "Accept a dispatch with the exact source SHA and no other required inputs. The merge robot dispatches it after Deploy",
        );
    }
    let waits = document["jobs"]
        .as_object()
        .into_iter()
        .flatten()
        .flat_map(|(_, job)| job["steps"].as_array().into_iter().flatten())
        .any(|step| {
            step["run"].as_str().is_some_and(|script| {
                script.contains("workflows/deploy.yml/runs") && script.contains("source")
            })
        });
    if !waits {
        check.report(
            Rule::Structure,
            path,
            format!("Make {name} wait for the successful Deploy run of the source SHA (poll workflows/deploy.yml/runs) before verifying"),
        );
    }
}

fn check_dispatch(check: &mut Check<'_>, path: &str, name: &str, document: &Value) {
    if (name == "deploy.yml" || name == "ci.yml" && triggers(document.get("on")).contains("push"))
        && !accepts_dispatch_inputs(document, &["source"])
    {
        check.report(
            Rule::Dispatch,
            path,
            "Allow a dispatch with the exact source SHA and no other required inputs",
        );
    }
    if name == "ci.yml"
        && check.config.merge.validate_stale
        && !accepts_dispatch_inputs(document, &["source", "pr", "head"])
    {
        check.report(
            Rule::Dispatch,
            path,
            "Declare source, pr, and head inputs for proposed merge validation",
        );
    }
}

/// A workflow triggered only by `workflow_call` is published for other repositories to call. The
/// caller passes its named secrets, and the workflow fetches its own pinned scripts.
fn is_reusable(triggers: &BTreeSet<&str>) -> bool {
    triggers.len() == 1 && triggers.contains("workflow_call")
}

fn watches(document: &Value, name: &str) -> bool {
    document
        .pointer("/on/workflow_run/workflows")
        .and_then(Value::as_array)
        .is_some_and(|workflows| workflows.iter().any(|workflow| workflow == name))
}

fn check_triggers(
    check: &mut Check<'_>,
    path: &str,
    name: &str,
    document: &Value,
    triggers: &BTreeSet<&str>,
) {
    let expected: &[&str] = match name {
        "ci.yml" if triggers.contains("push") || check.config.merge.validate_stale => {
            &["pull_request", "workflow_dispatch"]
        }
        "ci.yml" => &["pull_request"],
        "release.yml" => &["workflow_dispatch"],
        "deploy.yml" => &["push", "workflow_dispatch"],
        "ops.yml" => &["schedule"],
        "merge.yml" => &["workflow_run", "schedule", "workflow_dispatch"],
        "preview.yml" => &["issue_comment"],
        _ => &[],
    };
    for event in expected {
        if !triggers.contains(event) {
            check.report(
                Rule::Structure,
                path,
                format!("Include {event} in the workflow triggers"),
            );
        }
    }
    if name == "ci.yml" {
        let ready = document
            .pointer("/on/pull_request/types")
            .and_then(Value::as_array)
            .is_some_and(|events| {
                ["opened", "synchronize", "reopened", "ready_for_review"]
                    .into_iter()
                    .all(|event| events.iter().any(|value| value.as_str() == Some(event)))
            });
        if !ready {
            check.report(
                Rule::Structure,
                path,
                "Run CI on opened, synchronize, reopened, and ready_for_review pull requests",
            );
        }
    }
    if name == "merge.yml" && !watches(document, "ci") {
        check.report(Rule::Structure, path, "Watch ci completion in merge.yml");
    }
}

/// The condition of a CI job that runs on every event of a ready pull request.
const READY: &str = "github.event.pull_request.draft != true";

fn check_job(
    check: &mut Check<'_>,
    path: &str,
    workflow: &str,
    name: &str,
    job: &Value,
    follow_up: bool,
    triggers: &BTreeSet<&str>,
) {
    let permissions = job.get("permissions").and_then(Value::as_object);
    if calls_configuration_workflow(job)
        && permissions.is_none_or(|permissions| {
            permissions.get("contents").and_then(Value::as_str) != Some("read")
                || permissions
                    .values()
                    .any(|scope| !matches!(scope.as_str(), Some("read" | "none")))
        })
    {
        check.report_required(
            Rule::Permissions,
            path,
            1,
            format!("Give Akros configuration job {name} contents: read and only read permissions"),
        );
    } else if triggers.contains("pull_request") && grants_write(&job["permissions"]) {
        check.report_required(
            Rule::Permissions,
            path,
            1,
            format!("Pull request job {name} must be read-only"),
        );
    } else if permissions.is_none_or(|permissions| {
        !valid_permissions(
            workflow,
            accepts_preview(job),
            permissions,
            triggers,
            follow_up,
        )
    }) {
        check.report_scoped(
            Rule::Permissions,
            path,
            1,
            Some(Scope::Job(name)),
            format!("Declare least-privilege permissions for {name}"),
        );
    }
    let has_write = permissions.is_none_or(|permissions| {
        permissions
            .values()
            .any(|scope| scope.as_str() == Some("write"))
    });
    check_secrets(
        check,
        path,
        workflow,
        name,
        job,
        triggers.contains("pull_request"),
        is_reusable(triggers),
    );
    check_runners(check, path, name, job, triggers);
    if let Some(action) = job.get("uses").and_then(Value::as_str) {
        check_use(check, path, action);
        let group = job["concurrency"]
            .as_str()
            .or_else(|| job.pointer("/concurrency/group").and_then(Value::as_str));
        if group.is_some_and(|group| group.eq_ignore_ascii_case("deploy-production"))
            && komizo_provider(action).is_some_and(|workflow| {
                workflow.starts_with("deploy-packet.yml@")
                    || workflow.starts_with("operations-packet.yml@")
            })
        {
            check.report(
                Rule::Structure,
                path,
                format!("Remove the duplicate deploy-production concurrency group from {name}. The Komizo workflow already holds it"),
            );
        }
    }
    let steps = job
        .get("steps")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let owned = owned_workflow(workflow);
    let notification = proof::calls_notification(job);
    if notification {
        let uses_line = check.job_line(path, name, "uses");
        if path != proof::DEPLOY {
            check.report_required(
                Rule::Structure,
                path,
                uses_line,
                "Call the Komizo terminal notification only in deploy.yml",
            );
        }
        if let Some(runner) = job.pointer("/with/notify-runner").and_then(Value::as_str)
            && runner != "ubuntu-slim"
            && (!allowed_runner(check, runner) || runner.ends_with(FLEX))
        {
            check.report_required(
                Rule::Runners,
                path,
                uses_line,
                format!(
                    "Use an allowed runner for {name} and opt in to Blacksmith where installed"
                ),
            );
        }
    }
    let delegation = if notification && path != proof::DEPLOY {
        Delegation::TerminalNotification
    } else if owned {
        delivery_delegation(workflow, name, job, triggers)
    } else {
        Delegation::Other
    };
    if let Delegation::Rejected(rejection) = delegation {
        // This replaces the checkout and structure findings an ordinary job without steps
        // would get. It falls back to the checkout rule where structure is exempted, so an
        // exemption never turns a failing repository into a passing one.
        let rule = if check.allows(Rule::Structure, path, None) {
            Rule::Checkout
        } else {
            Rule::Structure
        };
        let line = check.job_line(path, name, rejection.key);
        let mut message = rejection.message;
        let mut fix = None;
        if let Some(pin) = rejection.stale {
            // Name the fix command only when it would align this file and refuse nothing
            // anywhere. The plan is computed once per run and only within a small budget; the
            // verdict never depends on it.
            match check.delivery_plan() {
                Some(plan)
                    if plan.refusals.is_empty()
                        && plan.changes.iter().any(|change| change.path == path) =>
                {
                    message.push_str(". Run akros fix delivery-refs");
                    fix = Some(FIX_DELIVERY_REFS);
                }
                Some(plan)
                    if !plan.refusals.is_empty()
                        && plan.changes.iter().any(|change| change.path == path)
                        && plan.refusals.iter().all(|refusal| refusal.path != path) =>
                {
                    let blockers: BTreeSet<_> = plan
                        .refusals
                        .iter()
                        .map(|refusal| refusal.path.as_str())
                        .collect();
                    message.push_str(&format!(
                        ". Set it to {pin} by hand, or resolve the refusal in {} and run akros fix delivery-refs",
                        blockers.into_iter().collect::<Vec<_>>().join(", ")
                    ));
                }
                Some(_) => message.push_str(&format!(
                    ". Set it to {pin} by hand, because akros fix delivery-refs cannot align this workflow"
                )),
                None => message.push_str(&format!(". Set it to {pin} by hand")),
            }
        }
        check.report_with_fix(rule, path, line, message, fix, Some(rejection.cause));
    } else if owned
        && delegation == Delegation::Other
        && !delegates_ci(workflow, job)
        && !aggregates_ci(workflow, job, steps)
    {
        if !steps.first().is_some_and(checkout_is_safe) {
            check.report(
                Rule::Checkout,
                path,
                format!("Start {name} with actions/checkout and persist-credentials: false"),
            );
        }
        if !steps
            .iter()
            .any(|step| step["uses"].as_str() == Some("./.akros"))
        {
            check.report(
                Rule::Structure,
                path,
                format!("Set up {name} with the local ./.akros action"),
            );
        }
    }
    if workflow == "ci.yml" {
        let draft_name = job.get("name").and_then(Value::as_str).unwrap_or_default();
        let aggregate = aggregates_ci(workflow, job, steps);
        // A job excluded from the trusted run keeps its draft guard after the exclusion.
        let excluded = trusted::excluded_rest(job);
        let condition = excluded.clone().unwrap_or_else(|| job_condition(job));
        let is = |guard: &str| {
            condition == guard
                || expression::tokenize(guard).map(|tokens| expression::render(&tokens))
                    == expression::tokenize(&condition).map(|tokens| expression::render(&tokens))
        };
        // GitHub shows a skipped job as passed, so a ready pull request must not skip one.
        let guarded = is(READY)
            || check.config.version == 2
                && is(&format!("github.event_name == 'pull_request' && {READY}"))
            || aggregate && is(&format!("always() && {READY}"));
        // The trusted run never starts for a pull request, so it allocates no runner for drafts.
        if !trusted::is_trusted(job) {
            if !guarded {
                let condition = if excluded.is_some() {
                    format!("${{{{ !({}) && {READY} }}}}", trusted::TRUSTED)
                } else if aggregate {
                    format!("always() && {READY}")
                } else {
                    READY.to_owned()
                };
                check.report(Rule::Structure, path, format!("Run {name} on every event of a ready pull request and skip it on drafts. Write if: {condition}"));
            }
            if !draft_name.contains("github.event.pull_request.draft") {
                check.report(Rule::Structure, path, format!("Give the draft skip of {name} a distinct name. Start its name with ${{{{ github.event.pull_request.draft == true && 'Draft - {name}' ||"));
            }
        }
    }
    for step in steps {
        let Some(action) = step.get("uses").and_then(Value::as_str) else {
            continue;
        };
        check_use(check, path, action);
        if action.starts_with("actions/checkout@") {
            let privileged_event = triggers
                .iter()
                .any(|event| matches!(*event, "workflow_run" | "schedule" | "issue_comment"));
            let preview = workflow == "preview.yml" && !has_write;
            let from_main = step
                .pointer("/with/ref")
                .and_then(Value::as_str)
                .is_none_or(|reference| {
                    matches!(
                        reference.trim(),
                        "main" | "refs/heads/main" | "${{ github.sha }}"
                    )
                });
            let own_repository = step
                .pointer("/with/repository")
                .and_then(Value::as_str)
                .is_none_or(|repository| repository.trim() == "${{ github.repository }}");
            // A reusable workflow checks out its own named repository at the revision its
            // caller pinned and passed in as an input.
            let pinned_provider = is_reusable(triggers)
                && step
                    .pointer("/with/repository")
                    .and_then(Value::as_str)
                    .is_some_and(|repository| !repository.contains("${{"))
                && step
                    .pointer("/with/ref")
                    .and_then(Value::as_str)
                    .is_some_and(|reference| {
                        let reference = reference.trim();
                        reference.starts_with("${{ inputs.") && reference.ends_with("}}")
                    });
            if !pinned_provider
                && (has_write || privileged_event && !preview)
                && (!from_main || !own_repository)
            {
                check.report(
                    Rule::Refs,
                    path,
                    format!("Make {name} check out trusted source from the current repository"),
                );
            }
        }
    }
}

/// Komizo delivery workflows that each app workflow may call, and the events it may run on.
const DEPLOY_EVENTS: &[&str] = &["push", "workflow_dispatch"];
const DELIVERY_ROUTES: &[(&str, &[&str], &[&str])] = &[
    (
        "deploy.yml",
        &[
            "attest-packet-private.yml",
            "publish-packet.yml",
            "deploy-packet.yml",
        ],
        DEPLOY_EVENTS,
    ),
    (
        "preview.yml",
        &[
            "attest-packet-private.yml",
            "publish-preview-packet.yml",
            "preview-packet-effects.yml",
            "dispatch-packet-preview.yml",
            ACCEPT_PREVIEW,
        ],
        &["issue_comment", "workflow_dispatch", "workflow_run"],
    ),
    (
        "ops.yml",
        &["operations-packet.yml"],
        &["schedule", "workflow_dispatch"],
    ),
];

const KOMIZO_WORKFLOWS: &str = "nicodes/komizo/.github/workflows/";

/// The Komizo workflow that turns a `/preview` comment into a queued dispatch of `preview.yml`.
const ACCEPT_PREVIEW: &str = "accept-packet-preview.yml";

/// Whether a job calls Komizo's preview acceptor, at any pin. Only the exact provider path
/// counts; another letter case is a delegation finding of its own.
fn accepts_preview(job: &Value) -> bool {
    job.get("steps").is_none()
        && job["uses"]
            .as_str()
            .and_then(|action| action.rsplit_once('@'))
            .and_then(|(action, _)| action.strip_prefix(KOMIZO_WORKFLOWS))
            == Some(ACCEPT_PREVIEW)
}

/// The lines a queued caller's `preview.yml` must open with, as Komizo's `QUEUE` spells them.
const PREVIEW_QUEUE: [&str; 3] = [
    "concurrency:",
    "  group: ${{ github.event_name == 'workflow_dispatch' && format('komizo-preview-pr-{0}', inputs.pr) || format('komizo-preview-run-{0}', github.run_id) }}",
    "  cancel-in-progress: false",
];

/// Why a queued caller's `preview.yml` does not open with Komizo's queue, by the line rule of
/// Komizo's `queue_mismatch`. Lines are one-based.
#[derive(Debug, PartialEq, Eq)]
enum QueueFault {
    /// The file contains a byte-order mark, carriage returns, tabs, or another control or line
    /// separator character, named in that order, the last by its first occurrence.
    Bytes { line: usize, found: Vec<String> },
    /// The first line that is neither empty nor a `#` comment does not start the exact block.
    Opening { line: usize },
    /// Another line is indented under the block.
    Extra { line: usize },
}

/// A character Komizo refuses anywhere in a queued caller: a byte-order mark, or one in Unicode
/// category Cc (control, which includes carriage return, tab and NEL), Zl or Zp.
fn refused_character(character: char) -> bool {
    character != '\n'
        && (character == '\u{feff}'
            || character.is_control()
            || matches!(character, '\u{2028}' | '\u{2029}'))
}

fn queue_fault(text: &str) -> Option<QueueFault> {
    if let Some(line) = text
        .split('\n')
        .position(|line| line.contains(refused_character))
    {
        let mut found: Vec<String> = [
            ('\u{feff}', "a byte-order mark"),
            ('\r', "carriage returns"),
            ('\t', "tabs"),
        ]
        .into_iter()
        .filter(|(marker, _)| text.contains(*marker))
        .map(|(_, name)| name.to_owned())
        .collect();
        if let Some(other) = text.chars().find(|character| {
            refused_character(*character) && !matches!(character, '\u{feff}' | '\r' | '\t')
        }) {
            found.push(format!("the character U+{:04X}", u32::from(other)));
        }
        return Some(QueueFault::Bytes {
            line: line + 1,
            found,
        });
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let start = lines
        .iter()
        .position(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap_or(lines.len());
    if lines.get(start..start + PREVIEW_QUEUE.len()) != Some(&PREVIEW_QUEUE[..]) {
        return Some(QueueFault::Opening {
            line: (start + 1).min(lines.len()),
        });
    }
    let after = start + PREVIEW_QUEUE.len();
    for (index, line) in lines.iter().enumerate().skip(after) {
        if !line.is_empty() && !line.starts_with([' ', '#']) {
            break;
        }
        // With control characters refused, Rust's whitespace is Python's `strip` here.
        let content = line.trim();
        if !content.is_empty() && !content.starts_with('#') {
            return Some(QueueFault::Extra { line: index + 1 });
        }
    }
    None
}

/// A queued caller's `preview.yml` must open with Komizo's queue, which Komizo proves by reading
/// the file before it accepts a comment or admits a queued run. Komizo also holds every later
/// top-level line to a strict grammar; that part is left to Komizo.
fn check_preview_queue(check: &mut Check<'_>, path: &str, job: &str) {
    let fault = match delivery_refs::read_capped(&check.root.join(path)) {
        Ok(text) => queue_fault(&text),
        Err(error) => {
            check.report(
                Rule::PreviewQueue,
                path,
                format!("Read preview.yml to check the queue block that job {job} needs: {error}"),
            );
            return;
        }
    };
    let why = format!("Job {job} calls {ACCEPT_PREVIEW}, and Komizo refuses a queued caller");
    match fault {
        None => {}
        Some(QueueFault::Bytes { line, found }) => {
            let found = match found.as_slice() {
                [only] => only.clone(),
                [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
                [] => unreachable!("a byte fault names what it found"),
            };
            check.report_at(
                Rule::PreviewBytes,
                path,
                line,
                format!("Remove {found} from preview.yml, first at this line. {why} whose file contains a byte-order mark, a control character or a line separator"),
            );
        }
        Some(QueueFault::Opening { line }) => check.report_at(
            Rule::PreviewQueue,
            path,
            line,
            format!(
                "Open preview.yml with the queue block: the line \"{}\" at column 0, then \"{}\" and \"{}\", each indented two spaces, with only blank lines and # comment lines before it. {why} without it",
                PREVIEW_QUEUE[0],
                PREVIEW_QUEUE[1].trim_start(),
                PREVIEW_QUEUE[2].trim_start(),
            ),
        ),
        Some(QueueFault::Extra { line }) => check.report_at(
            Rule::PreviewQueue,
            path,
            line,
            format!(
                "Remove this line from the concurrency block that opens preview.yml, which must hold only group and cancel-in-progress, each indented two spaces. {why} whose queue block declares more"
            ),
        ),
    }
}

/// The Komizo script that selects and admits a preview request in the caller's plan job.
const PREVIEW_SELECTION: &str = "actions/scripts/packet_preview.py";
/// The script's file name, which is how a `run` command is recognised as invoking it.
const SELECTION_FILE: &str = "packet_preview.py";

/// The arguments of every invocation of the selection script in a `run` script, one list per
/// invocation. A word invokes it when, without surrounding quotes, it is the file name or a path
/// ending in `/` and the file name. Backslash line continuations are joined, and an invocation's
/// arguments end at a newline, `;`, `|` or `&`.
fn selection_invocations(script: &str) -> Vec<Vec<String>> {
    let joined = script.replace("\\\n", " ");
    let mut invocations = Vec::new();
    for command in joined.split(['\n', ';', '|', '&']) {
        let words: Vec<String> = command
            .split_whitespace()
            .map(|word| word.trim_matches(['"', '\'']).to_owned())
            .collect();
        for (index, word) in words.iter().enumerate() {
            if word == SELECTION_FILE
                || word
                    .strip_suffix(SELECTION_FILE)
                    .is_some_and(|directory| directory.ends_with('/'))
            {
                invocations.push(words[index + 1..].to_vec());
            }
        }
    }
    invocations
}

/// Every invocation of the selection script in a job's steps.
fn job_selections(job: &Value) -> Vec<Vec<String>> {
    job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|step| step["run"].as_str())
        .flat_map(selection_invocations)
        .collect()
}

/// The terms of a condition read as a conjunction, with each term that is itself a parenthesised
/// `&&` chain replaced by its own terms. A term with a top-level `||`, or a negation, stays whole.
/// The shared splitter is left alone, so other rules read conditions as before.
fn flat_conjuncts(tokens: &[Token]) -> Vec<&[Token]> {
    let terms = expression::conjuncts(tokens);
    if terms.len() == 1 {
        return terms;
    }
    terms.into_iter().flat_map(flat_conjuncts).collect()
}

/// Whether a job condition has `github.event_name == 'workflow_dispatch'` as a top-level `&&`
/// term, looking through parenthesised `&&` chains. The condition is tokenized, so text inside a
/// string literal is never a term, and a term under `||` or `!` does not match.
fn runs_only_for_dispatch(job: &Value) -> bool {
    match condition_of(job) {
        Condition::Never => true,
        Condition::Expression(tokens) => flat_conjuncts(&tokens)
            .into_iter()
            .any(|term| expression::compares(term, "github.event_name", "==", "workflow_dispatch")),
        Condition::Unreadable => false,
    }
}

/// Whether an expression reads the `action` input: `inputs.action`, `github.event.inputs.action`
/// or `inputs['action']`, in any letter case.
fn reads_action_input(tokens: &[Token]) -> bool {
    tokens.iter().enumerate().any(|(index, token)| match token {
        Token::Word(word) => {
            let word = word.to_ascii_lowercase();
            ["inputs.action", "github.event.inputs.action"]
                .iter()
                .any(|name| {
                    word == *name
                        || word
                            .strip_prefix(name)
                            .is_some_and(|rest| rest.starts_with('.'))
                })
                || matches!(word.as_str(), "inputs" | "github.event.inputs")
                    && matches!(
                        &tokens[index + 1..],
                        [Token::OpenIndex, Token::Text(key), Token::CloseIndex, ..]
                            if key.eq_ignore_ascii_case("action")
                    )
        }
        _ => false,
    })
}

/// For an expression the tokenizer cannot read: whether its text could name the `action` input.
fn mentions_action_input(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("inputs.action") || text.contains("inputs[")
}

/// Whether a value embeds an expression that reads the `action` input. A bare condition is read
/// whole; any other string is read inside each `${{ }}`.
fn embeds_action_input(value: &Value, bare: bool) -> bool {
    match value {
        Value::String(text) if bare => expression::tokenize(text).map_or_else(
            || mentions_action_input(text),
            |tokens| reads_action_input(&tokens),
        ),
        Value::String(text) => text.split("${{").skip(1).any(|part| {
            let inner = part.split_once("}}").map_or(part, |(inner, _)| inner);
            expression::tokenize(inner).map_or_else(
                || mentions_action_input(inner),
                |tokens| reads_action_input(&tokens),
            )
        }),
        Value::Array(values) => values.iter().any(|value| embeds_action_input(value, false)),
        Value::Object(entries) => entries
            .values()
            .any(|value| embeds_action_input(value, false)),
        _ => false,
    }
}

/// The first job-level key of a job whose value reads the `action` input. The job's and each
/// step's `if` are bare conditions.
fn action_input_key(job: &Value) -> Option<&str> {
    job.as_object()?.iter().find_map(|(key, value)| {
        let reads = match key.as_str() {
            "if" => embeds_action_input(value, true),
            "steps" => value.as_array().into_iter().flatten().any(|step| {
                step.as_object().is_some_and(|step| {
                    step.iter()
                        .any(|(key, value)| embeds_action_input(value, key == "if"))
                })
            }),
            _ => embeds_action_input(value, false),
        };
        reads.then_some(key.as_str())
    })
}

/// The rest of Komizo's queued caller contract. The accept job queues every request as a manual
/// dispatch, so the selection job must run only for those, with `--queued`; and an automatic
/// activation whose preview is no longer wanted becomes a removal in the plan's output while the
/// dispatch input still says `up`, so no later job and no workflow-level `env` may act on the
/// input.
fn check_queued_jobs(
    check: &mut Check<'_>,
    path: &str,
    accept: &str,
    document: &Value,
    jobs: &Map<String, Value>,
) {
    let mut selections = BTreeSet::new();
    for (name, job) in jobs {
        let invocations = job_selections(job);
        if invocations.is_empty() {
            continue;
        }
        selections.insert(name.as_str());
        if !runs_only_for_dispatch(job) {
            let line = check.job_line(path, name, "if");
            check.report_at(
                Rule::PreviewPlan,
                path,
                line,
                format!(
                    "Run job {name} only for manual dispatches: make github.event_name == 'workflow_dispatch' a top-level && term of its if, as in if: github.ref == 'refs/heads/main' && github.event_name == 'workflow_dispatch' && inputs.pr != ''. Job {accept} queues each /preview comment as a dispatch, so {name} on the comment run builds a second time, or fails with --queued"
                ),
            );
        }
        if invocations
            .iter()
            .any(|arguments| !arguments.iter().any(|word| word == "--queued"))
        {
            let line = check.job_line(path, name, "run");
            check.report_at(
                Rule::PreviewPlan,
                path,
                line,
                format!(
                    "Pass --queued to {PREVIEW_SELECTION} in job {name}, as in run: python3 -I -B _packet_actions/{PREVIEW_SELECTION} <application> --queued, in every invocation. Job {accept} queues requests, and without --queued Komizo refuses a queued run once the pull request's head moves"
                ),
            );
        }
    }
    let plan = selections.first().copied().unwrap_or("plan");
    if selections.is_empty() {
        let line = check.job_line(path, accept, "uses");
        check.report_at(
            Rule::PreviewPlan,
            path,
            line,
            format!(
                "No job in preview.yml runs Komizo's preview selection with --queued. Job {accept} queues each /preview comment as a dispatch, so add a plan job with if: github.ref == 'refs/heads/main' && github.event_name == 'workflow_dispatch' && inputs.pr != '' and a step run: python3 -I -B _packet_actions/{PREVIEW_SELECTION} <application> --queued, as in the Komizo README"
            ),
        );
    }
    if let Some(environment) = document.get("env")
        && embeds_action_input(environment, false)
    {
        let line = delivery_refs::read_capped(&check.root.join(path))
            .ok()
            .map_or(1, |source| top_level_env_line(&source));
        check.report_at(
            Rule::PreviewAction,
            path,
            line,
            format!(
                "Remove the read of inputs.action from the top-level env of preview.yml, which every job sees, and read needs.{plan}.outputs.action in the jobs that need it. Job {accept} queues requests, and a queued activation whose preview is no longer wanted becomes a removal in the plan's output while inputs.action still says up"
            ),
        );
    }
    for (name, job) in jobs {
        if selections.contains(name.as_str()) {
            continue;
        }
        if let Some(key) = action_input_key(job) {
            let line = check.job_line(path, name, key);
            check.report_at(
                Rule::PreviewAction,
                path,
                line,
                format!(
                    "Read needs.{plan}.outputs.action instead of inputs.action in job {name}. Job {accept} queues requests, and a queued activation whose preview is no longer wanted becomes a removal in the plan's output while inputs.action still says up"
                ),
            );
        }
    }
}

/// The one-based line of the first entry of the top-level `env` that names the action input,
/// else the line of `env:` itself, else 1.
fn top_level_env_line(source: &str) -> usize {
    let lines: Vec<&str> = source.lines().collect();
    let Some(start) = lines.iter().position(|line| line.starts_with("env:")) else {
        return 1;
    };
    lines[start + 1..]
        .iter()
        .take_while(|line| line.is_empty() || line.starts_with([' ', '#']))
        .position(|line| !line.trim_start().starts_with('#') && mentions_action_input(line))
        .map_or(start + 1, |offset| start + offset + 2)
}

const FIX_DELIVERY_REFS: &str = "Run akros fix delivery-refs to set komizo-ref to the commit pinned in uses, then review the diff.";

/// Workflows whose jobs the check holds to the app workflow contract, including delegation.
pub(crate) const OWNED_WORKFLOWS: &[&str] = &[
    "ci.yml",
    "release.yml",
    "deploy.yml",
    "ops.yml",
    "merge.yml",
    "preview.yml",
];

pub(crate) fn owned_workflow(name: &str) -> bool {
    OWNED_WORKFLOWS.contains(&name)
}

/// Why a Komizo call is rejected before its reference input is compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CallFault {
    /// The provider path differs from the exact form only in letter case.
    Case,
    /// The provider workflow is not a delivery route for this app workflow.
    Route,
    /// The `uses` pin is not a full commit SHA.
    Pin,
}

/// How a job's `uses` relates to the delegation contract, up to its reference input. Both
/// `akros check` and `akros fix delivery-refs` use this, so they agree on what a Komizo call is.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum KomizoCall<'a> {
    /// Not a call to a Komizo provider workflow, so the ordinary job rules apply.
    None,
    /// A Komizo call that the check rejects before it compares `komizo-ref`.
    Invalid {
        fault: CallFault,
        key: &'static str,
        message: String,
    },
    /// A call whose `komizo-ref` the check compares with `pin`.
    Compared {
        provider: &'a str,
        pin: &'a str,
        events: &'static [&'static str],
    },
}

pub(crate) fn komizo_call<'a>(workflow: &str, name: &str, job: &'a Value) -> KomizoCall<'a> {
    let Some((action, pin)) = job["uses"]
        .as_str()
        .and_then(|action| action.rsplit_once('@'))
    else {
        return KomizoCall::None;
    };
    let Some(prefix) = action
        .get(..KOMIZO_WORKFLOWS.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(KOMIZO_WORKFLOWS))
    else {
        return KomizoCall::None;
    };
    // A job with steps is not a workflow call at all, so its ordinary job findings stand.
    if job.get("steps").is_some() {
        return KomizoCall::None;
    }
    let provider = &action[KOMIZO_WORKFLOWS.len()..];
    let invalid = |fault, key, message| KomizoCall::Invalid {
        fault,
        key,
        message,
    };
    if prefix != KOMIZO_WORKFLOWS {
        return invalid(
            CallFault::Case,
            "uses",
            format!(
                "Write uses in job {name} as {KOMIZO_WORKFLOWS}{provider}@{pin}. Akros matches the provider path exactly"
            ),
        );
    }
    if action == proof::NOTIFY && workflow != "deploy.yml" {
        return invalid(
            CallFault::Route,
            "uses",
            format!("Call the terminal Komizo notification in deploy.yml for job {name}"),
        );
    }
    let events = DELIVERY_ROUTES
        .iter()
        .find(|(file, providers, _)| *file == workflow && providers.contains(&provider))
        .map(|(_, _, events)| *events)
        .or((action == proof::NOTIFY).then_some(DEPLOY_EVENTS));
    let Some(events) = events else {
        let known: Vec<_> = DELIVERY_ROUTES
            .iter()
            .filter(|(_, providers, _)| providers.contains(&provider))
            .map(|(file, _, _)| *file)
            .collect();
        let message = if known.is_empty() {
            let allowed = DELIVERY_ROUTES
                .iter()
                .find(|(file, _, _)| *file == workflow)
                .map_or_else(
                    || {
                        "none, because only deploy.yml, preview.yml and ops.yml delegate delivery"
                            .to_owned()
                    },
                    |(_, providers, _)| providers.join(", "),
                );
            format!(
                "Job {name} calls unknown Komizo provider workflow {provider}. {workflow} may call: {allowed}"
            )
        } else {
            format!(
                "Job {name} calls Komizo provider workflow {provider}, which belongs in {}, not {workflow}",
                known.join(" or ")
            )
        };
        return invalid(CallFault::Route, "uses", message);
    };
    if !is_commit_sha(pin) {
        return invalid(
            CallFault::Pin,
            "uses",
            format!(
                "Pin {action} in job {name} to a full commit SHA, not {pin}, and pass the same SHA as komizo-ref"
            ),
        );
    }
    KomizoCall::Compared {
        provider,
        pin,
        events,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Delegation {
    /// The job hands delivery to a pinned Komizo workflow.
    Delegates,
    /// The job calls the notification whose terminal position is checked with the Deploy graph.
    TerminalNotification,
    /// The job does not call a Komizo workflow, so the ordinary job rules apply.
    Other,
    /// The job calls a Komizo workflow but breaks the delegation contract.
    Rejected(Rejection),
}

#[derive(Debug, PartialEq, Eq)]
struct Rejection {
    message: String,
    /// The job key whose line the finding points to.
    key: &'static str,
    /// The pinned commit, when the only fault is a literal `komizo-ref` with another value.
    /// The finding then names the fix command if that command can align the file.
    stale: Option<String>,
    cause: DeliveryCause,
}

fn rejected(cause: DeliveryCause, key: &'static str, message: String) -> Delegation {
    Delegation::Rejected(Rejection {
        message,
        key,
        stale: None,
        cause,
    })
}

fn delivery_delegation(
    workflow: &str,
    name: &str,
    job: &Value,
    triggers: &BTreeSet<&str>,
) -> Delegation {
    let (provider, pin, events) = match komizo_call(workflow, name, job) {
        KomizoCall::None => return Delegation::Other,
        KomizoCall::Invalid {
            fault,
            key,
            message,
        } => {
            let cause = match fault {
                CallFault::Case => DeliveryCause::Case,
                CallFault::Route => DeliveryCause::Route,
                CallFault::Pin => DeliveryCause::Pin,
            };
            return rejected(cause, key, message);
        }
        KomizoCall::Compared {
            provider,
            pin,
            events,
        } => (provider, pin, events),
    };
    match job.pointer("/with/komizo-ref") {
        None => {
            return rejected(
                DeliveryCause::MissingRef,
                "uses",
                format!(
                    "Job {name} must pass with: komizo-ref: {pin}, the workflow commit pinned in uses. Add it by hand"
                ),
            );
        }
        Some(Value::String(reference)) if reference == pin => {}
        Some(Value::String(reference)) if reference.contains("${{") => {
            return rejected(
                DeliveryCause::NonLiteralRef,
                "komizo-ref",
                format!(
                    "komizo-ref in job {name} is an expression. Replace it by hand with the pinned workflow commit {pin}"
                ),
            );
        }
        Some(Value::String(reference)) => {
            return Delegation::Rejected(Rejection {
                message: format!(
                    "komizo-ref {reference} in job {name} must equal the pinned workflow commit {pin}"
                ),
                key: "komizo-ref",
                stale: Some(pin.to_owned()),
                cause: DeliveryCause::StaleRef,
            });
        }
        Some(reference) => {
            return rejected(
                DeliveryCause::NonLiteralRef,
                "komizo-ref",
                format!(
                    "komizo-ref in job {name} must be the string {pin}, the pinned workflow commit, not {reference}. Set it by hand"
                ),
            );
        }
    }
    if job.get("runs-on").is_some() {
        return rejected(
            DeliveryCause::RunsOn,
            "runs-on",
            format!("Remove runs-on from job {name}. The Komizo workflow chooses its runner"),
        );
    }
    if let Some(event) = triggers.iter().find(|event| !events.contains(event)) {
        return rejected(
            DeliveryCause::Trigger,
            "uses",
            format!(
                "Remove the {event} trigger from {workflow}. Job {name} delegates to {provider}, which runs only on {}",
                events.join(", ")
            ),
        );
    }
    if proof::calls_notification(job) {
        Delegation::TerminalNotification
    } else {
        Delegation::Delegates
    }
}

fn delegates_ci(workflow: &str, job: &Value) -> bool {
    workflow == "release.yml"
        && job["uses"].as_str() == Some("./.github/workflows/ci.yml")
        && job.get("steps").is_none()
        && job.get("runs-on").is_none()
}

fn aggregates_ci(workflow: &str, job: &Value, steps: &[Value]) -> bool {
    workflow == "ci.yml"
        && job.get("environment").is_none()
        && job.get("uses").is_none()
        && job["permissions"].as_object().is_some_and(Map::is_empty)
        && match &job["needs"] {
            Value::String(name) => !name.is_empty(),
            Value::Array(names) => !names.is_empty() && names.iter().all(Value::is_string),
            _ => false,
        }
        && !steps.is_empty()
        && steps
            .iter()
            .all(|step| step["run"].is_string() && step.get("uses").is_none())
}

fn checkout_is_safe(step: &Value) -> bool {
    step.get("uses")
        .and_then(Value::as_str)
        .is_some_and(|action| action.starts_with("actions/checkout@"))
        && step
            .pointer("/with/persist-credentials")
            .and_then(Value::as_bool)
            == Some(false)
}

fn valid_permissions(
    workflow: &str,
    accept: bool,
    permissions: &Map<String, Value>,
    triggers: &BTreeSet<&str>,
    follow_up: bool,
) -> bool {
    permissions.iter().all(|(key, value)| {
        let Some(scope) = value.as_str() else {
            return false;
        };
        if scope == "none" {
            return true;
        }
        if triggers.contains("pull_request") && scope == "write" {
            return false;
        }
        match workflow {
            "ci.yml" => key == "contents" && scope == "read",
            "merge.yml" => match key.as_str() {
                "actions" | "contents" | "issues" | "pull-requests" => {
                    matches!(scope, "read" | "write")
                }
                "checks" | "statuses" => scope == "read",
                _ => false,
            },
            // The accept job labels the pull request and dispatches preview.yml, and gets
            // nothing else.
            "preview.yml" if accept => match key.as_str() {
                "actions" | "issues" => matches!(scope, "read" | "write"),
                "contents" | "pull-requests" => scope == "read",
                _ => false,
            },
            "preview.yml" if key == "pull-requests" => scope == "read",
            "deploy.yml" if follow_up && key == "issues" => matches!(scope, "read" | "write"),
            "release.yml" | "deploy.yml" | "ops.yml" | "preview.yml" => {
                matches!(
                    key.as_str(),
                    "contents" | "actions" | "id-token" | "attestations" | "packages"
                ) && matches!(scope, "read" | "write")
            }
            _ => matches!(scope, "read" | "write"),
        }
    })
}

fn check_use(check: &mut Check<'_>, path: &str, reference: &str) {
    if reference.starts_with("./") {
        return;
    }
    let valid = reference.rsplit_once('@').is_some_and(|(action, pin)| {
        is_commit_sha(pin)
            || ((action.starts_with("actions/") || action.starts_with("github/"))
                && pin.strip_prefix('v').is_some_and(|major| {
                    !major.is_empty() && major.bytes().all(|digit| digit.is_ascii_digit())
                }))
    });
    if !valid {
        check.report(
            Rule::Sha,
            path,
            format!("Use a GitHub major tag or a full commit SHA for {reference}"),
        );
    }
}

fn calls_configuration_workflow(job: &Value) -> bool {
    job["uses"]
        .as_str()
        .and_then(|reference| {
            reference.strip_prefix("nicodes/akros/.github/workflows/check-configuration.yml@")
        })
        .is_some_and(is_commit_sha)
}

fn references_akros_in_workflow(document: &Value) -> bool {
    let Some(entries) = document.as_object() else {
        return references_akros(document);
    };
    entries.iter().any(|(key, value)| {
        if key == "jobs"
            && let Some(jobs) = value.as_object()
        {
            return jobs.iter().any(|(name, job)| {
                if let Some(fields) = job.as_object()
                    && calls_configuration_workflow(job)
                {
                    return fields
                        .iter()
                        .any(|(key, value)| key != "uses" && akros_reference_entry(key, value));
                }
                akros_reference_entry(name, job)
            });
        }
        akros_reference_entry(key, value)
    })
}

fn references_akros(document: &Value) -> bool {
    match document {
        Value::Object(object) => object
            .iter()
            .any(|(key, value)| akros_reference_entry(key, value)),
        Value::Array(values) => values.iter().any(references_akros),
        _ => false,
    }
}

fn akros_reference_entry(key: &str, value: &Value) -> bool {
    (key == "uses"
        && value
            .as_str()
            .is_some_and(|reference| reference.to_ascii_lowercase().starts_with("nicodes/akros/")))
        || references_akros(value)
}

fn check_secrets(
    check: &mut Check<'_>,
    path: &str,
    workflow: &str,
    name: &str,
    job: &Value,
    pull_request: bool,
    reusable: bool,
) {
    let named_allowed = !calls_configuration_workflow(job)
        && !pull_request
        && (matches!(
            workflow,
            "release.yml" | "deploy.yml" | "ops.yml" | "preview.yml"
        ) || reusable);
    if secret_reference(job, named_allowed) {
        check.report(
            Rule::Secrets,
            path,
            format!("Keep secrets scoped and explicitly named in {name}"),
        );
    }
}

fn secret_reference(node: &Value, named_allowed: bool) -> bool {
    match node {
        Value::Object(object) => object.iter().any(|(key, value)| {
            (key == "secrets" && (!named_allowed || value.as_str() == Some("inherit")))
                || (key == "if"
                    && value.as_str().is_some_and(|expression| {
                        !expression.contains("${{") && secret_expression(expression, named_allowed)
                    }))
                || secret_reference(value, named_allowed)
        }),
        Value::Array(values) => values
            .iter()
            .any(|value| secret_reference(value, named_allowed)),
        Value::String(value) => value
            .split("${{")
            .skip(1)
            .any(|expression| secret_expression(expression, named_allowed)),
        _ => false,
    }
}

fn secret_expression(expression: &str, named_allowed: bool) -> bool {
    let bytes = expression.as_bytes();
    let mut position = 0;
    let mut previous = None;
    let mut quoted = false;
    while let Some(&byte) = bytes.get(position) {
        if byte == b'\'' {
            quoted = !quoted;
            position += 1;
            continue;
        }
        if !quoted && bytes[position..].starts_with(b"}}") {
            break;
        }
        if quoted || byte.is_ascii_whitespace() {
            position += 1;
            continue;
        }
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
            let start = position;
            let length = bytes[start..]
                .iter()
                .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                .count();
            position += length;
            if previous != Some(b'.') && bytes[start..position].eq_ignore_ascii_case(b"secrets") {
                let next = expression[position..].trim_start();
                if !named_allowed
                    || next
                        .strip_prefix('.')
                        .and_then(|name| name.trim_start().bytes().next())
                        .is_none_or(|first| !first.is_ascii_alphabetic() && first != b'_')
                {
                    return true;
                }
            }
        } else {
            position += 1;
        }
        previous = Some(byte);
    }
    false
}

fn check_runners(
    check: &mut Check<'_>,
    path: &str,
    name: &str,
    job: &Value,
    triggers: &BTreeSet<&str>,
) {
    let Some(runner) = job.get("runs-on") else {
        return;
    };
    let labels = runner
        .as_str()
        .and_then(|runner| {
            if let Some(field) = runner
                .strip_prefix("${{")
                .and_then(|expr| expr.strip_suffix("}}"))
                .and_then(|expr| expr.trim().strip_prefix("matrix."))
            {
                matrix_values(&job["strategy"]["matrix"], field)
            } else {
                Some(vec![runner])
            }
        })
        .unwrap_or_default();
    let flex = labels.iter().any(|label| label.ends_with(FLEX));
    let flex_allowed = !triggers.is_empty()
        && triggers
            .iter()
            .all(|event| matches!(*event, "schedule" | "workflow_dispatch"));
    let message = if flex && !flex_allowed {
        format!(
            "Remove {FLEX} from {name}: flex runners can start up to 24 hours late and are allowed only when every trigger is schedule or workflow_dispatch"
        )
    } else if labels.is_empty() || !labels.iter().all(|label| allowed_runner(check, label)) {
        format!("Set {name} to an allowed runner and opt in to Blacksmith where installed")
    } else {
        return;
    };
    check.report_scoped(Rule::Runners, path, 1, Some(Scope::Job(name)), message);
}

fn grants_write(permissions: &Value) -> bool {
    permissions == "write-all"
        || permissions
            .as_object()
            .is_some_and(|scopes| scopes.values().any(|scope| scope == "write"))
}

fn allowed_runner(check: &Check<'_>, runner: &str) -> bool {
    PUBLIC_RUNNERS.contains(&runner)
        || check.config.check.blacksmith
            && (BLACKSMITH_RUNNERS.contains(&runner)
                || runner.strip_suffix(FLEX).is_some_and(|base| {
                    base.ends_with("-2404") && BLACKSMITH_RUNNERS.contains(&base)
                }))
}

fn matrix_values<'a>(matrix: &'a Value, field: &str) -> Option<Vec<&'a str>> {
    let mut labels = Vec::new();
    if let Some(values) = matrix.get(field).and_then(Value::as_array) {
        for value in values {
            labels.push(value.as_str()?);
        }
    }
    if let Some(include) = matrix.get("include").and_then(Value::as_array) {
        for entry in include {
            if let Some(value) = entry.get(field) {
                labels.push(value.as_str()?);
            }
        }
    }
    Some(labels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PIN: &str = "f9aaa401b16055648cd2c92c620af7376b91e190";
    const STALE: &str = "13d3902afee594cac69f8a7a5a61980a6e2894a3";

    fn delegates(workflow: &str, job: &Value, triggers: &BTreeSet<&str>) -> bool {
        delivery_delegation(workflow, "publish", job, triggers) == Delegation::Delegates
    }

    fn rejection(workflow: &str, job: &Value, triggers: &[&str]) -> Rejection {
        match delivery_delegation(
            workflow,
            "publish",
            job,
            &triggers.iter().copied().collect(),
        ) {
            Delegation::Rejected(rejection) => rejection,
            other => panic!("expected a rejection, got {other:?}"),
        }
    }

    fn call(provider: &str, with: Value) -> Value {
        json!({
            "uses": format!("nicodes/komizo/.github/workflows/{provider}@{PIN}"),
            "with": with,
        })
    }

    #[test]
    fn preview_packet_routes_admit_only_pinned_providers_and_read_only_pr_scope() {
        let pin = PIN;
        let events = BTreeSet::from(["issue_comment", "workflow_dispatch"]);
        let declaration = json!({
            "uses": format!("nicodes/komizo/.github/workflows/publish-preview-packet.yml@{pin}"),
            "with": {"komizo-ref": pin},
        });
        assert!(delegates("preview.yml", &declaration, &events));
        assert!(!delegates("deploy.yml", &declaration, &events));
        assert!(!delegates(
            "preview.yml",
            &declaration,
            &BTreeSet::from(["pull_request_target"]),
        ));
        let read = json!({"pull-requests": "read"});
        let write = json!({"pull-requests": "write"});
        assert!(valid_permissions(
            "preview.yml",
            false,
            read.as_object().unwrap(),
            &events,
            false,
        ));
        assert!(!valid_permissions(
            "preview.yml",
            false,
            write.as_object().unwrap(),
            &events,
            false,
        ));
    }

    #[test]
    fn mismatched_komizo_ref_names_both_commits_and_the_fix_command() {
        let job = call("deploy-packet.yml", json!({"komizo-ref": STALE}));
        let rejection = rejection("deploy.yml", &job, &["push"]);
        assert_eq!(
            rejection.message,
            format!(
                "komizo-ref {STALE} in job publish must equal the pinned workflow commit {PIN}"
            )
        );
        assert_eq!(rejection.key, "komizo-ref");
        assert_eq!(rejection.stale.as_deref(), Some(PIN));
    }

    #[test]
    fn non_literal_komizo_refs_ask_for_a_manual_change() {
        for (value, message) in [
            (
                json!("${{ inputs.ref }}"),
                "is an expression. Replace it by hand",
            ),
            (json!(null), "must be the string"),
            (json!(12345), "must be the string"),
        ] {
            let job = call("deploy-packet.yml", json!({"komizo-ref": value}));
            let rejection = rejection("deploy.yml", &job, &["push"]);
            assert!(rejection.message.contains(message), "{rejection:?}");
            assert!(rejection.stale.is_none());
        }
    }

    #[test]
    fn provider_path_case_is_one_definition_for_check_and_fix() {
        let job = json!({
            "uses": format!("Nicodes/Komizo/.github/workflows/deploy-packet.yml@{PIN}"),
            "with": {"komizo-ref": PIN},
        });
        let rejection = rejection("deploy.yml", &job, &["push"]);
        assert!(
            rejection
                .message
                .contains("matches the provider path exactly")
        );
        assert!(matches!(
            komizo_call("deploy.yml", "publish", &job),
            KomizoCall::Invalid {
                fault: CallFault::Case,
                ..
            }
        ));
    }

    #[test]
    fn missing_komizo_ref_names_the_value_to_pass() {
        let rejection = rejection(
            "deploy.yml",
            &call("publish-packet.yml", json!({})),
            &["push"],
        );
        assert_eq!(
            rejection.message,
            format!(
                "Job publish must pass with: komizo-ref: {PIN}, the workflow commit pinned in uses. Add it by hand"
            )
        );
        assert_eq!(rejection.key, "uses");
    }

    #[test]
    fn unknown_or_misplaced_provider_workflows_are_named() {
        let with = json!({"komizo-ref": PIN});
        let unknown = rejection(
            "deploy.yml",
            &call("deploy-packets.yml", with.clone()),
            &["push"],
        );
        assert_eq!(
            unknown.message,
            "Job publish calls unknown Komizo provider workflow deploy-packets.yml. deploy.yml may call: attest-packet-private.yml, publish-packet.yml, deploy-packet.yml"
        );
        assert!(unknown.stale.is_none());
        let misplaced = rejection(
            "deploy.yml",
            &call("operations-packet.yml", with.clone()),
            &["push"],
        );
        assert!(
            misplaced
                .message
                .contains("belongs in ops.yml, not deploy.yml"),
            "{misplaced:?}"
        );
        let trigger = rejection(
            "deploy.yml",
            &call("deploy-packet.yml", with),
            &["push", "pull_request"],
        );
        assert!(
            trigger
                .message
                .starts_with("Remove the pull_request trigger"),
            "{trigger:?}"
        );
    }

    #[test]
    fn jobs_with_steps_and_other_calls_keep_the_ordinary_rules() {
        let mut job = call("deploy-packet.yml", json!({"komizo-ref": STALE}));
        job["steps"] = json!([]);
        let triggers = BTreeSet::from(["push"]);
        assert_eq!(
            delivery_delegation("deploy.yml", "publish", &job, &triggers),
            Delegation::Other
        );
        let local = json!({"uses": "./.github/workflows/ci.yml"});
        assert_eq!(
            delivery_delegation("deploy.yml", "publish", &local, &triggers),
            Delegation::Other
        );
    }

    #[test]
    fn preview_acceptor_is_a_preview_route_with_its_own_permissions() {
        let job = call(
            ACCEPT_PREVIEW,
            json!({"komizo-ref": PIN, "application": "mailroom"}),
        );
        let events = BTreeSet::from(["issue_comment", "workflow_dispatch", "workflow_run"]);
        assert!(accepts_preview(&job));
        assert!(delegates("preview.yml", &job, &events));
        let misplaced = rejection("deploy.yml", &job, &["push"]);
        assert!(
            misplaced.message.contains(
                "accept-packet-preview.yml, which belongs in preview.yml, not deploy.yml"
            ),
            "{misplaced:?}"
        );
        let mut stepped = job.clone();
        stepped["steps"] = json!([]);
        let cased =
            json!({"uses": format!("Nicodes/Komizo/.github/workflows/{ACCEPT_PREVIEW}@{PIN}")});
        let other = call("dispatch-packet-preview.yml", json!({"komizo-ref": PIN}));
        for job in [&stepped, &cased, &other] {
            assert!(!accepts_preview(job), "{job}");
        }

        let allowed = |accept: bool, permissions: Value| {
            valid_permissions(
                "preview.yml",
                accept,
                permissions.as_object().unwrap(),
                &events,
                false,
            )
        };
        let exact = json!({
            "actions": "write", "contents": "read", "issues": "write", "pull-requests": "read",
        });
        assert!(allowed(true, exact.clone()));
        assert!(allowed(true, json!({"actions": "read", "issues": "none"})));
        // Any other job in preview.yml keeps the earlier rule.
        assert!(!allowed(false, exact.clone()));
        assert!(!allowed(false, json!({"issues": "write"})));
        assert!(allowed(
            false,
            json!({"actions": "write", "packages": "write"})
        ));
        for (key, scope) in [
            ("contents", "write"),
            ("pull-requests", "write"),
            ("id-token", "write"),
            ("packages", "read"),
            ("checks", "read"),
            ("actions", "admin"),
        ] {
            let mut broader = exact.clone();
            broader[key] = json!(scope);
            assert!(!allowed(true, broader), "{key}: {scope}");
        }
        assert!(!valid_permissions(
            "deploy.yml",
            false,
            json!({"issues": "write"}).as_object().unwrap(),
            &BTreeSet::from(["push"]),
            false,
        ));
    }

    const QUEUE: &str = "concurrency:\n  group: ${{ github.event_name == 'workflow_dispatch' && format('komizo-preview-pr-{0}', inputs.pr) || format('komizo-preview-run-{0}', github.run_id) }}\n  cancel-in-progress: false\n";

    #[test]
    fn queue_block_follows_komizo_line_rule() {
        let rest = "\nname: Preview\n'on':\n  issue_comment:\n";
        for text in [
            format!("{QUEUE}{rest}"),
            format!("# Preview\n\n#\n{QUEUE}  # a comment\n\n   \n#x\n{rest}"),
            QUEUE.trim_end().to_owned(),
        ] {
            assert_eq!(queue_fault(&text), None, "{text}");
        }
        for (text, fault) in [
            (
                format!("name: Preview\n{QUEUE}"),
                QueueFault::Opening { line: 1 },
            ),
            // Only an empty line or one that starts with # may come first.
            (format!(" \n{QUEUE}"), QueueFault::Opening { line: 1 }),
            (
                format!("  # indented\n{QUEUE}"),
                QueueFault::Opening { line: 1 },
            ),
            (
                format!("# a\n\n{}", QUEUE.replace("false", "true")),
                QueueFault::Opening { line: 3 },
            ),
            (
                QUEUE.replace("false\n", "false \n"),
                QueueFault::Opening { line: 1 },
            ),
            (
                QUEUE.replace("  group", "    group"),
                QueueFault::Opening { line: 1 },
            ),
            (
                QUEUE.replacen("\n", "\n\n", 1),
                QueueFault::Opening { line: 1 },
            ),
            (
                "# only comments\n".to_owned(),
                QueueFault::Opening { line: 2 },
            ),
            (String::new(), QueueFault::Opening { line: 1 }),
            (
                format!("{QUEUE}  queue: extra\n{rest}"),
                QueueFault::Extra { line: 4 },
            ),
            (
                format!("{QUEUE}\n# note\n    nested: true\n"),
                QueueFault::Extra { line: 6 },
            ),
            (
                format!("\u{feff}{QUEUE}"),
                QueueFault::Bytes {
                    line: 1,
                    found: vec!["a byte-order mark".to_owned()],
                },
            ),
            (
                format!("{QUEUE}{rest}").replace('\n', "\r\n"),
                QueueFault::Bytes {
                    line: 1,
                    found: vec!["carriage returns".to_owned()],
                },
            ),
            (
                format!("{QUEUE}jobs:\n\taccept: {{}}\n\u{feff}\n"),
                QueueFault::Bytes {
                    line: 5,
                    found: vec!["a byte-order mark".to_owned(), "tabs".to_owned()],
                },
            ),
            (
                format!("{QUEUE}name: Preview\u{85}x\n\u{2028}\n\u{0}\n"),
                QueueFault::Bytes {
                    line: 4,
                    found: vec!["the character U+0085".to_owned()],
                },
            ),
            (
                format!("{QUEUE}# \u{2029}\n"),
                QueueFault::Bytes {
                    line: 4,
                    found: vec!["the character U+2029".to_owned()],
                },
            ),
        ] {
            assert_eq!(queue_fault(&text), Some(fault), "{text:?}");
        }
        // A top-level line ends the block; Komizo's later grammar is not Akros's to repeat.
        assert_eq!(queue_fault(&format!("{QUEUE}run-name: \"quoted\"\n")), None);
    }

    #[test]
    fn queued_plan_terms_are_read_as_expressions() {
        let job = |condition: &str| json!({"if": condition});
        for condition in [
            "github.event_name == 'workflow_dispatch'",
            "${{ github.ref == 'refs/heads/main' && (GITHUB.EVENT_NAME == 'workflow_dispatch') }}",
            "'workflow_dispatch' == github.event_name && inputs.pr != ''",
        ] {
            assert!(runs_only_for_dispatch(&job(condition)), "{condition}");
        }
        for condition in [
            "a || github.event_name == 'workflow_dispatch'",
            "(a || github.event_name == 'workflow_dispatch') && b",
            "github.event_name != 'workflow_dispatch'",
            "a == 'github.event_name == ''workflow_dispatch'''",
            "${{ github.event_name == 'workflow_dispatch' }} && b",
        ] {
            assert!(!runs_only_for_dispatch(&job(condition)), "{condition}");
        }
        assert!(!runs_only_for_dispatch(&json!({})));
        assert!(runs_only_for_dispatch(&json!({"if": false})));

        for (script, invocations) in [
            (
                "python3 -I -B _packet_actions/actions/scripts/packet_preview.py app --queued",
                vec![vec!["app", "--queued"]],
            ),
            (
                "python3 -I -B \"_packet_actions/actions/scripts/packet_preview.py\" app",
                vec![vec!["app"]],
            ),
            (
                "python3 '_packet_actions/actions/scripts/packet_preview.py' app '--queued'",
                vec![vec!["app", "--queued"]],
            ),
            (
                "cd _packet_actions/actions/scripts && python3 packet_preview.py app --queued",
                vec![vec!["app", "--queued"]],
            ),
            (
                "python3 x/actions/scripts/packet_preview.py \\\n  app \\\n  --queued\necho done",
                vec![vec!["app", "--queued"]],
            ),
            (
                "python3 actions/scripts/packet_preview.py app; echo --queued",
                vec![vec!["app"]],
            ),
            (
                "python3 a/packet_preview.py app --queued\npython3 a/packet_preview.py app",
                vec![vec!["app", "--queued"], vec!["app"]],
            ),
            (
                "python3 actions/scripts/packet_preview_accept.py app",
                vec![],
            ),
            (
                "python3 actions/scripts/packet_preview_signal.py app",
                vec![],
            ),
            ("echo actions/scripts/packet_preview.pyc", vec![]),
            ("python3 actions/scripts/my_packet_preview.py app", vec![]),
            ("python3 my_packet_preview.py app", vec![]),
        ] {
            assert_eq!(selection_invocations(script), invocations, "{script}");
        }
        for condition in [
            "github.ref == 'refs/heads/main' && (github.event_name == 'workflow_dispatch' && inputs.pr != '')",
            "(github.ref == 'refs/heads/main' && (inputs.pr != '' && (github.event_name == 'workflow_dispatch')))",
        ] {
            assert!(runs_only_for_dispatch(&job(condition)), "{condition}");
        }
        for condition in [
            "a && (b || github.event_name == 'workflow_dispatch')",
            "a && !(github.event_name == 'workflow_dispatch' && b)",
            "!(github.event_name != 'workflow_dispatch')",
        ] {
            assert!(!runs_only_for_dispatch(&job(condition)), "{condition}");
        }
        assert_eq!(
            top_level_env_line(
                "name: x\nenv:\n  # inputs.action\n  A: b\n  ACTION: ${{ inputs.action }}\njobs: {}\n"
            ),
            5
        );
        assert_eq!(
            top_level_env_line("env: {ACTION: '${{ inputs.action }}'}\n"),
            1
        );

        let reads = |text: &str| reads_action_input(&expression::tokenize(text).unwrap());
        for text in [
            "inputs.action",
            "INPUTS.Action == 'up'",
            "github.event.inputs.action",
            "inputs['action']",
            "format('{0}', inputs.action.x)",
        ] {
            assert!(reads(text), "{text}");
        }
        for text in [
            "inputs.actions",
            "needs.plan.outputs.action",
            "'inputs.action'",
            "inputs['pr']",
            "steps.inputs.action",
        ] {
            assert!(!reads(text), "{text}");
        }
    }
}
