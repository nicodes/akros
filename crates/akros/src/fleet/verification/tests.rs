use super::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const PATH: &str = "owner/project";

fn git(path: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(path)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.org",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
}

fn receipt(source: &str) -> Value {
    json!({"source": source, "passed": true, "reference": "https://example.org/evidence"})
}

struct Fixture {
    root: tempfile::TempDir,
    repo: PathBuf,
    source: String,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join(PATH);
        fs::create_dir_all(&repo).unwrap();
        fs::write(repo.join("component.txt"), "first version\n").unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "source"]);
        Self {
            root,
            source: revision(&repo).unwrap(),
            repo,
        }
    }

    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.root.path().join(name);
        fs::write(&path, contents).unwrap();
        path
    }

    fn verify(&self, evidence: &str, policy: &str) -> Result<Value, String> {
        report(
            self.root.path(),
            &BTreeMap::from([(PATH.to_owned(), Pins::new())]),
            &self.write("evidence.json", evidence),
            &self.write("policy.json", policy),
        )
    }

    fn compare(&self, observations: Value, policy: &str) -> Value {
        self.verify(
            &json!({"version": 1, "projects": {PATH: observations}}).to_string(),
            &json!({"version": 1, "projects": {PATH: policy}}).to_string(),
        )
        .unwrap()
    }
}

#[test]
fn policies_require_their_exact_stages() {
    let f = Fixture::new();
    for policy in ["ci", "fixture", "public", "authenticated", "inactive"] {
        let stages = required(policy).unwrap();
        let mut row = json!({});
        for &stage in stages {
            row[stage] = receipt(&f.source);
        }
        let response = f.compare(row.clone(), policy);
        assert_eq!(response["version"], 1);
        assert_eq!(response["ok"], true, "{response}");
        let project = &response["projects"][0];
        assert_eq!(project["source"], f.source);
        assert_eq!(project["path"], PATH);
        for &stage in STAGES {
            assert_eq!(
                project["verification"][stage]["required"],
                stages.contains(&stage)
            );
        }
        if policy == "inactive" {
            assert_eq!(response["summary"]["inactive"], 1);
            assert_eq!(project["status"], "inactive");
            assert_eq!(project["verification"]["deployment"]["state"], "inactive");
        }

        let last = stages.last().unwrap();
        row.as_object_mut().unwrap().remove(*last);
        row["not_applicable"] = json!([last]);
        let response = f.compare(row, policy);
        assert_eq!(response["ok"], false, "{response}");
        assert_eq!(response["projects"][0]["code"], format!("{last}_required"));
    }
}

#[test]
fn optional_stages_cannot_cancel_failures_or_substitute_for_required_stages() {
    let f = Fixture::new();
    let matching = receipt(&f.source);
    let mut cases = vec![
        (json!({"deployment": matching}), "ci", "ci_missing"),
        (
            json!({"ci": matching, "deployment": matching, "authenticated": matching}),
            "public",
            "live_missing",
        ),
        (
            json!({"ci": matching, "live": matching}),
            "inactive",
            "live_unexpected",
        ),
        (
            json!({"ci": receipt(&"0".repeat(40)), "deployment": matching}),
            "fixture",
            "ci_stale",
        ),
    ];
    for (property, value, code) in [
        ("reference", json!(" \n "), "deployment_missing_reference"),
        ("passed", json!(false), "deployment_failed"),
        ("source", json!(""), "deployment_stale"),
    ] {
        let mut bad = matching.clone();
        bad[property] = value;
        cases.push((json!({"ci": matching, "deployment": bad}), "ci", code));
    }
    for (row, policy, code) in cases {
        let response = f.compare(row, policy);
        assert_eq!(response["ok"], false, "{response}");
        assert_eq!(response["projects"][0]["code"], code);
        assert!(response["projects"][0]["next_action"].is_string());
    }
}

#[test]
fn requires_identical_scope_and_rejects_duplicate_project_keys() {
    let f = Fixture::new();
    let policy = json!({"version": 1, "projects": {PATH: "ci"}}).to_string();
    let evidence =
        json!({"version": 1, "projects": {PATH: {"ci": receipt(&f.source)}}}).to_string();
    let wrong_scope = r#"{"version":1,"projects":{"other/repo":{}}}"#;
    let error = f.verify(wrong_scope, &policy).unwrap_err();
    assert!(error.contains("evidence must match inventory paths"));
    assert!(error.contains(PATH));
    assert!(error.contains("other/repo"));
    let error = f
        .verify(&evidence, r#"{"version":1,"projects":{}}"#)
        .unwrap_err();
    assert!(error.contains("policy must match inventory paths"));

    let duplicate_policy = format!(r#"{{"version":1,"projects":{{"{PATH}":"ci","{PATH}":"ci"}}}}"#);
    let duplicate_evidence =
        format!(r#"{{"version":1,"projects":{{"{PATH}":{{}},"{PATH}":{{}}}}}}"#);
    for result in [
        f.verify(&evidence, &duplicate_policy),
        f.verify(&duplicate_evidence, &policy),
    ] {
        assert!(result.unwrap_err().contains("Repeated project"));
    }
}

#[test]
fn refuses_dirty_hidden_and_moved_sources() {
    let f = Fixture::new();
    let evidence = json!({"ci": receipt(&f.source)});
    fs::write(f.repo.join("component.txt"), "modified").unwrap();
    assert_eq!(
        f.compare(evidence.clone(), "ci")["projects"][0]["code"],
        "dirty_checkout"
    );
    git(
        &f.repo,
        &["update-index", "--assume-unchanged", "component.txt"],
    );
    assert_eq!(
        f.compare(evidence.clone(), "ci")["projects"][0]["code"],
        "checkout_state_unavailable"
    );
    git(
        &f.repo,
        &["update-index", "--no-assume-unchanged", "component.txt"],
    );
    git(&f.repo, &["add", "component.txt"]);
    assert_eq!(
        f.compare(evidence.clone(), "ci")["projects"][0]["code"],
        "dirty_checkout"
    );
    git(&f.repo, &["commit", "-qm", "moved source"]);
    assert_eq!(
        f.compare(evidence.clone(), "ci")["projects"][0]["code"],
        "ci_stale"
    );
    fs::write(f.repo.join("untracked.txt"), "").unwrap();
    assert_eq!(
        f.compare(evidence, "ci")["projects"][0]["code"],
        "dirty_checkout"
    );
}

#[cfg(unix)]
#[test]
fn cleanliness_check_does_not_run_external_filters() {
    let f = Fixture::new();
    fs::write(
        f.repo.join(".gitattributes"),
        "component.txt filter=fixture\n",
    )
    .unwrap();
    git(&f.repo, &["add", ".gitattributes"]);
    git(&f.repo, &["commit", "-qm", "filter declaration"]);
    git(
        &f.repo,
        &["config", "filter.fixture.clean", "touch filter-ran; cat"],
    );
    git(&f.repo, &["config", "filter.fixture.required", "true"]);
    fs::write(f.repo.join("component.txt"), "modified").unwrap();
    let response = f.compare(json!({"ci": receipt(&revision(&f.repo).unwrap())}), "ci");
    assert_eq!(response["projects"][0]["code"], "dirty_checkout");
    assert!(!f.repo.join("filter-ran").exists());
}
