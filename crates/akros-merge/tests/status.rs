use akros_merge::{GitHub, status};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

const REPO: &str = "owner/app";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Answers for a repository without workflows and one with audit.yml and, if it has a robot,
/// merge.yml.
struct Fake {
    robot: bool,
    state: Value,
    runs: Vec<Value>,
    pulls: Vec<Value>,
    annotations: Value,
    broken: &'static str,
    requests: usize,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            robot: true,
            state: json!({"state": "ACTIVE"}),
            runs: vec![run("merge", 5, "success"), run("audit", 6, "success")],
            pulls: Vec::new(),
            annotations: json!([]),
            broken: "nothing",
            requests: 0,
        }
    }
}

impl GitHub for Fake {
    fn request(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        self.requests += 1;
        let text = body.map_or(path, |body| body["query"].as_str().unwrap());
        if text.contains(self.broken) {
            return Err("GitHub API failed (HTTP 502)".into());
        }
        if method == "GET" {
            let runs = format!("repos/{REPO}/actions/runs?event=schedule&per_page=100");
            assert_eq!(path, runs);
            return Ok(json!({"workflow_runs": self.runs}));
        }
        assert_eq!((method, path), ("POST", "graphql"));
        let variables = &body.unwrap()["variables"];
        let data = if text.contains("repositoryOwner") {
            assert!(text.contains("isArchived: false"));
            if variables["owner"] != "owner" {
                return Ok(json!({"data": {"repositoryOwner": null}}));
            }
            let first = variables["after"].is_null();
            let mut files = vec![json!({"path": ".github/workflows/audit.yml"})];
            if self.robot {
                files.push(json!({"path": ".github/workflows/merge.yml"}));
            }
            let (name, workflows) = if first {
                ("owner/plain", Value::Null)
            } else {
                (REPO, json!({"entries": files}))
            };
            json!({"repositoryOwner": {"repositories": {
                "pageInfo": {"hasNextPage": first, "endCursor": "next"},
                "nodes": [{"nameWithOwner": name, "config": {"id": "1"}, "workflows": workflows}]
            }}})
        } else if text.contains("annotations") {
            json!({"resource": {"checkSuite": {"checkRuns": {"nodes": [
                {"annotations": {"nodes": self.annotations}}
            ]}}}})
        } else {
            assert!(text.contains(&robot()));
            json!({"robot0": self.state, "pulls0": {"pullRequests": {
                "pageInfo": {"hasNextPage": false}, "nodes": self.pulls
            }}})
        };
        Ok(json!({"data": data}))
    }
}

fn robot() -> String {
    format!("https://github.com/{REPO}/actions/workflows/merge.yml")
}

fn hours_ago(hours: i64) -> String {
    (OffsetDateTime::now_utc() - Duration::hours(hours))
        .format(&Rfc3339)
        .unwrap()
}

fn run(workflow: &str, hours: i64, conclusion: &str) -> Value {
    json!({"path": format!(".github/workflows/{workflow}.yml"), "created_at": hours_ago(hours),
        "html_url": format!("run-{hours}"),
        "status": if conclusion.is_empty() { "in_progress" } else { "completed" },
        "conclusion": (!conclusion.is_empty()).then_some(conclusion)})
}

fn pull(number: u64, days: i64, author: &str) -> Value {
    json!({"number": number, "title": "Bump example", "createdAt": hours_ago(days * 24 + 1),
        "url": format!("pull-{number}"), "author": {"login": author},
        "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": "FAILURE"}}}]}})
}

/// The kind, reason and link of each result.
fn found(fake: &mut Fake) -> Vec<(&'static str, String, String)> {
    let status = status(fake, &["owner"]).unwrap();
    assert_eq!(status.repositories, 1);
    status
        .attention
        .into_iter()
        .map(|entry| {
            assert_eq!(entry.repository, REPO);
            (entry.kind, entry.reason, entry.url)
        })
        .collect()
}

#[test]
fn status_is_empty_for_a_healthy_robot() {
    let mut fake = Fake {
        pulls: vec![pull(1, 9, "person"), pull(2, 6, "dependabot")],
        ..Fake::default()
    };
    assert!(found(&mut fake).is_empty());
    assert_eq!(fake.requests, 4);
}

#[test]
fn status_shows_the_reason_of_each_failed_scheduled_workflow() {
    let mut fake = Fake {
        // A run that is not finished, a cancelled run and other workflows do not hide a failure.
        runs: vec![
            run("merge", 1, "success"),
            run("audit", 2, ""),
            run("audit", 3, "cancelled"),
            run("audit", 4, "failure"),
            run("audit", 28, "success"),
            run("merge", 29, "failure"),
            run("deleted", 30, "failure"),
        ],
        annotations: json!([
            {"annotationLevel": "WARNING", "title": null, "message": "Old image"},
            {"annotationLevel": "FAILURE", "title": "", "message": "Process completed with exit code 1."},
            {"annotationLevel": "FAILURE", "title": "Audit", "message": "One advisory\nMore"},
        ]),
        ..Fake::default()
    };
    let reason = "audit.yml failed 1 of the last 2 runs: Audit: One advisory".to_owned();
    assert_eq!(
        found(&mut fake),
        [("failed-run", reason, "run-4".to_owned())]
    );
}

/// One audit run each day, the newest first: `x` failed, `.` passed and `-` was cancelled.
fn daily(history: &str) -> Vec<Value> {
    let audits = history.chars().enumerate().map(|(day, mark)| {
        let conclusion = match mark {
            'x' => "failure",
            '-' => "cancelled",
            _ => "success",
        };
        run("audit", 4 + 24 * day as i64, conclusion)
    });
    std::iter::once(run("merge", 1, "success"))
        .chain(audits)
        .collect()
}

#[test]
fn status_shows_a_workflow_that_fails_often_after_a_good_run() {
    for (history, expected) in [
        // The newest run passed, and the link is the newest failure.
        (
            ".xx.xx",
            Some((
                "frequent-failure",
                "4 of the last 6 runs, but not the newest",
                28,
            )),
        ),
        ("xx.....", Some(("failed-run", "2 of the last 7 runs", 4))),
        // A cancelled run does not count.
        (
            "-.x-x",
            Some((
                "frequent-failure",
                "2 of the last 3 runs, but not the newest",
                52,
            )),
        ),
        // One failure that is over needs nobody, and older failures do not count.
        (".x.....", None),
        (".x.....xxx", None),
        (".......xxx", None),
    ] {
        let mut fake = Fake {
            runs: daily(history),
            ..Fake::default()
        };
        let expected: Vec<_> = expected
            .map(|(kind, count, hours)| {
                let reason = format!("audit.yml failed {count}: no annotation");
                (kind, reason, format!("run-{hours}"))
            })
            .into_iter()
            .collect();
        assert_eq!(found(&mut fake), expected, "{history}");
        // Only the reason of a listed failure needs one more request.
        assert_eq!(fake.requests, 4 + expected.len(), "{history}");
    }
}

#[test]
fn status_ignores_failures_older_than_a_week_in_a_weekly_workflow() {
    let weekly = |conclusions: [&str; 3]| {
        let mut runs = vec![run("merge", 1, "success")];
        for (week, conclusion) in conclusions.into_iter().enumerate() {
            runs.push(run("audit", 4 + 168 * week as i64, conclusion));
        }
        Fake {
            runs,
            ..Fake::default()
        }
    };
    assert!(found(&mut weekly(["success", "failure", "failure"])).is_empty());
    let reason = "audit.yml failed: no annotation".to_owned();
    assert_eq!(
        found(&mut weekly(["failure", "failure", "success"])),
        [("failed-run", reason, "run-4".to_owned())]
    );
}

#[test]
fn status_shows_only_failed_runs_without_a_robot() {
    let mut fake = Fake {
        robot: false,
        state: Value::Null,
        runs: vec![run("audit", 4, "failure")],
        pulls: vec![pull(3, 8, "dependabot")],
        ..Fake::default()
    };
    let reason = "audit.yml failed: no annotation".to_owned();
    assert_eq!(
        found(&mut fake),
        [("failed-run", reason, "run-4".to_owned())]
    );
}

#[test]
fn status_finds_robots_that_do_not_run() {
    let active = json!({"state": "ACTIVE"});
    let old = OffsetDateTime::now_utc() - Duration::hours(49);
    for (state, runs, reason) in [
        (
            Value::Null,
            vec![],
            "has no recent scheduled run".to_owned(),
        ),
        (
            active,
            vec![run("merge", 49, "success")],
            format!("has had no scheduled run since {}", old.date()),
        ),
        (
            json!({"state": "DISABLED_INACTIVITY"}),
            vec![run("merge", 5, "success")],
            "is disabled".to_owned(),
        ),
    ] {
        let mut fake = Fake {
            state,
            runs,
            ..Fake::default()
        };
        let reason = format!("merge.yml {reason}");
        assert_eq!(found(&mut fake), [("robot-stopped", reason, robot())]);
    }
}

#[test]
fn status_lists_old_dependabot_pull_requests() {
    let mut fake = Fake {
        pulls: vec![pull(3, 8, "dependabot"), pull(4, 2, "dependabot")],
        ..Fake::default()
    };
    let reason = "#3 is 8 days old, checks: failure: Bump example".to_owned();
    assert_eq!(
        found(&mut fake),
        [("old-pull-request", reason, "pull-3".to_owned())]
    );
}

#[test]
fn status_never_reports_nothing_when_it_could_not_look() {
    for broken in ["repositoryOwner", "fragment Pulls", "event=schedule"] {
        let mut fake = Fake {
            broken,
            ..Fake::default()
        };
        assert!(status(&mut fake, &["owner"]).is_err(), "{broken}");
    }
    let error = status(&mut Fake::default(), &["owner", "missing"]).unwrap_err();
    assert_eq!(error.to_string(), "GitHub has no owner missing");
}
