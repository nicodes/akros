use akros_config::MergePolicy;
use akros_merge::{Engine, GitHub};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

const REPO: &str = "owner/app";
const MAIN: &str = "1111111111111111111111111111111111111111";
const HEAD: &str = "2222222222222222222222222222222222222222";
const INDEPENDENT_CI: &str =
    "jobs:\n  test: {runs-on: ubuntu-latest}\n  native: {runs-on: macos-latest}\n";
const CAPACITY_MESSAGE: &str =
    "The job was not acquired by Runner of type hosted even after multiple attempts";

struct Replay {
    run: Value,
    history: Vec<Value>,
    jobs: Vec<Value>,
    check: Value,
    notes: Vec<Value>,
    pull: Value,
    source: &'static str,
    fresh_attempt: Option<u64>,
    fresh_sibling: Option<Value>,
    history_reads: usize,
    run_reads: usize,
    writes: Vec<String>,
}

impl Replay {
    fn new(event: &str, branch: &str, head: &str) -> Self {
        let now = OffsetDateTime::now_utc();
        let run = json!({
            "id": 33, "workflow_id": 17, "run_attempt": 1, "event": event,
            "path": ".github/workflows/ci.yml", "head_branch": branch, "head_sha": head,
            "repository": {"full_name": REPO}, "head_repository": {"full_name": REPO},
            "status": "completed", "conclusion": "failure",
            "run_started_at": (now - Duration::minutes(20)).format(&Rfc3339).unwrap(),
            "created_at": (now - Duration::minutes(30)).format(&Rfc3339).unwrap(),
        });
        Self {
            history: vec![run.clone()],
            run,
            jobs: vec![
                json!({"id": 50, "name": "Test", "run_id": 33, "head_sha": head, "run_attempt": 1, "status": "completed", "conclusion": "success", "runner_id": 42, "steps": []}),
                json!({"id": 51, "name": "Build", "run_id": 33, "head_sha": head, "run_attempt": 1, "status": "completed", "conclusion": "cancelled", "runner_id": 0, "steps": []}),
            ],
            check: json!({
                "id": 51, "name": "Build", "head_sha": head, "status": "completed",
                "conclusion": "cancelled", "details_url": format!("https://github.com/{REPO}/actions/runs/33/job/51"),
                "app": {"slug": "github-actions"},
            }),
            notes: vec![
                json!({"path": ".github", "annotation_level": "failure", "message": CAPACITY_MESSAGE}),
                json!({"path": ".github", "annotation_level": "notice", "message": "Longer queue times"}),
            ],
            pull: json!({
                "number": 7, "state": "open", "draft": false, "user": {"login": "contributor"},
                "created_at": (now - Duration::hours(1)).format(&Rfc3339).unwrap(),
                "head": {"ref": branch, "sha": head, "repo": {"full_name": REPO}},
                "base": {"ref": "main", "sha": MAIN, "repo": {"full_name": REPO}},
            }),
            source: INDEPENDENT_CI,
            fresh_attempt: None,
            fresh_sibling: None,
            history_reads: 0,
            run_reads: 0,
            writes: vec![],
        }
    }

    fn recover(&mut self, trigger: Option<(u64, u64)>) {
        Engine::new(self, REPO, &MergePolicy::default())
            .unwrap()
            .retry_runner_capacity(MAIN, trigger)
            .unwrap();
    }
}

impl GitHub for Replay {
    fn request(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        assert!(body.is_none());
        let path = path.strip_prefix("repos/owner/app/").unwrap();
        let route = path.split('?').next().unwrap();
        Ok(match (method, route) {
            ("POST", "actions/jobs/51/rerun") => {
                self.writes.push(path.into());
                Value::Null
            }
            ("GET", "git/ref/heads/main") => json!({"object": {"sha": MAIN}}),
            ("GET", "actions/workflows/ci.yml") => json!({
                "id": 17, "path": ".github/workflows/ci.yml", "state": "active"
            }),
            ("GET", "actions/workflows/17/runs") => {
                self.history_reads += 1;
                if !path.contains(self.run["head_sha"].as_str().unwrap()) {
                    return Ok(json!({"workflow_runs": []}));
                }
                let mut history = self.history.clone();
                if self.history_reads > 1
                    && let Some(run) = &self.fresh_sibling
                {
                    history.push(run.clone());
                }
                json!({"workflow_runs": history})
            }
            ("GET", "actions/runs/33") => {
                self.run_reads += 1;
                let mut run = self.run.clone();
                if self.run_reads > 1
                    && let Some(attempt) = self.fresh_attempt
                {
                    run["run_attempt"] = json!(attempt);
                }
                run
            }
            ("GET", "actions/runs/33/jobs") => {
                assert!(path.contains("filter=all"));
                json!({"jobs": self.jobs})
            }
            ("GET", "contents/.github/workflows/ci.yml") => {
                assert_eq!(path.split('=').nth(1), self.run["head_sha"].as_str());
                json!({
                    "path": route.strip_prefix("contents/").unwrap(), "type": "file",
                    "content": STANDARD.encode(self.source), "encoding": "base64",
                })
            }
            ("GET", "pulls") => json!([self.pull]),
            ("GET", "check-runs/51") => self.check.clone(),
            ("GET", "check-runs/51/annotations") => json!(self.notes),
            ("GET", route) if route == format!("commits/{HEAD}/pulls") => json!([self.pull]),
            _ => panic!("unexpected {method} {path}"),
        })
    }
}

#[test]
fn retries_only_the_cancelled_ci_job_on_current_pull_request_or_main() {
    let mut pull = Replay::new("pull_request", "feature", HEAD);
    pull.recover(Some((33, 1)));
    assert_eq!(pull.writes, ["actions/jobs/51/rerun"]);

    for (event, branch, sha) in [("push", "main", MAIN), ("pull_request", "feature", HEAD)] {
        let mut sweep = Replay::new(event, branch, sha);
        sweep.recover(None);
        assert_eq!(sweep.writes, ["actions/jobs/51/rerun"]);
    }
}

#[test]
fn requires_exact_github_runner_evidence_and_no_other_failed_job() {
    for case in [
        "message",
        "runner",
        "steps",
        "provider",
        "other-job",
        "other-annotation",
        "dependent-job",
        "reusable-workflow",
        "stale-job",
    ] {
        let mut replay = Replay::new("pull_request", "feature", HEAD);
        match case {
            "message" => replay.notes[0]["message"] = json!("Job was cancelled"),
            "runner" => replay.jobs[1]["runner_id"] = json!(21),
            "steps" => replay.jobs[1]["steps"] = json!([{"name": "Run tests"}]),
            "provider" => replay.check["app"]["slug"] = json!("third-party"),
            "other-job" => replay.jobs[0]["conclusion"] = json!("failure"),
            "other-annotation" => replay.notes[1]["annotation_level"] = json!("failure"),
            "dependent-job" => replay.source = "jobs:\n  test: {needs: native}\n  native: {}",
            "reusable-workflow" => {
                replay.source = "jobs:\n  native: {uses: ./.github/workflows/native.yml}"
            }
            "stale-job" => replay.jobs[1]["run_id"] = json!(22),
            _ => unreachable!(),
        }
        replay.recover(Some((33, 1)));
        assert!(replay.writes.is_empty(), "{case}");
    }
}

#[test]
fn enforces_commit_budget_cooldown_and_current_attempt() {
    for case in [
        "retry-limit",
        "commit-limit",
        "other-event-limit",
        "cooldown",
        "superseded",
        "rerun-race",
        "sibling-race",
        "older-success",
        "older-active",
        "older-in-cooldown",
        "stale-event",
        "expired",
        "pr-moved",
        "base-moved",
        "pr-closed",
        "pr-opened-later",
        "fork",
        "deploy",
    ] {
        let mut replay = Replay::new("pull_request", "feature", HEAD);
        match case {
            "retry-limit" => replay.run["run_attempt"] = json!(3),
            "commit-limit" | "other-event-limit" => {
                let mut other = replay.run.clone();
                other["id"] = json!(32);
                other["run_attempt"] = json!(2);
                if case == "other-event-limit" {
                    other["event"] = json!("schedule");
                    other["head_branch"] = json!("main");
                }
                replay.history.push(other);
            }
            "cooldown" => {
                replay.run["run_started_at"] =
                    json!(OffsetDateTime::now_utc().format(&Rfc3339).unwrap())
            }
            "superseded" => {
                let mut other = replay.run.clone();
                other["id"] = json!(34);
                replay.history.push(other);
            }
            "rerun-race" => replay.fresh_attempt = Some(2),
            "sibling-race" => {
                let mut other = replay.run.clone();
                other["id"] = json!(34);
                replay.fresh_sibling = Some(other);
            }
            "older-success" | "older-active" | "older-in-cooldown" => {
                let mut other = replay.run.clone();
                other["id"] = json!(32);
                match case {
                    "older-success" => other["conclusion"] = json!("success"),
                    "older-active" => other["status"] = json!("in_progress"),
                    _ => {
                        other["run_started_at"] =
                            json!(OffsetDateTime::now_utc().format(&Rfc3339).unwrap())
                    }
                }
                replay.history.push(other);
            }
            "stale-event" => replay.run["run_attempt"] = json!(2),
            "expired" => {
                replay.run["created_at"] = json!(
                    (OffsetDateTime::now_utc() - Duration::days(31))
                        .format(&Rfc3339)
                        .unwrap()
                )
            }
            "pr-moved" => replay.pull["head"]["sha"] = json!(MAIN),
            "base-moved" => replay.pull["base"]["sha"] = json!(HEAD),
            "pr-closed" => replay.pull["state"] = json!("closed"),
            "pr-opened-later" => {
                replay.pull["created_at"] =
                    json!(OffsetDateTime::now_utc().format(&Rfc3339).unwrap())
            }
            "fork" => replay.run["head_repository"]["full_name"] = json!("contributor/app"),
            "deploy" => replay.run["path"] = json!(".github/workflows/deploy.yml"),
            _ => unreachable!(),
        }
        replay.recover(Some((33, 1)));
        assert!(replay.writes.is_empty(), "{case}");
    }
}

#[test]
fn accepts_a_second_attempt_with_successful_jobs_carried_from_the_first() {
    let mut replay = Replay::new("pull_request", "feature", HEAD);
    replay.run["run_attempt"] = json!(2);
    replay.history = vec![replay.run.clone()];
    let mut previous = replay.jobs[1].clone();
    previous["id"] = json!(49);
    replay.jobs.push(previous);
    replay.jobs[1]["run_attempt"] = json!(2);
    replay.recover(Some((33, 2)));
    assert_eq!(replay.writes, ["actions/jobs/51/rerun"]);

    replay.jobs[0]["conclusion"] = json!("failure");
    replay.writes.clear();
    replay.recover(Some((33, 2)));
    assert!(replay.writes.is_empty());
}

#[test]
fn a_newer_success_is_authoritative_during_a_scheduled_sweep() {
    let mut replay = Replay::new("pull_request", "feature", HEAD);
    let mut success = replay.run.clone();
    success["id"] = json!(34);
    success["conclusion"] = json!("success");
    replay.history.push(success);
    replay.recover(None);
    assert!(replay.writes.is_empty());
}
