#![forbid(unsafe_code)]

pub mod delivery_refs;
mod dependency_paths;
mod documentation;
mod inspection;
mod mise_pypi;
mod source;
mod stack;
mod tasks;
mod trusted;
pub use inspection::inspect;
pub use stack::test_plan;
mod workflow;

use akros_config::{CONFIG_PATH, Config, PIN_PATH, Pin, Rule, read_yaml};
use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub rule: Rule,
    pub severity: Severity,
    pub path: String,
    pub line: usize,
    pub message: String,
    /// A concrete next step for this finding, in place of the rule's general fix.
    hint: Option<&'static str>,
    /// Why a job that calls a Komizo workflow breaks the delegation contract.
    delivery: Option<DeliveryCause>,
}

/// The cause of a finding about a job that calls a Komizo delivery workflow. Only
/// [`DeliveryCause::StaleRef`] is something `akros fix delivery-refs` can change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryCause {
    /// `komizo-ref` is a literal other than the pinned commit.
    StaleRef,
    /// `komizo-ref` is missing.
    MissingRef,
    /// `komizo-ref` is an expression or not a string.
    NonLiteralRef,
    /// The `uses` pin is not a full commit SHA.
    Pin,
    /// The provider path differs from the exact form only in letter case.
    Case,
    /// The provider workflow is unknown or belongs in another app workflow.
    Route,
    /// The delegated job sets `runs-on`.
    RunsOn,
    /// The app workflow has a trigger that the delivery route does not allow.
    Trigger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} {} {}:{}: {} (fix: {})",
            self.severity.as_str(),
            self.rule.id(),
            self.path,
            self.line,
            self.message,
            self.fix()
        )
    }
}

impl Finding {
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "rule": self.rule.id(), "severity": self.severity.as_str(), "path": self.path,
            "line": self.line, "message": self.message, "fix": self.fix()
        })
    }

    /// The delegation cause, when this finding is about a job that calls a Komizo workflow.
    pub fn delivery_cause(&self) -> Option<DeliveryCause> {
        self.delivery
    }

    pub fn fix(&self) -> &'static str {
        self.hint
            .unwrap_or_else(|| explain(self.rule.id()).expect("every check rule has a fix"))
    }

    pub fn annotation(&self) -> String {
        let path = annotation_escape(&self.path)
            .replace(':', "%3A")
            .replace(',', "%2C");
        format!(
            "::{} file={path},line={},title={}::{}",
            self.severity.as_str(),
            self.line,
            self.rule.id(),
            annotation_escape(&format!("{} (fix: {})", self.message, self.fix()))
        )
    }
}

fn annotation_escape(value: &str) -> String {
    value
        .replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

pub fn find_root(start: &Path) -> Option<&Path> {
    start
        .ancestors()
        .find(|ancestor| ancestor.join(CONFIG_PATH).is_file())
}

pub fn explain(id: &str) -> Option<&'static str> {
    let rules = [
        (
            Rule::Tasks,
            "Define the documented Mise tasks and have test invoke every ordinary test group.",
        ),
        (
            Rule::Help,
            "Use a single literal printf or echo command so help works offline.",
        ),
        (
            Rule::NoBuild,
            "Put dependency installation and product builds in the setup and build tasks.",
        ),
        (
            Rule::NoEmpty,
            "Provide real task commands and keep product tests in tests/.",
        ),
        (
            Rule::Pin,
            "Forward the standard inputs through one exact, release-tagged Akros SHA pin.",
        ),
        (
            Rule::NoReuse,
            "Call ./.akros from app workflow steps. A job can call nicodes/akros/.github/workflows/check-configuration.yml at a full commit SHA with contents: read and no secrets.",
        ),
        (
            Rule::Sha,
            "Pin remote actions by full commit SHA. GitHub-owned actions also accept major tags.",
        ),
        (
            Rule::Permissions,
            "Set workflow-level permissions to {} and grant only the scopes needed by each job.",
        ),
        (
            Rule::Secrets,
            "Keep named secrets in the applicable privileged workflow jobs and keep PR CI read-only.",
        ),
        (
            Rule::PullRequestTarget,
            "Run PR validation on pull_request without privileged access.",
        ),
        (
            Rule::Refs,
            "Make privileged jobs check out the current repository's trusted source.",
        ),
        (
            Rule::Checkout,
            "Begin app workflow jobs with a credential-free checkout.",
        ),
        (
            Rule::Structure,
            "Keep the stack's required workflows. For Deploy main proof, configure delivery, run unconditional setup, build and full tests in a read-only job on main, and require that job's success for delivery. A local follow-up may run on failure with only read or issues-write permissions, without creating a deployment or gating delivery. The pinned Komizo notification is a terminal Deploy job. Give it contents: read and pass the tested delivery jobs' results, github.sha and the same pinned Komizo source. Watch Deploy by name alongside ci in merge.yml.",
        ),
        (
            Rule::Runners,
            "Use an allowed hosted runner or opt in with [check] blacksmith = true. Blacksmith allows blacksmith-4vcpu-ubuntu-2204, blacksmith-2vcpu-ubuntu-2404 and blacksmith-4vcpu-ubuntu-2404. Append ;scheduling=flex to a 2404 label only when all workflow triggers are schedule or workflow_dispatch: jobs may start up to 24 hours late. With actionlint, list the exact labels under self-hosted-runner.labels in .github/actionlint.yaml.",
        ),
        (
            Rule::Dependabot,
            "Update GitHub Actions daily, group Akros separately, and enable the manifest ecosystems in use.",
        ),
        (
            Rule::Dispatch,
            "Declare a string source input in the workflows dispatched for final-source validation and delivery. With merge.validate_stale, ci.yml still needs string source, pr and head inputs for proposed merge validation.",
        ),
        (Rule::Parse, "Correct the workflow YAML syntax."),
        (
            Rule::DependabotPaths,
            "Point each update at a manifest directory and give each lockfile one update owner. Regenerate Mise-owned locks with mise lock.",
        ),
        (
            Rule::Images,
            "Use official upstream images pinned by digest.",
        ),
        (
            Rule::Zero,
            "Remove legacy provider references from tracked and unignored source.",
        ),
        (
            Rule::Mise,
            "Declare the GitHub CLI in Mise and lock the configured tools.",
        ),
        (
            Rule::MiseVersion,
            "Update mise.lock for the exact tool versions in mise.toml. Do not name github:nicodes/akros in either file: only .akros/action.yml selects the version of Akros.",
        ),
        (
            Rule::TaskShape,
            "Declare the task body and its invoked tasks in the Mise configuration.",
        ),
        (
            Rule::MergeChecks,
            "Watch the named validation workflows in merge.yml so the robot sees required checks finish.",
        ),
        (
            Rule::MergeSkipped,
            "Start merge.yml jobs for a watched workflow_run only when that run did not conclude skipped, so draft pull request updates allocate no runner. Akros recognises github.event.workflow_run.conclusion != 'skipped' or == 'success' as an && term of the job condition or of the branch after github.event_name != 'workflow_run' ||, and a job that needs a guarded job without calling a status function. Exempt an equivalent hand-written guard for that job with [[check.allow]].",
        ),
        (
            Rule::CacheMode,
            "Set cache-mode: read at the top of ci.yml and give cache-mode: write only to <job>-main copies limited to the trusted run: a push to main, or a dispatch on main without a head input.",
        ),
        (
            Rule::WorkflowDrift,
            "Run akros workflow render and commit the declared workflow files.",
        ),
        (
            Rule::PreviewQueue,
            "A preview.yml with a job that calls Komizo's accept-packet-preview.yml must open with Komizo's three-line queue concurrency block, byte for byte as the Komizo README section \"Queued pull request previews\" gives it. Only blank lines and lines that start with # may come before it, and no other line may be indented under it. Komizo refuses a queued caller whose file does not meet its caller contract, which also restricts every later top-level line. Akros checks only the opening block.",
        ),
        (
            Rule::PreviewBytes,
            "Save preview.yml as UTF-8 without a byte-order mark, with LF line endings, with spaces instead of tabs, and with no other control character or Unicode line or paragraph separator. Komizo refuses a queued caller whose file does not meet its caller contract, described in the Komizo README section \"Queued pull request previews\".",
        ),
        (
            Rule::PreviewPlan,
            "In a preview.yml with a job that calls Komizo's accept-packet-preview.yml, at least one job must run Komizo's preview selection. Run each job that does only for manual dispatches, with github.event_name == 'workflow_dispatch' as a top-level && term of its if (a parenthesised && chain counts; a term under || or ! does not), and pass --queued in every invocation, as the Komizo README section \"Queued pull request previews\" shows. Akros recognises the selection by the script's file name, packet_preview.py, as a word of a run command, quoted or not; a module invocation, a path held in a variable or a step with shell: python is not recognised.",
        ),
        (
            Rule::PreviewAction,
            "In a preview.yml with a job that calls Komizo's accept-packet-preview.yml, read the action from the selection job's outputs, needs.<plan job>.outputs.action, never from inputs.action, in every later job and in the workflow-level env, as the Komizo README section \"Queued pull request previews\" requires. The selection job itself and top-level keys such as run-name may read the input. The rule guards against honest mistakes; it does not chase deliberate escapes such as fromJSON(toJSON(inputs)).action.",
        ),
        (
            Rule::Documentation,
            "Keep the reviewed README projection and its digest, and maintain other documentation in the private source repository.",
        ),
    ];
    rules
        .into_iter()
        .find_map(|(rule, explanation)| (rule.id() == id).then_some(explanation))
}

pub fn check(root: &Path) -> Result<Vec<Finding>, Box<dyn std::error::Error>> {
    let config = Config::load(root)?;
    let inputs = tasks::Inputs::load(root);
    check_loaded(root, &config, &inputs).map(|result| result.findings)
}

struct CheckResult {
    findings: Vec<Finding>,
    test_plan: Option<Vec<String>>,
}

fn check_loaded(
    root: &Path,
    config: &Config,
    inputs: &tasks::Inputs,
) -> Result<CheckResult, Box<dyn std::error::Error>> {
    let mut check = Check {
        root,
        config,
        findings: Vec::new(),
        delivery_plan: None,
        job_lines: None,
    };

    check.pin();
    let mut paths = source::paths(root)?;
    let mut unavailable = BTreeSet::new();
    for workflow in akros_init::workflow::Workflow::ALL {
        let path = workflow.path();
        match workflow.check(root, config) {
            Ok(None) => {}
            Ok(Some(drift)) => {
                check.report(Rule::WorkflowDrift, path, drift.to_string());
                if drift == akros_init::workflow::Drift::Missing {
                    unavailable.insert(path);
                }
            }
            Err(error) => {
                check.report_with_fix(
                    Rule::WorkflowDrift,
                    path,
                    1,
                    error.to_string(),
                    Some("Make the workflow path a regular file inside the repository, then run akros workflow render."),
                    None,
                );
                unavailable.insert(path);
                check.delivery_plan = Some(None);
            }
        }
    }
    for path in &unavailable {
        paths.remove(*path);
    }
    let test_plan = tasks::check(&mut check, &paths, inputs);
    workflow::check(&mut check, &paths, &unavailable);
    source::check(&mut check, &paths);
    documentation::check(&mut check);

    Ok(CheckResult {
        findings: check.findings,
        test_plan,
    })
}

struct Check<'a> {
    root: &'a Path,
    config: &'a Config,
    findings: Vec<Finding>,
    /// What `akros fix delivery-refs` would do, planned at most once per check run and only
    /// when a finding needs it. `Some(None)` means the workflows exceed the hint budget.
    delivery_plan: Option<Option<delivery_refs::Plan>>,
    /// The job line index of the last workflow that needed one, so each file is scanned once.
    job_lines: Option<(String, delivery_refs::JobIndex)>,
}

enum Scope<'a> {
    Job(&'a str),
    Task(&'a str),
}

impl Check<'_> {
    fn report(&mut self, rule: Rule, path: &str, message: impl Into<String>) {
        self.report_at(rule, path, 1, message);
    }

    fn report_at(&mut self, rule: Rule, path: &str, line: usize, message: impl Into<String>) {
        self.report_scoped(rule, path, line, None, message);
    }

    fn report_scoped(
        &mut self,
        rule: Rule,
        path: &str,
        line: usize,
        scope: Option<Scope<'_>>,
        message: impl Into<String>,
    ) {
        if !self.allows(rule, path, scope.as_ref()) {
            self.report_required(rule, path, line, message);
        }
    }

    /// Whether the repository exempts this rule at this path and scope.
    fn allows(&self, rule: Rule, path: &str, scope: Option<&Scope<'_>>) -> bool {
        self.config.check.allow.iter().any(|entry| {
            entry.rule == rule
                && entry.path == path
                && match (scope, &entry.job, &entry.task) {
                    (_, None, None) => true,
                    (Some(Scope::Job(name)), Some(job), None) => name == job,
                    (Some(Scope::Task(name)), None, Some(task)) => name == task,
                    _ => false,
                }
        })
    }

    /// Report an unscoped finding at a line, with a concrete next step when one is known.
    fn report_with_fix(
        &mut self,
        rule: Rule,
        path: &str,
        line: usize,
        message: impl Into<String>,
        fix: Option<&'static str>,
        delivery: Option<DeliveryCause>,
    ) {
        if !self.allows(rule, path, None) {
            self.report_required(rule, path, line, message);
            if let Some(finding) = self.findings.last_mut() {
                finding.hint = fix;
                finding.delivery = delivery;
            }
        }
    }

    /// The fix command's plan for every workflow it may edit, computed once per run. `None`
    /// when the workflows exceed the budget for a hint, so a large pull request cannot make
    /// the check slow.
    fn delivery_plan(&mut self) -> Option<&delivery_refs::Plan> {
        if self.delivery_plan.is_none() {
            self.delivery_plan = Some(delivery_refs::plan_within(
                self.root,
                delivery_refs::HINT_BUDGET_BYTES,
            ));
        }
        self.delivery_plan.as_ref().and_then(Option::as_ref)
    }

    /// The one-based line of `key` in `job` of a workflow, else the job's line, else 1. The
    /// file is read and indexed once however many of its jobs are reported.
    fn job_line(&mut self, path: &str, job: &str, key: &str) -> usize {
        if self
            .job_lines
            .as_ref()
            .is_none_or(|(indexed, _)| indexed != path)
        {
            let source = delivery_refs::read_capped(&self.root.join(path)).unwrap_or_default();
            self.job_lines = Some((path.to_owned(), delivery_refs::JobIndex::new(&source)));
        }
        self.job_lines
            .as_ref()
            .map_or(1, |(_, index)| index.key_line(job, key))
    }

    fn report_required(&mut self, rule: Rule, path: &str, line: usize, message: impl Into<String>) {
        self.findings.push(Finding {
            rule,
            severity: match rule {
                Rule::Dispatch
                | Rule::DependabotPaths
                | Rule::MiseVersion
                | Rule::TaskShape
                | Rule::MergeChecks
                | Rule::MergeSkipped
                | Rule::CacheMode
                | Rule::PreviewQueue
                | Rule::PreviewBytes
                | Rule::PreviewPlan
                | Rule::PreviewAction => Severity::Warning,
                _ => Severity::Error,
            },
            path: path.to_owned(),
            line,
            message: message.into(),
            hint: None,
            delivery: None,
        });
    }

    fn pin(&mut self) {
        if let Err(error) = Pin::load(self.root) {
            self.report(Rule::Pin, PIN_PATH, error.to_string());
            return;
        }
        let Ok(document) = read_yaml(self.root, PIN_PATH) else {
            return;
        };
        let valid = document
            .pointer("/runs/using")
            .and_then(serde_json::Value::as_str)
            == Some("composite")
            && document
                .pointer("/runs/steps")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|steps| steps.len() == 1)
            && ["task", "cache", "subject-path"].into_iter().all(|input| {
                document
                    .get("inputs")
                    .and_then(|inputs| inputs.get(input))
                    .is_some()
                    && document
                        .pointer("/runs/steps/0/with")
                        .and_then(|fields| fields.get(input))
                        .and_then(serde_json::Value::as_str)
                        == Some(format!("${{{{ inputs.{input} }}}}").as_str())
            });
        if !valid {
            self.report(
                Rule::Pin,
                PIN_PATH,
                "Use one composite step that forwards task, cache, and subject-path inputs",
            );
        }
    }
}
