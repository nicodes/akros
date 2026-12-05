use akros_config::MergePolicy;
use akros_merge::{Engine, GitHub, State};
use serde_json::{Value, json};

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
    wrong_tree: bool,
    writes: Vec<(String, Value)>,
}

impl GitHub for Replay {
    fn request(
        &mut self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, Box<dyn std::error::Error>> {
        let endpoint = path
            .strip_prefix("repos/owner/app")
            .ok_or("unexpected repository")?;
        let route = endpoint.split('?').next().unwrap();
        if method != "GET" {
            let body = body.ok_or("expected JSON body")?.clone();
            self.writes.push((route.to_owned(), body.clone()));
            return match (method, route) {
                ("PUT", "/pulls/7/merge") => {
                    assert_eq!(body, json!({"sha": HEAD, "merge_method": "merge"}));
                    self.merged = true;
                    Ok(json!({"merged": true, "sha": MERGE}))
                }
                ("POST", "/actions/workflows/17/dispatches") => {
                    assert_eq!(body, json!({"ref": "main", "inputs": {"source": MERGE}}));
                    Ok(Value::Null)
                }
                ("POST", "/issues") => Ok(Value::Null),
                _ => Err(format!("unexpected write {method} {route}").into()),
            };
        }
        let repository = json!({"full_name": REPO});
        let value = match route {
            "" => json!({"allow_merge_commit": true}),
            "/git/ref/heads/main" => {
                json!({"object": {"sha": if self.merged { MERGE } else { BASE }}})
            }
            "/pulls/7" => json!({
                "number": 7, "state": "open", "draft": self.draft, "user": {"login": "dependabot[bot]"},
                "base": {"ref": "main", "sha": BASE, "repo": repository},
                "head": {"ref": "dependabot/cargo/example", "sha": HEAD, "repo": repository},
                "mergeable": true, "mergeable_state": "clean"
            }),
            "/pulls/7/commits" => json!([{
                "sha": HEAD, "author": {"login": "dependabot[bot]"},
                "commit": {"verification": {"verified": true, "reason": "valid"},
                    "message": "Update example\n---\nupdated-dependencies:\n- dependency-name: example\n  dependency-version: 1.2.3\n  update-type: version-update:semver-patch\n...\n"}
            }]),
            "/pulls/7/files" => {
                json!([{"filename": "Cargo.lock", "status": "modified", "additions": 2, "deletions": 2}])
            }
            "/actions/workflows/ci.yml" => {
                json!({"id": 17, "state": "active", "path": ".github/workflows/ci.yml"})
            }
            "/actions/workflows/17/runs" => {
                let pr = endpoint.contains("event=pull_request");
                json!({"workflow_runs": [{"id": 33, "workflow_id": 17, "run_attempt": 1,
                    "event": if pr { "pull_request" } else { "push" }, "path": ".github/workflows/ci.yml",
                    "head_sha": if pr { HEAD } else { BASE }, "head_repository": repository, "repository": repository,
                    "status": "completed", "conclusion": "success"}]})
            }
            "/actions/runs/33/attempts/1/jobs" => {
                json!({"jobs": [{"name": "Validate", "head_sha": HEAD,"run_attempt": 1, "status": "completed", "conclusion": if self.skipped { "skipped" } else { "success" }}]})
            }
            path if path == format!("/commits/{HEAD}/check-runs") => json!({"check_runs": []}),
            path if path == format!("/commits/{HEAD}/statuses") => json!([]),
            path if path == format!("/compare/{BASE}...{HEAD}") => {
                json!({"behind_by": 0, "merge_base_commit": {"sha": BASE}})
            }
            path if path == format!("/git/commits/{HEAD}") => json!({"tree": {"sha": TREE}}),
            path if path == format!("/git/commits/{MERGE}") => {
                json!({"parents": [{"sha": BASE}, {"sha": HEAD}], "tree": {"sha": if self.wrong_tree { HEAD } else { TREE }}})
            }
            _ => return Err(format!("unexpected read {route}").into()),
        };
        Ok(value)
    }
}

#[test]
fn r_merge_final_only_a_verified_tree_dispatches_final_source_ci() {
    let policy = MergePolicy::default();
    let mut replay = Replay::default();
    let report = Engine::new(&mut replay, REPO, &policy)
        .unwrap()
        .apply(7, BASE, false)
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
        .apply(7, BASE, false)
        .unwrap();
    assert_eq!(report.state, State::DeliveryError);
    assert_eq!(replay.writes.len(), 2);
    assert_eq!(replay.writes[1].0, "/issues");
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
