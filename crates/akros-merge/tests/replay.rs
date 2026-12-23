use akros_config::{ACTION, MergePolicy};
use akros_merge::{Engine, GitHub, State};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const REPO: &str = "owner/app";
const BASE: &str = "1111111111111111111111111111111111111111";
const HEAD: &str = "2222222222222222222222222222222222222222";
const MERGE: &str = "3333333333333333333333333333333333333333";
const TREE: &str = "4444444444444444444444444444444444444444";

#[derive(Default)]
struct Replay {
    merged: bool,
    draft: bool,
    skipped: bool,
    running_check: bool,
    main_failure: bool,
    main_ci: Option<&'static str>,
    main_hours: i64,
    issue_hours: i64,
    behind: bool,
    rebase_comment_hours: Option<i64>,
    proposed_validation: Option<&'static str>,
    wrong_tree: bool,
    wrong_parent: bool,
    ci_inputs: Option<&'static str>,
    deploy_inputs: Option<&'static str>,
    deploy: bool,
    deploy_proof: bool,
    no_delivery: bool,
    no_deploy_test: bool,
    deploy_result: Option<&'static str>,
    pause_open: bool,
    verify: Option<&'static str>,
    reject_dispatch: bool,
    unrecognized_signer: bool,
    akros_release: Option<&'static str>,
    mergeability_pending: usize,
    pull_reads: usize,
    deny_workflow_permission: bool,
    age_days: Option<i64>,
    release: Option<&'static str>,
    last_read: String,
    writes: Vec<(String, Value)>,
}

impl GitHub for Replay {
    fn request(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        if let Some(release) = self.akros_release
            && let Some(endpoint) = path.strip_prefix("repos/nicodes/akros/")
        {
            assert_eq!(method, "GET");
            return match endpoint {
                "releases/tags/v0.0.2" => Ok(json!({
                    "tag_name": "v0.0.2", "draft": false, "prerelease": false,
                    "immutable": release == "immutable", "published_at": "2026-12-01T00:00:00Z"
                })),
                "git/ref/tags/v0.0.2" => Ok(json!({"object": {
                    "type": "tag", "sha": TREE
                }})),
                endpoint if endpoint == format!("git/tags/{TREE}") => Ok(json!({"object": {
                    "type": "commit", "sha": if release == "different-sha" { BASE } else { MERGE }
                }})),
                _ => Err("unexpected release endpoint".into()),
            };
        }
        let endpoint = path
            .strip_prefix("repos/owner/app")
            .ok_or("unexpected repository")?;
        // GitHub leaves completed runs out of lists that it filters by status.
        assert!(!endpoint.contains("status="), "{endpoint}");
        let route = endpoint.split('?').next().unwrap();
        if method != "GET" {
            let body = body.ok_or("expected JSON body")?.clone();
            self.writes.push((route.to_owned(), body.clone()));
            return match (method, route) {
                ("PUT", "/pulls/7/merge") => {
                    assert_eq!(body, json!({"sha": HEAD, "merge_method": "merge"}));
                    assert_eq!(self.last_read, "/actions/workflows/release.yml/runs");
                    if self.deny_workflow_permission {
                        return Err("GitHub denied workflow permission (HTTP 403)".into());
                    }
                    self.merged = true;
                    Ok(json!({"merged": true, "sha": MERGE}))
                }
                ("POST", "/actions/workflows/17/dispatches") => {
                    if self.merged {
                        assert_eq!(body, json!({"ref": "main", "inputs": {"source": MERGE}}));
                    } else {
                        assert_eq!(
                            body,
                            json!({"ref": "main", "inputs": {
                            "source": BASE, "pr": "7", "head": HEAD,
                            }})
                        );
                    }
                    if self.reject_dispatch {
                        return Err("GitHub rejected workflow inputs (HTTP 422)".into());
                    }
                    Ok(Value::Null)
                }
                ("POST", "/actions/workflows/18/dispatches") => {
                    assert!(self.merged);
                    assert_eq!(body, json!({"ref": "main", "inputs": {"source": MERGE}}));
                    Ok(Value::Null)
                }
                ("POST", "/actions/workflows/19/dispatches") => {
                    assert!(self.merged);
                    assert_eq!(body, json!({"ref": "main", "inputs": {"source": MERGE}}));
                    Ok(Value::Null)
                }
                ("POST", "/issues") => Ok(Value::Null),
                ("POST", "/issues/8/comments") | ("PATCH", "/issues/8") => Ok(Value::Null),
                ("POST", "/issues/7/comments") => Ok(Value::Null),
                ("POST", "/issues/7/labels") => Ok(Value::Null),
                _ => Err(format!("unexpected write {method} {route}").into()),
            };
        }
        self.last_read = route.to_owned();
        let repository = json!({"full_name": REPO});
        let value = match route {
            "" => json!({"allow_merge_commit": true}),
            "/git/ref/heads/main" => {
                json!({"object": {"sha": if self.merged { MERGE } else { BASE }}})
            }
            "/pulls/7" => {
                self.pull_reads += 1;
                let mergeable = (self.pull_reads > self.mergeability_pending).then_some(true);
                json!({
                    "number": 7, "state": "open", "draft": self.draft, "user": {"login": "dependabot[bot]"},
                    "base": {"ref": "main", "sha": BASE, "repo": repository},
                    "head": {"ref": "dependabot/cargo/example", "sha": HEAD, "repo": repository},
                    "mergeable": mergeable, "mergeable_state": "clean",
                    "created_at": (OffsetDateTime::now_utc() - time::Duration::days(self.age_days.unwrap_or(1)))
                        .format(&Rfc3339).unwrap()
                })
            }
            "/labels" => json!([{"name": "akros:review"}]),
            "/issues/7/labels" => json!([]),
            "/pulls/7/commits" => json!([{
                "sha": HEAD, "author": {"login": "dependabot[bot]"},
                "committer": {"login": if self.unrecognized_signer { "contributor" } else { "web-flow" }},
                "commit": {"verification": {"verified": true, "reason": "valid"},
                    "committer": {"email": "noreply@github.com"},
                    "message": format!("Update dependency\n---\nupdated-dependencies:\n- dependency-name: {}\n  dependency-version: 1.2.3\n  update-type: version-update:semver-patch\n...\n",
                        if self.akros_release.is_some() { ACTION } else { "example" })}
            }]),
            "/pulls/7/files" if self.akros_release.is_some() => {
                json!([{"filename": ".akros/action.yml", "status": "modified", "additions": 1, "deletions": 1,
                    "patch": format!("@@ -2 +2 @@\n-    - uses: {ACTION}@{BASE}  # v0.0.1\n+    - uses: {ACTION}@{MERGE}  # v0.0.2\n")}])
            }
            "/pulls/7/files" => {
                json!([{"filename": "Cargo.lock", "status": "modified", "additions": 2, "deletions": 2}])
            }
            "/actions/workflows/ci.yml" => {
                let state = if self.main_ci == Some("inactive") { "disabled_manually" } else { "active" };
                json!({"id": 17, "state": state, "path": ".github/workflows/ci.yml"})
            }
            "/actions/workflows/deploy.yml" => {
                json!({"id": 18, "state": "active", "path": ".github/workflows/deploy.yml"})
            }
            "/actions/workflows/verify-production.yml" if self.verify.is_some() => {
                json!({"id": 19, "state": "active", "path": ".github/workflows/verify-production.yml"})
            }
            "/actions/workflows/verify-production.yml"
            | "/actions/workflows/verify-public-release.yml" => {
                return Err("Not Found (HTTP 404)".into());
            }
            "/contents/.github/workflows/verify-production.yml" => {
                assert!(endpoint.ends_with(&format!("?ref={BASE}")));
                let yaml = format!(
                    "on:\n  workflow_dispatch:\n    inputs: {{{}}}\n",
                    self.verify.unwrap()
                );
                json!({"type": "file", "path": ".github/workflows/verify-production.yml",
                    "encoding": "base64", "content": STANDARD.encode(yaml)})
            }
            "/contents/akros.toml" => {
                assert!(endpoint.ends_with(&format!("?ref={BASE}")));
                let delivery = if self.no_delivery { "" } else { "delivery = 'komizo'\n" };
                json!({"type": "file", "path": "akros.toml", "encoding": "base64",
                    "content": STANDARD.encode(format!("version = 1\nstack = 'godot-game'\n{delivery}"))})
            }
            "/contents/.github/workflows/ci.yml" | "/contents/.github/workflows/deploy.yml" => {
                assert!(endpoint.ends_with(&format!("?ref={BASE}")));
                let yaml = if route.ends_with("ci.yml") {
                    let inputs = self.ci_inputs.unwrap_or("source: {}, head: {}, pr: {}");
                    let push = if self.deploy_proof { "" } else { "  push: {branches: [main]}\n" };
                    format!("on:\n{push}  workflow_dispatch:\n    inputs: {{{inputs}}}\n")
                } else if self.deploy_proof {
                    let deploy = include_str!("../../../templates/delivery/deploy.yml");
                    if self.no_deploy_test {
                        deploy.replace("mise run test", "mise run test:lint")
                    } else {
                        deploy.to_owned()
                    }
                } else if self.deploy {
                    let inputs = self.deploy_inputs.unwrap_or("source: {}");
                    format!("on:\n  workflow_dispatch:\n    inputs: {{{inputs}}}\n")
                } else {
                    return Err("Not Found (HTTP 404)".into());
                };
                json!({"type": "file", "path": route.trim_start_matches("/contents/"),
                    "encoding": "base64", "content": STANDARD.encode(yaml)})
            }
            "/actions/workflows/17/runs" => {
                let pr = endpoint.contains("event=pull_request");
                let mut runs = vec![json!({"id": 33, "workflow_id": 17, "run_attempt": 1,
                    "event": if pr { "pull_request" } else { "push" }, "path": ".github/workflows/ci.yml",
                    "head_sha": if pr { HEAD } else { BASE }, "head_repository": repository, "repository": repository,
                    "status": "completed", "conclusion": if self.main_failure && !pr { "failure" } else { "success" }})];
                match self.main_ci {
                    Some("absent") if !pr => runs.clear(),
                    Some("running") if !pr => {
                        runs[0]["status"] = json!("in_progress");
                        runs[0]["conclusion"] = Value::Null;
                    }
                    Some("cancelled") if !pr => runs[0]["conclusion"] = json!("cancelled"),
                    Some("newer-failure") if !pr => {
                        let mut run = runs[0].clone();
                        run["id"] = json!(34);
                        run["head_sha"] = json!(HEAD);
                        run["conclusion"] = json!("failure");
                        runs.push(run);
                    }
                    _ => {}
                }
                if !pr && let Some(proof) = self.proposed_validation {
                    let base = if proof == "wrong-base" { HEAD } else { BASE };
                    runs.push(json!({"id": 34, "workflow_id": 17, "run_attempt": 1,
                        "event": "workflow_dispatch", "path": ".github/workflows/ci.yml",
                        "head_sha": BASE, "head_repository": repository, "repository": repository,
                        "display_title": format!("validate #7 {HEAD} {base}"),
                        "actor": {"login": if proof == "wrong-actor" { "user" } else { "github-actions[bot]" }},
                        "status": if proof == "pending" { "in_progress" } else { "completed" },
                        "conclusion": if proof == "failed" { "failure" } else { "success" }
                    }));
                }
                json!({"workflow_runs": runs})
            }
            "/actions/workflows/18/runs" => {
                assert!(self.deploy_proof);
                assert!(endpoint.ends_with(&format!("?branch=main&head_sha={BASE}&per_page=100&page=1")));
                let result = self.deploy_result.unwrap_or("success");
                let mut run = json!({"id": 35, "workflow_id": 18, "run_attempt": 1,
                    "event": "push", "path": ".github/workflows/deploy.yml",
                    "head_sha": BASE, "head_branch": "main", "head_repository": repository,
                    "repository": repository, "status": "completed", "conclusion": "success"});
                let mut runs = Vec::new();
                match result {
                    "absent" => return Ok(json!({"workflow_runs": []})),
                    "wrong-sha" => run["head_sha"] = json!(HEAD),
                    "wrong-branch" => run["head_branch"] = json!("other"),
                    "wrong-path" => run["path"] = json!(".github/workflows/other.yml"),
                    "wrong-workflow" => run["workflow_id"] = json!(17),
                    "wrong-repo" => run["repository"]["full_name"] = json!("owner/other"),
                    "pr" => run["event"] = json!("pull_request"),
                    "dispatch" => run["event"] = json!("workflow_dispatch"),
                    "running" => {
                        runs.push(run.clone());
                        run["run_attempt"] = json!(2);
                        run["status"] = json!("in_progress");
                        run["conclusion"] = Value::Null;
                    }
                    "cancelled" | "skipped" | "failure" => {
                        runs.push(run.clone());
                        run["id"] = json!(36);
                        run["conclusion"] = json!(result);
                    }
                    _ => {}
                }
                runs.push(run);
                json!({"workflow_runs": runs})
            }
            "/actions/workflows/release.yml/runs" => {
                let since = (OffsetDateTime::now_utc() - time::Duration::days(35)).date();
                assert!(endpoint.ends_with(&format!(
                    "?branch=main&created=%3E%3D{since}&per_page=100&page=1"
                )));
                let mut run = json!({"id": 40, "workflow_id": 20, "run_attempt": 1,
                    "event": "workflow_dispatch", "path": ".github/workflows/release.yml",
                    "head_sha": BASE, "head_branch": "main", "head_repository": repository,
                    "repository": repository, "status": "in_progress", "conclusion": null});
                match self.release {
                    None => return Err("Not Found (HTTP 404)".into()),
                    Some("unavailable") => return Err("Server Error (HTTP 502)".into()),
                    Some("finished") => {
                        run["status"] = json!("completed");
                        run["conclusion"] = json!("failure");
                    }
                    Some("other-branch") => run["head_branch"] = json!("other"),
                    Some("other-repository") => run["repository"]["full_name"] = json!("owner/other"),
                    Some("other-workflow") => run["path"] = json!(".github/workflows/other.yml"),
                    Some("queued" | "waiting" | "requested" | "pending") => {
                        run["status"] = json!(self.release);
                    }
                    _ => {}
                }
                json!({"workflow_runs": [run]})
            }
            "/actions/runs/35/attempts/1/jobs" => json!({"jobs": [{
                "name": "packet", "head_sha": BASE, "run_attempt": 1, "status": "completed",
                "conclusion": if self.deploy_result == Some("skipped-job") { "skipped" } else { "success" }
            }]}),
            "/issues" if self.pause_open => json!([{
                "number": 8, "title": "akros: main is red — merges paused",
                "body": "<!-- akros:main-paused -->", "user": {"login": "github-actions[bot]"},
                "created_at": hours_ago(self.issue_hours)
            }]),
            "/issues" | "/issues/8/comments" => json!([]),
            "/issues/7/comments" => json!(self.rebase_comment_hours.map(|hours| json!({
                "body": format!("@dependabot rebase\n\n<!-- akros:rebase:{HEAD} -->"),
                "user": {"login": "github-actions[bot]"},
                "created_at": (OffsetDateTime::now_utc() - time::Duration::hours(hours)).format(&Rfc3339).unwrap()
            })).into_iter().collect::<Vec<_>>()),
            "/actions/runs/33/attempts/1/jobs" => {
                json!({"jobs": [{"name": "Validate", "head_sha": HEAD,"run_attempt": 1, "status": "completed", "conclusion": if self.skipped { "skipped" } else { "success" }}]})
            }
            "/actions/runs/34/attempts/1/jobs" => json!({"jobs": [{
                "name": "Validate dependency merge", "head_sha": BASE, "run_attempt": 1, "status": "completed",
                "conclusion": if self.proposed_validation == Some("skipped-job") { "skipped" } else { "success" },
                "steps": [{
                    "name": format!("Validated tree {TREE}"), "status": "completed",
                    "conclusion": if self.proposed_validation == Some("skipped-step") { "skipped" } else { "success" }
                }]
            }]}),
            path if path == format!("/commits/{HEAD}/check-runs") && self.running_check => {
                json!({"check_runs": [{"id": 88, "name": "Validate", "head_sha": HEAD,
                    "status": "in_progress", "details_url": format!("https://github.com/{REPO}/actions/runs/99/job/88"),
                    "app": {"slug": "github-actions"}}]})
            }
            path if path == format!("/commits/{HEAD}/check-runs") => json!({"check_runs": []}),
            path if path == format!("/commits/{HEAD}/statuses") => json!([]),
            path if path == format!("/commits/{HEAD}/pulls") => json!([{
                "number": 7, "state": "open", "draft": self.draft, "user": {"login": "dependabot[bot]"},
                "base": {"ref": "main", "sha": BASE, "repo": repository},
                "head": {"ref": "dependabot/cargo/example", "sha": HEAD, "repo": repository}
            }]),
            path if path == format!("/compare/{BASE}...{HEAD}") => {
                json!({"behind_by": u8::from(self.behind), "merge_base_commit": {"sha": BASE}})
            }
            path if path == format!("/git/commits/{BASE}") => {
                json!({"committer": {"date": hours_ago(self.main_hours)}})
            }
            path if path == format!("/git/commits/{HEAD}") => json!({"tree": {"sha": TREE}}),
            path if path == format!("/git/commits/{MERGE}") => {
                json!({"parents": [{"sha": if self.wrong_parent { TREE } else { BASE }}, {"sha": HEAD}], "tree": {"sha": if self.wrong_tree { HEAD } else { TREE }}})
            }
            _ => return Err(format!("unexpected read {route}").into()),
        };
        Ok(value)
    }
}

fn hours_ago(hours: i64) -> String {
    (OffsetDateTime::now_utc() - time::Duration::hours(hours))
        .format(&Rfc3339)
        .unwrap()
}

#[test]
fn r_merge_retries_pending_mergeability() {
    let policy = MergePolicy::default();
    let mut replay = Replay {
        mergeability_pending: 1,
        ..Replay::default()
    };
    let report = Engine::new(&mut replay, REPO, &policy)
        .unwrap()
        .inspect(7)
        .unwrap();
    assert_eq!(report.state, State::Ready);
    assert_eq!(replay.pull_reads, 3);
    assert!(replay.writes.is_empty());
}

#[test]
fn r_merge_labels_workflow_permission_denials_and_expired_rebases_for_review() {
    let policy = MergePolicy::default();
    for (mut replay, reason) in [
        (
            Replay {
                deny_workflow_permission: true,
                ..Replay::default()
            },
            "workflow permission",
        ),
        (
            Replay {
                behind: true,
                age_days: Some(31),
                ..Replay::default()
            },
            "over 30 days old",
        ),
    ] {
        let report = Engine::new(&mut replay, REPO, &policy)
            .unwrap()
            .apply(7, BASE)
            .unwrap();
        assert_eq!(report.state, State::Review);
        assert!(report.reason.contains(reason));
        assert!(!replay.merged);
        let [label, comment] = &replay.writes[replay.writes.len() - 2..] else {
            panic!("expected a review label and comment");
        };
        assert_eq!(
            label,
            &(
                "/issues/7/labels".into(),
                json!({"labels": ["akros:review"]})
            )
        );
        assert_eq!(comment.0, "/issues/7/comments");
        let text = comment.1["body"].as_str().unwrap();
        assert!(text.contains(reason));
        assert!(text.contains(&format!("<!-- akros:review:{HEAD} -->")));
        assert!(!text.contains("@dependabot rebase"));
    }
}

#[test]
fn r_merge_excludes_unrecognized_committers() {
    let policy = MergePolicy::default();
    let mut replay = Replay {
        unrecognized_signer: true,
        ..Replay::default()
    };
    let report = Engine::new(&mut replay, REPO, &policy)
        .unwrap()
        .apply(7, BASE)
        .unwrap();
    assert_eq!(report.state, State::Excluded);
    assert!(report.reason.contains("web-flow"));
    assert!(replay.writes.is_empty());
}

#[test]
fn r_merge_requires_the_pin_to_match_its_published_release() {
    let policy = MergePolicy::default();
    for (release, state, reason) in [
        ("different-sha", State::Review, "SHA does not match"),
        ("mutable", State::Ready, "passed dependency validation"),
        ("immutable", State::Ready, "passed dependency validation"),
        ("matching", State::Ready, "passed dependency validation"),
    ] {
        let mut replay = Replay {
            akros_release: Some(release),
            ..Replay::default()
        };
        let report = Engine::new(&mut replay, REPO, &policy)
            .unwrap()
            .inspect(7)
            .unwrap();
        assert_eq!(report.state, state);
        assert!(report.reason.contains(reason), "{}", report.reason);
        assert!(replay.writes.is_empty());
    }
}

#[test]
fn r_merge_rebase_requests_once_and_releases_a_stuck_pr() {
    let policy = MergePolicy::default();
    for (hours, expected, writes) in [
        (None, State::RebaseRequested, 1),
        (Some(1), State::Waiting, 0),
        (Some(7), State::Blocked, 0),
    ] {
        let mut replay = Replay {
            behind: true,
            rebase_comment_hours: hours,
            ..Replay::default()
        };
        let report = Engine::new(&mut replay, REPO, &policy)
            .unwrap()
            .apply(7, BASE)
            .unwrap();
        assert_eq!(report.state, expected);
        assert_eq!(replay.writes.len(), writes);
    }
}

#[test]
fn r_merge_stale_proof_requires_an_exact_successful_bot_dispatch() {
    let policy = MergePolicy {
        validate_stale: true,
        ..MergePolicy::default()
    };
    for (proof, expected, writes) in [
        (None, State::ValidationRequested, 1),
        (Some("wrong-base"), State::ValidationRequested, 1),
        (Some("wrong-actor"), State::ValidationRequested, 1),
        (Some("pending"), State::Waiting, 0),
        (Some("failed"), State::Blocked, 0),
        (Some("skipped-job"), State::Blocked, 0),
        (Some("skipped-step"), State::Blocked, 0),
        (Some("valid"), State::Merged, 2),
    ] {
        let mut replay = Replay {
            behind: true,
            proposed_validation: proof,
            ..Replay::default()
        };
        let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
        assert!(engine.reconcile_main(BASE).unwrap().is_none());
        assert_eq!(engine.apply(7, BASE).unwrap().state, expected);
        assert_eq!(replay.writes.len(), writes);
    }
}

#[test]
fn r_merge_pause_uses_latest_main_result_and_opens_one_issue() {
    let policy = MergePolicy::default();
    let mut replay = Replay {
        main_failure: true,
        ..Replay::default()
    };
    let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
    assert!(engine.reconcile_main(BASE).unwrap().is_some());
    assert_eq!(replay.writes.len(), 1);
    assert_eq!(replay.writes[0].0, "/issues");
    assert!(replay.writes[0].1["body"].as_str().unwrap().contains(BASE));

    let mut replay = Replay::default();
    let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
    assert!(engine.reconcile_main(BASE).unwrap().is_none());
    assert!(replay.writes.is_empty());
}

#[test]
fn r_merge_each_pause_has_a_reason() {
    let policy = MergePolicy::default();
    let runs = format!("https://github.com/{REPO}/actions/runs");
    for (main_ci, reason, writes) in [
        ("absent", format!("CI has no run on main for {BASE}"), 0),
        (
            "running",
            format!("CI has not finished on main for {BASE}: {runs}/33"),
            0,
        ),
        (
            "cancelled",
            format!("CI cancelled on main for {BASE}: {runs}/33"),
            0,
        ),
        (
            "newer-failure",
            format!("CI failed on main for {HEAD}: {runs}/34"),
            1,
        ),
        ("inactive", "ci.yml is not active".to_owned(), 0),
    ] {
        let mut replay = Replay {
            main_ci: Some(main_ci),
            ..Replay::default()
        };
        let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
        let pause = engine.reconcile_main(BASE).unwrap().unwrap();
        assert_eq!(pause.reason, reason);
        assert!(!pause.fails("schedule"), "{main_ci}");
        assert_eq!(replay.writes.len(), writes, "{main_ci}");
    }
    let mut replay = Replay::default();
    let pause = Engine::new(&mut replay, REPO, &policy)
        .unwrap()
        .reconcile_main(MERGE)
        .unwrap()
        .unwrap();
    assert!(
        pause.reason.starts_with("main moved from "),
        "{}",
        pause.reason
    );
}

#[test]
fn r_merge_pause_is_as_old_as_the_main_commit_or_the_open_issue() {
    let policy = MergePolicy::default();
    for (main_hours, issue, overdue) in [
        (23, None, false),
        (25, None, true),
        (1, Some(23), false),
        (1, Some(25), true),
    ] {
        let mut replay = Replay {
            main_ci: Some("absent"),
            main_hours,
            pause_open: issue.is_some(),
            issue_hours: issue.unwrap_or_default(),
            ..Replay::default()
        };
        let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
        let pause = engine.reconcile_main(BASE).unwrap().unwrap();
        assert_eq!(pause.fails("schedule"), overdue, "{main_hours} {issue:?}");
        assert!(!pause.fails("workflow_run"));
        assert!(replay.writes.is_empty());
    }
}

#[test]
fn r_merge_recovery_closes_the_pause_issue() {
    let policy = MergePolicy::default();
    let mut replay = Replay {
        pause_open: true,
        ..Replay::default()
    };
    let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
    assert!(engine.reconcile_main(BASE).unwrap().is_none());
    let [(comments, _), (issue, state)] = replay.writes.as_slice() else {
        panic!("expected a comment and a closed issue");
    };
    assert_eq!(comments, "/issues/8/comments");
    assert_eq!(issue, "/issues/8");
    assert_eq!(state["state"], "closed");
}

#[test]
fn r_merge_requires_the_latest_exact_main_deploy_and_its_successful_test_job() {
    let policy = MergePolicy::default();
    for result in [
        "absent",
        "wrong-sha",
        "wrong-branch",
        "wrong-path",
        "wrong-workflow",
        "wrong-repo",
        "pr",
        "failure",
        "cancelled",
        "skipped",
        "running",
        "skipped-job",
    ] {
        let mut replay = Replay {
            deploy_proof: true,
            deploy_result: Some(result),
            ..Replay::default()
        };
        let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
        assert!(engine.reconcile_main(BASE).unwrap().is_some(), "{result}");
        assert_eq!(
            engine.apply(7, BASE).unwrap().state,
            State::Paused,
            "{result}"
        );
        if result == "failure" {
            let [(path, issue)] = replay.writes.as_slice() else {
                panic!("expected a pause issue");
            };
            assert_eq!(path, "/issues");
            assert!(
                issue["body"]
                    .as_str()
                    .unwrap()
                    .contains("Final-source Deploy failed")
            );
        } else {
            assert!(replay.writes.is_empty(), "{result}: {:?}", replay.writes);
        }
    }
}

#[test]
fn r_merge_deploy_proof_resumes_and_dispatches_deploy_then_verification() {
    let policy = MergePolicy::default();
    let mut replay = Replay {
        deploy_proof: true,
        deploy_result: Some("dispatch"),
        pause_open: true,
        verify: Some("source: {}"),
        ..Replay::default()
    };
    let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
    assert!(engine.reconcile_main(BASE).unwrap().is_none());
    assert_eq!(engine.apply(7, BASE).unwrap().state, State::Merged);
    assert_eq!(
        replay
            .writes
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        [
            "/issues/8/comments",
            "/issues/8",
            "/pulls/7/merge",
            "/actions/workflows/18/dispatches",
            "/actions/workflows/19/dispatches"
        ]
    );
    assert!(
        replay.writes[0].1["body"]
            .as_str()
            .unwrap()
            .contains("Final-source Deploy passed")
    );
}

#[test]
fn r_merge_deploy_proof_requires_delivery_and_verifies_the_merged_tree() {
    let policy = MergePolicy::default();
    for (no_delivery, message) in [(true, "Configure delivery"), (false, "runs mise run setup")] {
        let mut replay = Replay {
            deploy_proof: true,
            no_delivery,
            no_deploy_test: !no_delivery,
            ..Replay::default()
        };
        let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
        assert!(
            engine
                .reconcile_main(BASE)
                .unwrap_err()
                .to_string()
                .contains(message)
        );
        assert!(engine.apply(7, BASE).is_err());
        assert!(replay.writes.is_empty());
    }
    for wrong_parent in [true, false] {
        let mut replay = Replay {
            deploy_proof: true,
            wrong_parent,
            wrong_tree: !wrong_parent,
            ..Replay::default()
        };
        let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
        assert_eq!(engine.apply(7, BASE).unwrap().state, State::DeliveryError);
        assert_eq!(replay.writes.len(), 2);
        assert_eq!(replay.writes[1].0, "/issues");
    }
}

#[test]
fn r_merge_deploy_proof_keeps_proposed_merge_validation_in_ci() {
    let policy = MergePolicy {
        validate_stale: true,
        ..MergePolicy::default()
    };
    let mut replay = Replay {
        deploy_proof: true,
        behind: true,
        ..Replay::default()
    };
    let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
    assert_eq!(
        engine.apply(7, BASE).unwrap().state,
        State::ValidationRequested
    );
    assert_eq!(replay.writes[0].0, "/actions/workflows/17/dispatches");
}

#[test]
fn r_merge_checks_exclude_only_the_current_run_by_id() {
    let policy = MergePolicy::default();
    for (run, state) in [(99, State::Ready), (98, State::Waiting)] {
        let mut replay = Replay {
            running_check: true,
            ..Replay::default()
        };
        let report = Engine::new(&mut replay, REPO, &policy)
            .unwrap()
            .with_current_run(run)
            .inspect(7)
            .unwrap();
        assert_eq!(report.state, state);
    }
}

#[test]
fn r_merge_lookup_finds_only_eligible_prs_for_exact_workflow_head() {
    let policy = MergePolicy::default();
    for (draft, expected) in [(false, Some(7)), (true, None)] {
        let mut replay = Replay {
            draft,
            ..Replay::default()
        };
        let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
        assert_eq!(engine.candidate_for_head(HEAD).unwrap(), expected);
        assert!(engine.candidate_for_head("main").is_err());
    }
}

#[test]
fn r_merge_final_only_a_verified_tree_dispatches_final_source_ci() {
    let policy = MergePolicy::default();
    let mut replay = Replay::default();
    let report = Engine::new(&mut replay, REPO, &policy)
        .unwrap()
        .apply(7, BASE)
        .unwrap();
    assert_eq!(report.state, State::Merged);
    assert_eq!(report.merge_commit.as_deref(), Some(MERGE));
    assert_eq!(replay.writes.len(), 2);

    let mut replay = Replay {
        wrong_tree: true,
        ..Replay::default()
    };
    let report = Engine::new(&mut replay, REPO, &policy)
        .unwrap()
        .apply(7, BASE)
        .unwrap();
    assert_eq!(report.state, State::DeliveryError);
    assert_eq!(replay.writes.len(), 2);
    assert_eq!(replay.writes[1].0, "/issues");
}

#[test]
fn r_merge_checks_both_dispatch_contracts_before_merging() {
    let policy = MergePolicy::default();
    for (ci_inputs, deploy_inputs, expected) in [
        (Some(""), None, Some("ci.yml")),
        (
            None,
            Some("production: {required: true}"),
            Some("deploy.yml"),
        ),
        (None, None, None),
    ] {
        let mut replay = Replay {
            ci_inputs,
            deploy_inputs,
            deploy: true,
            ..Replay::default()
        };
        let report = Engine::new(&mut replay, REPO, &policy)
            .unwrap()
            .apply(7, BASE)
            .unwrap();
        if let Some(path) = expected {
            assert_eq!(report.state, State::Blocked);
            assert!(report.reason.contains(path));
            assert!(replay.writes.is_empty());
        } else {
            assert_eq!(report.state, State::Merged);
            assert_eq!(replay.writes[1].0, "/actions/workflows/17/dispatches");
            assert_eq!(replay.writes[2].0, "/actions/workflows/18/dispatches");
        }
    }
}

#[test]
fn r_merge_dispatches_production_verification_after_deploy_when_it_accepts_source() {
    let policy = MergePolicy::default();
    for (verify, dispatched) in [
        (Some("source: {}"), true),
        (
            Some("source: {required: true}, other: {required: true}"),
            false,
        ),
        (None, false),
    ] {
        let mut replay = Replay {
            verify,
            deploy: true,
            ..Replay::default()
        };
        let report = Engine::new(&mut replay, REPO, &policy)
            .unwrap()
            .apply(7, BASE)
            .unwrap();
        assert_eq!(report.state, State::Merged);
        let routes: Vec<_> = replay.writes.iter().map(|write| write.0.as_str()).collect();
        let position = routes
            .iter()
            .position(|route| *route == "/actions/workflows/19/dispatches");
        assert_eq!(position.is_some(), dispatched);
        if let Some(position) = position {
            assert_eq!(routes[position - 1], "/actions/workflows/18/dispatches");
        }
    }
}

#[test]
fn r_merge_stale_dispatch_reports_incompatible_inputs() {
    let policy = MergePolicy {
        validate_stale: true,
        ..MergePolicy::default()
    };
    for (ci_inputs, reject_dispatch, writes) in [(Some("source: {}"), false, 0), (None, true, 1)] {
        let mut replay = Replay {
            behind: true,
            ci_inputs,
            reject_dispatch,
            ..Replay::default()
        };
        let report = Engine::new(&mut replay, REPO, &policy)
            .unwrap()
            .apply(7, BASE)
            .unwrap();
        assert_eq!(report.state, State::Blocked);
        assert!(report.reason.contains("ci.yml"));
        assert_eq!(replay.writes.len(), writes);
    }
}

#[test]
fn r_merge_checks_dry_run_draft_and_skipped_validation_never_write() {
    let policy = MergePolicy::default();
    for (draft, skipped, state) in [
        (false, false, State::Ready),
        (true, false, State::Excluded),
        (false, true, State::Blocked),
    ] {
        let mut replay = Replay {
            draft,
            skipped,
            ..Replay::default()
        };
        let report = Engine::new(&mut replay, REPO, &policy)
            .unwrap()
            .inspect(7)
            .unwrap();
        assert_eq!(report.state, state);
        assert!(replay.writes.is_empty());
    }
}

#[test]
fn r_merge_leaves_main_alone_while_a_release_runs() {
    let policy = MergePolicy::default();
    let merged = "Exact tested tree merged and final-source workflows dispatched";
    let deferred = "A release is running on main, so Akros will merge on a later run";
    for (release, state, reason) in [
        (None, State::Merged, merged),
        (Some("finished"), State::Merged, merged),
        (Some("other-branch"), State::Merged, merged),
        (Some("other-repository"), State::Merged, merged),
        (Some("other-workflow"), State::Merged, merged),
        (Some("in_progress"), State::Deferred, deferred),
        (Some("queued"), State::Deferred, deferred),
        (Some("waiting"), State::Deferred, deferred),
        (Some("requested"), State::Deferred, deferred),
        (Some("pending"), State::Deferred, deferred),
    ] {
        let mut replay = Replay {
            release,
            ..Replay::default()
        };
        let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
        assert!(engine.reconcile_main(BASE).unwrap().is_none());
        let report = engine.apply(7, BASE).unwrap();
        assert_eq!(report.state, state, "{release:?}");
        assert_eq!(report.reason, reason, "{release:?}");
        assert!(report.state.ends_run());
        let evidence = serde_json::to_value(&report).unwrap();
        assert_eq!(evidence["state"], json!(state));
        if state == State::Deferred {
            assert_eq!(evidence["state"], json!("deferred"));
            assert!(!replay.merged, "{release:?}");
            assert!(replay.writes.is_empty(), "{release:?}: {:?}", replay.writes);
        } else {
            assert!(replay.merged, "{release:?}");
        }
    }
}

#[test]
fn r_merge_release_check_errors_fail_the_run_without_merging() {
    let policy = MergePolicy::default();
    let mut replay = Replay {
        release: Some("unavailable"),
        ..Replay::default()
    };
    let mut engine = Engine::new(&mut replay, REPO, &policy).unwrap();
    assert!(engine.reconcile_main(BASE).unwrap().is_none());
    let error = engine.apply(7, BASE).unwrap_err().to_string();
    assert!(
        error.starts_with("Could not check for a running release: "),
        "{error}"
    );
    assert!(error.contains("HTTP 502"), "{error}");
    assert!(!replay.merged);
    assert!(replay.writes.is_empty(), "{:?}", replay.writes);
}

#[test]
fn r_merge_missing_main_proof_still_pauses_while_a_release_runs() {
    let policy = MergePolicy::default();
    let mut replay = Replay {
        main_failure: true,
        release: Some("in_progress"),
        ..Replay::default()
    };
    let report = Engine::new(&mut replay, REPO, &policy)
        .unwrap()
        .apply(7, BASE)
        .unwrap();
    assert_eq!(report.state, State::Paused);
    assert!(report.reason.contains("final-source validation"));
    assert!(!replay.merged);
    assert!(State::Paused.ends_run());
    assert!(!State::Waiting.ends_run());
}
