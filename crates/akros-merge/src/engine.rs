mod runner_capacity;
mod stale;

use crate::api::{get, http_status, pages};
use crate::{BotCommit, Change, GitHub, Result, Tier, classify, verified_updates};
use akros_config::{CONFIG_PATH, Config, MergePolicy, accepts_dispatch_inputs, parse_yaml, proof};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const BOT: &str = "dependabot[bot]";
const BASE: &str = "main";
const FINAL_SOURCE_INPUTS: &[&str] = &["source"];
/// Production verification workflows. GitHub never fires `workflow_run` for Deploy runs dispatched
/// with the workflow token, so the robot dispatches these itself after Deploy.
const VERIFY_WORKFLOWS: &[&str] = &["verify-production.yml", "verify-public-release.yml"];
const PROPOSED_MERGE_INPUTS: &[&str] = &["source", "pr", "head"];
const PAUSE_TITLE: &str = "akros: main is red — merges paused";
const PAUSE_MARKER: &str = "<!-- akros:main-paused -->";
/// `akros release publish` runs only from this workflow on main.
const RELEASE_WORKFLOW: &str = ".github/workflows/release.yml";
/// GitHub cancels any workflow run that reaches 35 days, waiting and approval included.
const RELEASE_RUN_DAYS: i64 = 35;
/// Shorter pauses are normal, for example while CI runs.
const PAUSE_LIMIT: time::Duration = time::Duration::hours(24);

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Excluded,
    Review,
    Blocked,
    Waiting,
    NeedsRebase,
    RebaseRequested,
    NeedsValidation,
    ValidationRequested,
    Ready,
    Paused,
    /// A release run on main is unfinished. Nothing needs a person; a later run merges.
    Deferred,
    Merged,
    DeliveryError,
}

impl State {
    /// Whether a sweep stops after this result instead of evaluating the next pull request.
    pub fn ends_run(&self) -> bool {
        matches!(
            self,
            Self::Merged
                | Self::DeliveryError
                | Self::Paused
                | Self::Deferred
                | Self::RebaseRequested
                | Self::ValidationRequested
        )
    }
}

#[derive(Debug, Serialize)]
pub struct Evaluation {
    pub number: u64,
    pub head: String,
    pub base: String,
    pub state: State,
    pub reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_commit: Option<String>,
    #[serde(skip)]
    validated_tree: Option<String>,
}

/// Why main has no final-source proof, so that nothing merges.
#[derive(Debug)]
pub struct Pause {
    pub reason: String,
    since: OffsetDateTime,
}

impl Pause {
    /// A failed scheduled run is the one signal of a long pause. Runs from other events stay green.
    pub fn fails(&self, event: &str) -> bool {
        event == "schedule" && OffsetDateTime::now_utc() - self.since > PAUSE_LIMIT
    }
}

pub struct Engine<'a, G> {
    github: &'a mut G,
    repository: &'a str,
    policy: &'a MergePolicy,
    sleep: fn(Duration),
    current_run: Option<u64>,
}

impl<'a, G: GitHub> Engine<'a, G> {
    pub fn new(github: &'a mut G, repository: &'a str, policy: &'a MergePolicy) -> Result<Self> {
        let valid = |component: &str| {
            !component.is_empty() && component.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'_' | b'-')) && !matches!(component, "." | "..")
        };
        if repository
            .split_once('/')
            .is_none_or(|(owner, name)| !valid(owner) || !valid(name))
        {
            return Err("Expected a GitHub repository in owner/name format".into());
        }
        Ok(Self {
            github,
            repository,
            policy,
            sleep: std::thread::sleep,
            current_run: None,
        })
    }

    pub fn with_current_run(mut self, run: u64) -> Self {
        self.current_run = Some(run);
        self
    }

    pub fn candidate_for_head(&mut self, head: &str) -> Result<Option<u64>> {
        if !valid_sha(head) {
            return Err("Expected an exact workflow head SHA".into());
        }
        let pulls: Vec<Pull> = pages(
            self.github,
            &format!("repos/{}/commits/{head}/pulls", self.repository),
            None,
        )?;
        Ok(pulls
            .into_iter()
            .find(|pull| pull.eligible(self.repository) && pull.head.sha == head)
            .map(|pull| pull.number))
    }

    pub fn main(&mut self) -> Result<String> {
        let reference: Value = get(
            self.github,
            &format!("repos/{}/git/ref/heads/{BASE}", self.repository),
        )?;
        reference
            .pointer("/object/sha")
            .and_then(Value::as_str)
            .filter(|sha| valid_sha(sha))
            .map(str::to_owned)
            .ok_or_else(|| "GitHub main ref has no valid commit SHA".into())
    }

    pub fn candidates(&mut self) -> Result<Vec<u64>> {
        let pulls: Vec<Pull> = pages(
            self.github,
            &format!(
                "repos/{}/pulls?state=open&base={BASE}&sort=created&direction=asc",
                self.repository
            ),
            None,
        )?;
        Ok(pulls
            .into_iter()
            .filter(|pull| pull.eligible(self.repository))
            .map(|pull| pull.number)
            .collect())
    }

    /// Reports the state of main in the pause issue, and returns why merges are paused.
    /// Do not use GitHub's `status` filter: it leaves out some completed runs.
    pub fn reconcile_main(&mut self, authority: &str) -> Result<Option<Pause>> {
        let main = self.main()?;
        if main != authority {
            let reason = format!("main moved from {authority} to {main} after this run started");
            return self.pause(&main, reason).map(Some);
        }
        let job = self.deploy_proof(authority)?;
        let (name, proof) = match job {
            Some(_) => ("deploy.yml", "Deploy"),
            None => ("ci.yml", "CI"),
        };
        let Some(workflow) = self.active_workflow(name)? else {
            return self
                .pause(authority, format!("{name} is not active"))
                .map(Some);
        };
        let run = if job.is_some() {
            self.final_source_run(authority, &workflow)?
        } else {
            self.latest_ci_run(authority, &workflow)?
        };
        let passed = self.proof_passed(run.as_ref(), job.as_deref())?;
        let reason = match &run {
            None => format!("{proof} has no run on main for {authority}"),
            Some(run) => {
                let result = match run.conclusion.as_deref() {
                    _ if run.status != "completed" => "has not finished",
                    Some("success") => "passed without a successful build-and-test job",
                    Some("failure") => "failed",
                    Some(other) => other,
                    None => "ended without a result",
                };
                format!(
                    "{proof} {result} on main for {}: {}",
                    run.head_sha,
                    self.run_url(run)
                )
            }
        };
        if let Some(run) = run.filter(|run| run.status == "completed")
            && (passed || run.conclusion.as_deref() == Some("failure"))
        {
            self.report_main(&run, !passed, proof)?;
        }
        if passed {
            return Ok(None);
        }
        self.pause(authority, reason).map(Some)
    }

    /// A newer failure on main counts even when it belongs to an older commit.
    fn latest_ci_run(&mut self, authority: &str, workflow: &Workflow) -> Result<Option<Run>> {
        let result: RunList = get(
            self.github,
            &format!(
                "repos/{}/actions/workflows/{}/runs?branch=main&per_page=100",
                self.repository, workflow.id
            ),
        )?;
        let mut runs: Vec<_> = result
            .workflow_runs
            .into_iter()
            .filter(|run| {
                !run.validation_dispatch()
                    && matches!(run.event.as_str(), "push" | "workflow_dispatch")
                    && run.workflow_id == workflow.id
                    && run.path == workflow.path
                    && valid_sha(&run.head_sha)
                    && run.repository.matches(self.repository)
            })
            .collect();
        runs.sort_by_key(|run| std::cmp::Reverse((run.id, run.run_attempt)));
        let decisive = runs.iter().position(|run| {
            run.status == "completed"
                && matches!(run.conclusion.as_deref(), Some("success" | "failure"))
        });
        let index = decisive
            .filter(|&index| {
                runs[index].head_sha == authority
                    || runs[index].conclusion.as_deref() == Some("failure")
            })
            .or_else(|| runs.iter().position(|run| run.head_sha == authority));
        Ok(index.map(|index| runs.swap_remove(index)))
    }

    /// The pause is as old as the commit on main or the open pause issue, whichever is older.
    pub fn pause(&mut self, main: &str, reason: String) -> Result<Pause> {
        let commit: Value = get(
            self.github,
            &format!("repos/{}/git/commits/{main}", self.repository),
        )?;
        let mut since = timestamp(&commit["committer"]["date"])?;
        if let Some(issue) = self.pause_issue()? {
            since = since.min(timestamp(&issue["created_at"])?);
        }
        Ok(Pause { reason, since })
    }

    fn run_url(&self, run: &Run) -> String {
        format!(
            "https://github.com/{}/actions/runs/{}",
            self.repository, run.id
        )
    }

    fn active_workflow(&mut self, name: &str) -> Result<Option<Workflow>> {
        let workflow: Workflow = get(
            self.github,
            &format!("repos/{}/actions/workflows/{name}", self.repository),
        )?;
        let active =
            workflow.state == "active" && workflow.path == format!(".github/workflows/{name}");
        Ok(active.then_some(workflow))
    }

    fn pause_issue(&mut self) -> Result<Option<Value>> {
        let issues: Vec<Value> = pages(
            self.github,
            &format!(
                "repos/{}/issues?state=open&creator=github-actions%5Bbot%5D",
                self.repository
            ),
            None,
        )?;
        Ok(issues.into_iter().find(|issue| {
            issue["pull_request"].is_null()
                && issue["title"].as_str() == Some(PAUSE_TITLE)
                && issue["user"]["login"].as_str() == Some("github-actions[bot]")
                && issue["body"]
                    .as_str()
                    .is_some_and(|body| body.contains(PAUSE_MARKER))
        }))
    }

    fn report_main(&mut self, run: &Run, failure: bool, proof: &str) -> Result<()> {
        let issues_path = format!("repos/{}/issues", self.repository);
        let issue = self.pause_issue()?;
        let run_url = self.run_url(run);
        let run_marker = format!("<!-- akros:main-run:{}:{} -->", run.id, run.run_attempt);
        match (failure, &issue) {
            (true, None) => {
                self.github.request("POST", &issues_path, Some(&json!({
                    "title": PAUSE_TITLE,
                    "body": format!("Final-source {proof} failed for `{}`. [See the run]({run_url}).\n\n{PAUSE_MARKER}\n{run_marker}", run.head_sha)
                })))?;
            }
            (_, Some(issue)) => {
                let number = issue["number"]
                    .as_u64()
                    .ok_or("Akros pause issue has no number")?;
                let path = format!("{issues_path}/{number}");
                let comments_path = format!("{path}/comments");
                let comments: Vec<Value> = pages(self.github, &comments_path, None)?;
                let already_reported = std::iter::once(issue).chain(&comments).any(|entry| {
                    entry["user"]["login"].as_str() == Some("github-actions[bot]")
                        && entry["body"]
                            .as_str()
                            .is_some_and(|body| body.contains(&run_marker))
                });
                if !already_reported {
                    let result = if failure {
                        "failed"
                    } else {
                        "passed; merges resumed"
                    };
                    self.write_comment(&comments_path, &format!("Final-source {proof} {result} for `{}`. [See the run]({run_url}).\n\n{run_marker}", run.head_sha))?;
                }
                if !failure {
                    self.github.request(
                        "PATCH",
                        &path,
                        Some(&json!({"state": "closed", "state_reason": "completed"})),
                    )?;
                }
            }
            (false, None) => {}
        }
        Ok(())
    }

    pub fn inspect(&mut self, number: u64) -> Result<Evaluation> {
        let base = self.main()?;
        let endpoint = format!("repos/{}/pulls/{number}", self.repository);
        let mut pull: Pull = get(self.github, &endpoint)?;
        let head = pull.head.sha.clone();
        let report = |state, reason| Evaluation {
            number,
            head: head.clone(),
            base: base.clone(),
            state,
            reason,
            merge_commit: None,
            validated_tree: None,
        };
        if pull.number != number || !pull.eligible(self.repository) {
            return Ok(report(
                State::Excluded,
                "Expected an open, ready Dependabot pull request to main from the same repo",
            ));
        }
        let commits: Vec<BotCommit> = pages(self.github, &format!("{endpoint}/commits"), None)?;
        let updates = match verified_updates(&commits, &head) {
            Ok(updates) => updates,
            Err(reason) => return Ok(report(State::Excluded, reason)),
        };
        let changes: Vec<Change> = pages(self.github, &format!("{endpoint}/files"), None)?;
        match classify(self.policy, &updates, &changes) {
            Tier::Review(reason) => return Ok(report(State::Review, reason)),
            Tier::Akros(pin) => {
                if let Err(reason) = crate::release::verify(self.github, &pin)? {
                    return Ok(report(State::Review, reason));
                }
            }
            Tier::Routine => {}
        }

        for delay in [2, 4, 8] {
            if pull.mergeable.is_some() {
                break;
            }
            (self.sleep)(Duration::from_secs(delay));
            pull = get(self.github, &endpoint)?;
            if pull.head.sha != head || !pull.eligible(self.repository) {
                return Ok(report(
                    State::Waiting,
                    "Pull request moved while GitHub computed mergeability",
                ));
            }
        }
        if pull.mergeable == Some(false) || pull.mergeable_state.as_deref() == Some("dirty") {
            return Ok(report(State::Blocked, "GitHub reports a merge conflict"));
        }
        if pull.mergeable.is_none() {
            return Ok(report(
                State::Waiting,
                "GitHub is still computing mergeability",
            ));
        }
        if let Some((state, reason)) = self.validation(&head)? {
            return Ok(report(state, reason));
        }

        let comparison: Value = get(
            self.github,
            &format!("repos/{}/compare/{base}...{head}", self.repository),
        )?;
        if comparison.get("behind_by").and_then(Value::as_u64) != Some(0)
            || comparison
                .pointer("/merge_base_commit/sha")
                .and_then(Value::as_str)
                != Some(base.as_str())
        {
            if self.policy.validate_stale {
                let mut evaluation = report(
                    State::NeedsValidation,
                    "Proposed merge into current main requires validation",
                );
                self.stale_validation(&mut evaluation)?;
                return Ok(evaluation);
            }
            return Ok(report(
                State::NeedsRebase,
                "Pull request must be rebased onto the current main",
            ));
        }
        let fresh: Pull = get(self.github, &endpoint)?;
        if !fresh.eligible(self.repository)
            || fresh.head.sha != head
            || fresh.base.sha != base
            || self.main()? != base
        {
            return Ok(report(
                State::Waiting,
                "Pull request head or main changed during verification",
            ));
        }
        Ok(report(
            State::Ready,
            "Current head and base passed dependency validation",
        ))
    }

    pub fn apply(&mut self, number: u64, authority: &str) -> Result<Evaluation> {
        let mut evaluation = self.inspect(number)?;
        if evaluation.base != authority {
            evaluation.state = State::Waiting;
            evaluation.reason = "Merge workflow revision differs from current main";
            return Ok(evaluation);
        }
        let job = self.deploy_proof(&evaluation.base)?;
        let name = if job.is_some() {
            "deploy.yml"
        } else {
            "ci.yml"
        };
        let run = match self.active_workflow(name)? {
            Some(workflow) => self.final_source_run(&evaluation.base, &workflow)?,
            None => None,
        };
        if !self.proof_passed(run.as_ref(), job.as_deref())? {
            evaluation.state = State::Paused;
            evaluation.reason = "Current main has no successful final-source validation";
            return Ok(evaluation);
        }
        match evaluation.state {
            State::Review => self.review(&evaluation)?,
            State::NeedsRebase => {
                self.request_rebase(&mut evaluation)?;
            }
            State::NeedsValidation => self.dispatch_validation(&mut evaluation)?,
            State::Ready => self.merge_ready(&mut evaluation, job.is_some())?,
            _ => {}
        }
        Ok(evaluation)
    }

    fn request_rebase(&mut self, evaluation: &mut Evaluation) -> Result<()> {
        let endpoint = format!("repos/{}/pulls/{}", self.repository, evaluation.number);
        let pull: Pull = get(self.github, &endpoint)?;
        if !pull.eligible(self.repository)
            || pull.head.sha != evaluation.head
            || self.main()? != evaluation.base
        {
            evaluation.state = State::Waiting;
            evaluation.reason = "Pull request head or main changed before rebase";
            return Ok(());
        }
        let created = pull
            .created_at
            .as_deref()
            .ok_or("Pull request has no creation time")?;
        let now = OffsetDateTime::now_utc();
        if now - OffsetDateTime::parse(created, &Rfc3339)? >= time::Duration::days(30) {
            evaluation.state = State::Review;
            evaluation.reason = "Dependabot no longer rebases pull requests over 30 days old";
            return self.review(evaluation);
        }
        let (path, marker, comment) = self.marked_comment(evaluation, "rebase")?;
        if let Some(comment) = comment {
            let created = comment["created_at"]
                .as_str()
                .ok_or("Rebase comment has no creation time")?;
            if now - OffsetDateTime::parse(created, &Rfc3339)? >= time::Duration::hours(6) {
                evaluation.state = State::Blocked;
                evaluation.reason =
                    "Dependabot has not honoured the rebase request within six hours";
            } else {
                evaluation.state = State::Waiting;
                evaluation.reason = "Dependabot was already asked to rebase this head";
            }
        } else {
            self.write_comment(&path, &format!("@dependabot rebase\n\n{marker}"))?;
            evaluation.state = State::RebaseRequested;
            evaluation.reason = "Requested a Dependabot rebase for this exact head";
        }
        Ok(())
    }

    /// CI takes precedence. Read the contract from the exact revision being authorized.
    fn deploy_proof(&mut self, base: &str) -> Result<Option<String>> {
        let ci = parse_yaml(proof::CI, &self.file_at(proof::CI, base)?)?;
        if proof::triggers(ci.get("on")).contains("push") {
            return Ok(None);
        }
        let config = Config::parse(&self.file_at(CONFIG_PATH, base)?)?;
        if config.delivery.is_none() {
            return Err("Configure delivery in akros.toml when ci.yml has no push trigger".into());
        }
        let deploy = parse_yaml(proof::DEPLOY, &self.file_at(proof::DEPLOY, base)?)?;
        Ok(Some(proof::deploy_job(&deploy)?.to_owned()))
    }

    fn final_source_run(&mut self, base: &str, workflow: &Workflow) -> Result<Option<Run>> {
        let deploy = workflow.path == proof::DEPLOY;
        let runs: Vec<Run> = pages(
            self.github,
            &format!(
                "repos/{}/actions/workflows/{}/runs?branch=main&head_sha={base}",
                self.repository, workflow.id
            ),
            Some("workflow_runs"),
        )?;
        let run = runs
            .into_iter()
            .filter(|run| {
                run.head_sha == base
                    && run.workflow_id == workflow.id
                    && run.path == workflow.path
                    && run.repository.matches(self.repository)
                    && !run.validation_dispatch()
                    && matches!(run.event.as_str(), "push" | "workflow_dispatch")
                    && if deploy {
                        run.head_branch.as_deref() == Some(BASE)
                            && run
                                .head_repository
                                .as_ref()
                                .is_some_and(|repo| repo.matches(self.repository))
                    } else {
                        run.conclusion.as_deref() != Some("cancelled")
                    }
            })
            .max_by_key(|run| (run.id, if deploy { run.run_attempt } else { 0 }));
        Ok(run)
    }

    fn proof_passed(&mut self, run: Option<&Run>, deploy_job: Option<&str>) -> Result<bool> {
        let Some(run) = run.filter(|run| {
            run.status == "completed" && run.conclusion.as_deref() == Some("success")
        }) else {
            return Ok(false);
        };
        let Some(name) = deploy_job else {
            return Ok(true);
        };
        // GitHub can report success when the build-and-test job was skipped.
        let jobs: Vec<Job> = pages(
            self.github,
            &format!(
                "repos/{}/actions/runs/{}/attempts/{}/jobs",
                self.repository, run.id, run.run_attempt
            ),
            Some("jobs"),
        )?;
        let mut matching = jobs.iter().filter(|job| job.name == name);
        Ok(matching.next().is_some_and(|job| {
            job.head_sha == run.head_sha
                && job.run_attempt == run.run_attempt
                && job.status == "completed"
                && job.conclusion.as_deref() == Some("success")
        }) && matching.next().is_none())
    }

    fn workflow_accepts(
        &mut self,
        workflow: &Workflow,
        revision: &str,
        inputs: &[&str],
    ) -> Result<bool> {
        let source = self.file_at(&workflow.path, revision)?;
        let document = parse_yaml(&workflow.path, &source)?;
        Ok(accepts_dispatch_inputs(&document, inputs))
    }

    fn file_at(&mut self, path: &str, revision: &str) -> Result<String> {
        let file: Value = get(
            self.github,
            &format!("repos/{}/contents/{}?ref={revision}", self.repository, path),
        )?;
        if file["type"] != "file" || file["path"] != path || file["encoding"] != "base64" {
            return Err(format!("GitHub did not return the exact file {path}").into());
        }
        let encoded = file["content"].as_str().ok_or("Missing file contents")?;
        let decoded = STANDARD.decode(
            encoded
                .bytes()
                .filter(|byte| !byte.is_ascii_whitespace())
                .collect::<Vec<_>>(),
        )?;
        Ok(String::from_utf8(decoded)?)
    }

    fn merge_ready(&mut self, evaluation: &mut Evaluation, deploy_proof: bool) -> Result<()> {
        let repository = self.repository;
        let number = evaluation.number;
        let settings: Value = get(self.github, &format!("repos/{repository}"))?;
        if settings.get("allow_merge_commit").and_then(Value::as_bool) != Some(true) {
            evaluation.state = State::Blocked;
            evaluation.reason = "Enable Allow merge commits before using Akros auto-merge";
            return Ok(());
        }
        let tree = match &evaluation.validated_tree {
            Some(tree) => tree.clone(),
            None => {
                let commit: Value = get(
                    self.github,
                    &format!("repos/{repository}/git/commits/{}", evaluation.head),
                )?;
                commit_tree(&commit)?.to_owned()
            }
        };
        let deploy = deploy_proof
            || match self.file_at(proof::DEPLOY, &evaluation.base) {
                Ok(_) => true,
                Err(error) if http_status(error.as_ref()) == Some(404) => false,
                Err(error) => return Err(error),
            };
        let mut destinations = Vec::new();
        if !deploy_proof {
            destinations.push("ci.yml");
        }
        if deploy {
            destinations.push("deploy.yml");
        }
        let mut workflows = Vec::new();
        for name in destinations {
            let Some(workflow) = self.active_workflow(name)? else {
                evaluation.state = State::Blocked;
                evaluation.reason = "A required final-source workflow is inactive or mismatched";
                return Ok(());
            };
            if !self.workflow_accepts(&workflow, &evaluation.base, FINAL_SOURCE_INPUTS)? {
                evaluation.state = State::Blocked;
                evaluation.reason = if name == "ci.yml" {
                    "Add a source input to workflow_dispatch in ci.yml for final-source validation"
                } else {
                    "Add a source input to workflow_dispatch in deploy.yml for final-source delivery"
                };
                return Ok(());
            }
            workflows.push(workflow.id);
        }
        if deploy {
            for name in VERIFY_WORKFLOWS {
                let workflow: Workflow = match get(
                    self.github,
                    &format!("repos/{repository}/actions/workflows/{name}"),
                ) {
                    Ok(workflow) => workflow,
                    Err(error) if http_status(error.as_ref()) == Some(404) => continue,
                    Err(error) => return Err(error),
                };
                if workflow.state == "active"
                    && workflow.path == format!(".github/workflows/{name}")
                    && self.workflow_accepts(&workflow, &evaluation.base, FINAL_SOURCE_INPUTS)?
                {
                    workflows.push(workflow.id);
                }
            }
        }
        let fresh: Pull = get(self.github, &format!("repos/{repository}/pulls/{number}"))?;
        if !fresh.eligible(repository)
            || fresh.head.sha != evaluation.head
            || fresh.mergeable == Some(false)
            || (evaluation.validated_tree.is_none() && fresh.base.sha != evaluation.base)
            || self.main()? != evaluation.base
        {
            evaluation.state = State::Waiting;
            evaluation.reason = "Pull request head or main changed before merge";
            return Ok(());
        }
        if self.release_running()? {
            evaluation.state = State::Deferred;
            evaluation.reason = "A release is running on main, so Akros will merge on a later run";
            return Ok(());
        }
        let merge = match self.github.request(
            "PUT",
            &format!("repos/{repository}/pulls/{number}/merge"),
            Some(&json!({"sha": evaluation.head, "merge_method": "merge"})),
        ) {
            Ok(merge) => merge,
            Err(error) => {
                let message = error.to_string().to_ascii_lowercase();
                if message.contains("workflow") && message.contains("permission") {
                    evaluation.state = State::Review;
                    evaluation.reason = "GitHub denied workflow permission for an eligible diff. Check Akros policy";
                    return self.review(evaluation);
                }
                return Err(error);
            }
        };
        if merge.get("merged").and_then(Value::as_bool) != Some(true) {
            evaluation.state = State::Blocked;
            evaluation.reason = "GitHub refused the exact-head merge";
            return Ok(());
        }
        let sha = merge
            .get("sha")
            .and_then(Value::as_str)
            .filter(|sha| valid_sha(sha))
            .ok_or("GitHub merged the PR but supplied no valid merge commit SHA")?;
        evaluation.merge_commit = Some(sha.to_owned());

        let delivery = self.verify_and_dispatch(evaluation, sha, &tree, &workflows);
        match delivery {
            Ok(()) => {
                evaluation.state = State::Merged;
                evaluation.reason =
                    "Exact tested tree merged and final-source workflows dispatched";
            }
            Err(error) => {
                evaluation.state = State::DeliveryError;
                evaluation.reason =
                    "PR merged but final-source verification or dispatch could not complete";
                self.github.request("POST", &format!("repos/{repository}/issues"), Some(&json!({
                    "title": format!("Akros could not deliver merged PR #{number}"),
                    "body": format!("Akros merged `{sha}` and stopped before dispatch completed. Inspect final-source validation.\n\n{error}")
                })))?;
            }
        }
        Ok(())
    }

    /// A release that requires the current main fails when main moves during its run, so leave main
    /// alone while a release run on main is unfinished. Keep this the last read before the merge.
    /// GitHub ends every run within 35 days. A 404 means there is no release workflow; any other
    /// error fails the run before the merge, like the engine's other reads.
    fn release_running(&mut self) -> Result<bool> {
        let since = (OffsetDateTime::now_utc() - time::Duration::days(RELEASE_RUN_DAYS)).date();
        let runs: Vec<Run> = match pages(
            self.github,
            &format!(
                "repos/{}/actions/workflows/release.yml/runs?branch={BASE}&created=%3E%3D{since}",
                self.repository
            ),
            Some("workflow_runs"),
        ) {
            Ok(runs) => runs,
            Err(error) if http_status(error.as_ref()) == Some(404) => return Ok(false),
            Err(error) => {
                return Err(format!("Could not check for a running release: {error}").into());
            }
        };
        Ok(runs.iter().any(|run| {
            run.status != "completed"
                && run.path == RELEASE_WORKFLOW
                && run.head_branch.as_deref() == Some(BASE)
                && run.repository.matches(self.repository)
        }))
    }

    fn verify_and_dispatch(
        &mut self,
        evaluation: &Evaluation,
        sha: &str,
        tree: &str,
        workflows: &[u64],
    ) -> Result<()> {
        let repository = self.repository;
        let commit: Value = get(
            self.github,
            &format!("repos/{repository}/git/commits/{sha}"),
        )?;
        let parents = commit
            .get("parents")
            .and_then(Value::as_array)
            .ok_or("Merge commit has no parents")?;
        if parents.len() != 2
            || parents[0]["sha"].as_str() != Some(&evaluation.base)
            || parents[1]["sha"].as_str() != Some(&evaluation.head)
            || commit["tree"]["sha"].as_str() != Some(tree)
        {
            return Err(
                "Merged commit parents or tree differ from the tested head and base".into(),
            );
        }
        for workflow in workflows {
            let path = format!("repos/{repository}/actions/workflows/{workflow}/dispatches");
            let body = json!({"ref": BASE, "inputs": {"source": sha}});
            let mut last_error = None;
            for attempt in 0..3 {
                if self.main()? != sha {
                    return Err("Main moved after the verified merge".into());
                }
                match self.github.request("POST", &path, Some(&body)) {
                    Ok(_) => {
                        last_error = None;
                        break;
                    }
                    Err(error) => {
                        if http_status(error.as_ref()).is_some_and(|status| {
                            (400..500).contains(&status) && !matches!(status, 408 | 429)
                        }) {
                            return Err(error);
                        }
                        last_error = Some(error);
                        if attempt < 2 {
                            (self.sleep)(Duration::from_secs(1 << attempt));
                        }
                    }
                }
            }
            if let Some(error) = last_error {
                return Err(error);
            }
        }
        Ok(())
    }

    fn review(&mut self, evaluation: &Evaluation) -> Result<()> {
        let path = format!(
            "repos/{}/issues/{}/labels",
            self.repository, evaluation.number
        );
        let label = "akros:review";
        let labels: Vec<Value> = pages(self.github, &path, None)?;
        if !labels
            .iter()
            .any(|entry| entry["name"].as_str() == Some(label))
        {
            let repository_labels = format!("repos/{}/labels", self.repository);
            let exists: Vec<Value> = pages(self.github, &repository_labels, None)?;
            if !exists
                .iter()
                .any(|entry| entry["name"].as_str() == Some(label))
            {
                self.github.request("POST", &repository_labels, Some(&json!({"name": label, "color": "ededed", "description": "Dependency update requires review"})))?;
            }
            self.github
                .request("POST", &path, Some(&json!({"labels": [label]})))?;
        }
        self.comment_once(evaluation, "review", evaluation.reason)
            .map(|_| ())
    }

    fn comment_once(&mut self, evaluation: &Evaluation, kind: &str, content: &str) -> Result<bool> {
        let (path, marker, comment) = self.marked_comment(evaluation, kind)?;
        if comment.is_some() {
            return Ok(false);
        }
        self.write_comment(&path, &format!("{content}\n\n{marker}"))?;
        Ok(true)
    }

    fn marked_comment(
        &mut self,
        evaluation: &Evaluation,
        kind: &str,
    ) -> Result<(String, String, Option<Value>)> {
        let path = format!(
            "repos/{}/issues/{}/comments",
            self.repository, evaluation.number
        );
        let marker = format!("<!-- akros:{kind}:{} -->", evaluation.head);
        let comments: Vec<Value> = pages(self.github, &path, None)?;
        let comment = comments.into_iter().find(|comment| {
            comment["user"]["login"].as_str() == Some("github-actions[bot]")
                && comment["body"]
                    .as_str()
                    .is_some_and(|body| body.contains(&marker))
        });
        Ok((path, marker, comment))
    }

    fn write_comment(&mut self, path: &str, body: &str) -> Result<()> {
        self.github
            .request("POST", path, Some(&json!({"body": body})))?;
        Ok(())
    }

    fn validation(&mut self, head: &str) -> Result<Option<(State, &'static str)>> {
        let Some(workflow) = self.active_workflow("ci.yml")? else {
            return Ok(Some((
                State::Blocked,
                "Required ci.yml workflow is inactive or mismatched",
            )));
        };
        let runs: Vec<Run> = pages(
            self.github,
            &format!(
                "repos/{}/actions/workflows/{}/runs?event=pull_request&head_sha={head}",
                self.repository, workflow.id
            ),
            Some("workflow_runs"),
        )?;
        let Some(run) = runs
            .iter()
            .filter(|run| {
                run.workflow_id == workflow.id
                    && run.path == workflow.path
                    && run.event == "pull_request"
                    && run.head_sha == head
                    && run.repository.matches(self.repository)
                    && run
                        .head_repository
                        .as_ref()
                        .is_some_and(|repository| repository.matches(self.repository))
            })
            .max_by_key(|run| run.id)
        else {
            return Ok(Some((
                State::Waiting,
                "Required pull request CI has not run on this head",
            )));
        };
        if run.status != "completed" {
            return Ok(Some((
                State::Waiting,
                "Required pull request CI is still running",
            )));
        }
        if run.conclusion.as_deref() != Some("success") {
            return Ok(Some((State::Blocked, "Required pull request CI failed")));
        }
        let jobs: Vec<Job> = pages(
            self.github,
            &format!(
                "repos/{}/actions/runs/{}/attempts/{}/jobs",
                self.repository, run.id, run.run_attempt
            ),
            Some("jobs"),
        )?;
        let actual: Vec<_> = jobs
            .iter()
            .filter(|job| {
                job.head_sha == head
                    && job.run_attempt == run.run_attempt
                    && job.status == "completed"
                    && job.conclusion.as_deref() == Some("success")
            })
            .collect();
        if actual.is_empty() {
            return Ok(Some((
                State::Blocked,
                "CI has no successful job on the current head and attempt",
            )));
        }
        let checks: Vec<CheckRun> = pages(
            self.github,
            &format!(
                "repos/{}/commits/{head}/check-runs?filter=latest",
                self.repository
            ),
            Some("check_runs"),
        )?;
        let mut successful: BTreeSet<&str> = actual.iter().map(|job| job.name.as_str()).collect();
        let current_run = self.current_run.map(|run| {
            format!(
                "https://github.com/{}/actions/runs/{run}/job/",
                self.repository
            )
        });
        for check in &checks {
            if check.head_sha != head {
                return Ok(Some((
                    State::Blocked,
                    "A check belongs to a different commit",
                )));
            }
            if current_run.as_ref().is_some_and(|run| {
                check
                    .app
                    .as_ref()
                    .is_some_and(|app| app.slug == "github-actions")
                    && check.details_url.as_ref().is_some_and(|url| {
                        url.strip_prefix(run)
                            .is_some_and(|id| id.parse::<u64>() == Ok(check.id))
                    })
            }) {
                continue;
            }
            if check.status != "completed" {
                return Ok(Some((
                    State::Waiting,
                    "An additional check is still running",
                )));
            }
            match check.conclusion.as_deref() {
                Some("success") => {
                    successful.insert(&check.name);
                }
                Some("skipped") => {}
                _ => return Ok(Some((State::Blocked, "An additional check did not pass"))),
            }
        }
        let statuses: Vec<CommitStatus> = pages(
            self.github,
            &format!("repos/{}/commits/{head}/statuses", self.repository),
            None,
        )?;
        let mut latest = BTreeMap::new();
        for status in statuses {
            latest.entry(status.context).or_insert(status.state);
        }
        if latest
            .values()
            .any(|status| status != "success" && status != "pending")
        {
            return Ok(Some((
                State::Blocked,
                "An external commit status did not pass",
            )));
        }
        if latest.values().any(|status| status == "pending") {
            return Ok(Some((
                State::Waiting,
                "An external commit status is pending",
            )));
        }
        if self.policy.required_checks.iter().any(|name| {
            !successful.contains(name.as_str())
                && latest.get(name).is_none_or(|status| status != "success")
        }) {
            return Ok(Some((
                State::Blocked,
                "A required check or status is missing, skipped, or unsuccessful",
            )));
        }
        Ok(None)
    }
}

fn valid_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn timestamp(value: &Value) -> Result<OffsetDateTime> {
    let text = value.as_str().ok_or("GitHub sent no date")?;
    Ok(OffsetDateTime::parse(text, &Rfc3339)?)
}

fn commit_tree(commit: &Value) -> Result<&str> {
    commit
        .pointer("/tree/sha")
        .and_then(Value::as_str)
        .filter(|sha| valid_sha(sha))
        .ok_or_else(|| "GitHub commit has no valid tree SHA".into())
}

#[derive(Deserialize)]
struct Actor {
    login: String,
}

#[derive(Deserialize)]
struct Repository {
    full_name: String,
}

impl Repository {
    fn matches(&self, repository: &str) -> bool {
        self.full_name.eq_ignore_ascii_case(repository)
    }
}

#[derive(Deserialize)]
struct Branch {
    #[serde(rename = "ref")]
    name: String,
    sha: String,
    repo: Option<Repository>,
}

#[derive(Deserialize)]
struct Pull {
    number: u64,
    state: String,
    draft: bool,
    user: Actor,
    base: Branch,
    head: Branch,
    mergeable: Option<bool>,
    mergeable_state: Option<String>,
    created_at: Option<String>,
}

impl Pull {
    fn eligible(&self, repository: &str) -> bool {
        self.user.login == BOT && self.open_for_main(repository)
    }

    fn open_for_main(&self, repository: &str) -> bool {
        self.state == "open"
            && !self.draft
            && self.base.name == BASE
            && self
                .head
                .repo
                .as_ref()
                .is_some_and(|head| head.matches(repository))
            && self
                .base
                .repo
                .as_ref()
                .is_some_and(|base| base.matches(repository))
            && valid_sha(&self.head.sha)
    }
}

#[derive(Deserialize)]
struct Workflow {
    id: u64,
    path: String,
    state: String,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    workflow_id: u64,
    run_attempt: u64,
    event: String,
    path: String,
    head_sha: String,
    head_branch: Option<String>,
    head_repository: Option<Repository>,
    repository: Repository,
    status: String,
    conclusion: Option<String>,
    display_title: Option<String>,
    actor: Option<Actor>,
    created_at: Option<String>,
    run_started_at: Option<String>,
}

impl Run {
    fn validation_dispatch(&self) -> bool {
        self.event == "workflow_dispatch"
            && self
                .display_title
                .as_deref()
                .is_some_and(|title| title.starts_with("validate #"))
    }
}

#[derive(Deserialize)]
struct RunList {
    workflow_runs: Vec<Run>,
}

#[derive(Deserialize)]
struct Job {
    name: String,
    head_sha: String,
    run_attempt: u64,
    status: String,
    conclusion: Option<String>,
    #[serde(default)]
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    name: String,
    status: String,
    conclusion: Option<String>,
}

#[derive(Deserialize)]
struct CheckRun {
    id: u64,
    name: String,
    head_sha: String,
    status: String,
    conclusion: Option<String>,
    details_url: Option<String>,
    app: Option<CheckApp>,
}

#[derive(Deserialize)]
struct CheckApp {
    slug: String,
}

#[derive(Deserialize)]
struct CommitStatus {
    context: String,
    state: String,
}
