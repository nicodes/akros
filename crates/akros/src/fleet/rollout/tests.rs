use super::*;

fn example() -> Target {
    Target {
        path: "service".into(),
        head: "a".repeat(40),
        base: "b".repeat(40),
        tree: "c".repeat(40),
        branch: "upgrade".into(),
        policy: "authenticated".into(),
    }
}
fn receipts(t: &Target) -> Vec<Receipt> {
    t.stages()
        .unwrap()
        .into_iter()
        .map(|stage| Receipt {
            stage: stage.into(),
            source: if matches!(stage, "pull_request" | "candidate") {
                t.head.clone()
            } else {
                "d".repeat(40)
            },
            reference: "build/123".into(),
            base: matches!(stage, "merge" | "candidate").then(|| t.base.clone()),
            tree: (stage == "merge").then(|| t.tree.clone()),
        })
        .collect()
}

#[test]
fn receipts_must_match_the_candidate_and_final_revision() {
    let t = example();
    let all = receipts(&t);
    assert_eq!(t.check(&all).unwrap(), None);
    for (i, row) in all.iter().enumerate() {
        assert_eq!(t.check(&all[..i]).unwrap(), Some(row.stage.as_str()));
        let mut bad = all.clone();
        bad[i].source = "f".repeat(40);
        assert!(t.check(&bad).is_err());
        bad = all.clone();
        bad[i].reference.clear();
        assert!(t.check(&bad).is_err());
    }
    let mut bad = all.clone();
    bad[1].base = None;
    assert!(t.check(&bad).is_err());
    bad = all.clone();
    bad[2].tree = None;
    assert!(t.check(&bad).is_err());
    bad = all;
    bad.swap(0, 1);
    assert!(t.check(&bad).is_err());
}

#[test]
fn recovery_rejects_unrelated_or_incomplete_state() {
    let dir = tempfile::tempdir().unwrap();
    let t = example();
    let file = dir.path().join("receipt");
    let j = Journal {
        path: t.path.clone(),
        operation_id: "reviewed".into(),
        receipts: receipts(&t)[..3].to_vec(),
        error: None,
    };
    save(dir.path(), &file, &j).unwrap();
    assert!(load(&file, "different", &t).is_err());
    let restored = load(&file, "reviewed", &t).unwrap();
    assert_eq!(t.check(&restored.receipts).unwrap(), Some("ci"));
    std::fs::write(&file, b"{").unwrap();
    assert!(load(&file, "reviewed", &t).is_err());
}

#[cfg(unix)]
#[test]
fn resume_only_runs_the_unfinished_stages() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let dir = root.join("service");
    fs::create_dir(&dir).unwrap();
    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .current_dir(&dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok)
    };
    git(&["init", "-q", "-b", "upgrade"]);
    fs::write(dir.join("akros.toml"), "version = 2").unwrap();
    git(&["add", "akros.toml"]);
    git(&["commit", "-qm", "initial"]);
    fs::write(dir.join("app"), "example").unwrap();
    git(&["add", "app"]);
    git(&["commit", "-qm", "candidate"]);
    let t = target(root, "service", "authenticated").unwrap();
    let stages = receipts(&t);
    let mut fixture = String::from(
        "#!/bin/sh\nset -eu\ncd \"$(dirname \"$0\")\"\nrequest=$(cat)\ncase $request in\n",
    );
    for r in stages {
        fixture += &format!(
            "*'\"stage\":\"{}\"'*) echo {} >>calls; echo '{}' ;;\n",
            r.stage,
            r.stage,
            serde_json::to_string(&r).unwrap()
        );
    }
    // Select the requested stage independently of previously completed receipts.
    fixture=fixture.replace("request=$(cat)",r#"request=$(cat | sed 's/.*"stage":"/"stage":"/')
if [ "$request" = '"stage":"candidate","version":1}' ] && [ ! -e retry ]; then touch retry; exit 1; fi"#);
    fixture += "*) exit 2;;\nesac\n";
    let driver = root.join("driver");
    fs::write(&driver, fixture).unwrap();
    fs::set_permissions(&driver, fs::Permissions::from_mode(0o700)).unwrap();
    let plan = Plan {
        version: 1,
        operation: "rollout_plan".into(),
        root: root.into(),
        driver_sha256: driver_digest(&driver).unwrap(),
        projects: vec![t],
    };
    let run = Run {
        plan: &plan,
        id: "test".into(),
        dir: root.into(),
        driver: Some(driver),
    };
    assert_eq!(run.report(1)["projects"][0]["next_stage"], "candidate");
    assert_eq!(run.report(1)["ok"], true);
    assert_eq!(run.report(1)["ok"], true);
    assert_eq!(
        fs::read_to_string(root.join("calls"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        plan.projects[0].stages().unwrap()
    );
    fs::write(dir.join("app"), "edit").unwrap();
    fs::write(dir.join("new"), "new file").unwrap();
    assert_eq!(
        crate::fleet::changed_paths(&dir, "HEAD").unwrap(),
        ["app", "new"]
    );
    assert!(target(root, "service", "authenticated").is_err());
}
