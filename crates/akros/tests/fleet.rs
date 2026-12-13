use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn git(root: &Path, args: &[&str]) -> String {
    let result = Command::new("git")
        .current_dir(root)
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
    assert!(result.status.success(), "{:?}", result.stderr);
    String::from_utf8(result.stdout).unwrap().trim().to_string()
}

fn project(parent: &Path, name: &str) -> PathBuf {
    let root = parent.join(name);
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    fs::write(root.join("akros.toml"), "version=1\nstack='rust-cli'\n").unwrap();
    fs::write(
        root.join("mise.toml"),
        "[tools]\npython = '3.12.1' # retained\n[tasks.test]\nrun='exit 91'\n",
    )
    .unwrap();
    fs::write(
        root.join("mise.lock"),
        "[[tools.python]]\nversion='3.12.1'\n",
    )
    .unwrap();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join(".akros/action.yml"),"runs:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@0123456789abcdef0123456789abcdef01234567  # v0.0.1\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "fixture"]);
    root
}

fn run(root: &Path, args: &[&str], ok: bool) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_akros"))
        .arg("fleet")
        .args(args)
        .current_dir(root)
        .env("AKROS_CACHE", root.join("cache"))
        .output()
        .unwrap();
    assert_eq!(
        out.status.success(),
        ok,
        "stdout {} stderr {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!root.join("cache").exists());
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn fleet_discovers_git_boundaries_and_rejects_ambiguous_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let app = project(root, "team/b");
    project(&app, "nested");
    project(root, "a");
    project(root, ".hidden");
    let inspect = run(root, &["inspect", "--format", "json"], true);
    assert_eq!(inspect["summary"]["total"], 2);
    assert_eq!(inspect["projects"][0]["path"], "a");
    assert_eq!(inspect["projects"][1]["path"], "team/b");
    // This fixture deliberately omits required tasks and workflows.
    assert_eq!(run(root, &["drift"], false)["summary"]["invalid"], 2);
    let select = |content: &str, ok| {
        fs::write(root.join("policy"), format!("version=1\n{content}")).unwrap();
        run(root, &["inspect", "--inventory", "policy"], ok)
    };
    assert_eq!(select("exclude=['team']", true)["summary"]["total"], 1);
    assert_eq!(select("projects=['z','a']", false)["summary"]["blocked"], 1);
    for source in [
        "projects=['../outside']",
        "projects=['a','a']",
        "projects=['a']\nexclude=['a']",
        "projects=[]",
        "assignments.a=['missing']",
        "assignments.a=['p','q']\nprofiles.p.node='1.0.0'\nprofiles.q.node='2.0.0'",
    ] {
        assert!(select(source, false)["error"].is_string());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&app, root.join("alias")).unwrap();
        assert_eq!(select("projects=['alias']", false)["summary"]["blocked"], 1);
    }
}

#[test]
fn fleet_preflights_all_projects_and_only_applies_the_reviewed_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let a = project(root, "a");
    let b = project(root, "b");
    let inventory = "version=1\nprojects=['a','b']\n[profiles.web]\npython='3.13.1'\n[assignments]\na=['web']\nb=['web']\n";
    fs::write(root.join("local.toml"), inventory).unwrap();
    let preview = || {
        run(
            root,
            &["upgrade", "plan", "--inventory", "local.toml"],
            true,
        )
    };
    let plan = preview();
    assert_eq!(plan["summary"]["drift"], 2);
    assert_eq!(
        plan["projects"][0]["edits"]["next_argv"],
        json!(["mise", "lock", "python"])
    );
    let save = |v: &Value| fs::write(root.join("plan.json"), v.to_string()).unwrap();
    let apply = |ok| {
        run(
            root,
            &[
                "upgrade",
                "apply",
                "--state-dir",
                ".operations",
                "--inventory",
                "local.toml",
                "--plan",
                "plan.json",
            ],
            ok,
        )
    };
    let mut forged = plan.clone();
    forged["projects"][0]["targets"]["python"] = json!("0.0.0");
    save(&forged);
    apply(false);
    save(&plan);
    let lock = b.join("mise.lock");
    let original = fs::read(&lock).unwrap();
    fs::write(&lock, "# changed").unwrap();
    apply(false);
    assert!(
        fs::read_to_string(a.join("mise.toml"))
            .unwrap()
            .contains("3.12.1")
    );
    fs::write(&lock, original).unwrap();
    assert_eq!(apply(true)["written"], json!(["a", "b"]));
    apply(false);
    for p in [a, b] {
        assert_eq!(
            fs::read_to_string(p.join("mise.toml")).unwrap(),
            "[tools]\npython = '3.13.1' # retained\n[tasks.test]\nrun='exit 91'\n"
        );
        fs::write(p.join("mise.lock"), "[[tools.python]]\nversion='3.13.1'\n").unwrap();
    }
    let again = preview();
    assert_eq!(again["summary"]["drift"], 0);
    assert_eq!(again["projects"][0]["managed_inputs_match_head"], false);
    save(&again);
    assert_eq!(apply(true)["written"], json!([]));
}

#[test]
fn fleet_preflight_rejects_a_newly_coupled_godot_pin_before_editing_any_project() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let first = project(root, "a");
    let second = project(root, "b");
    let simple = "[env]\nGODOT_VERSION = '4.7.2'\n";
    let coupled = format!("{simple}GODOT_EXPECTED_VERSION = '4.7.2.stable.official.fixture'\n");
    let second_manifest = second.join("mise.toml");
    fs::write(&second_manifest, simple).unwrap();
    let inventory = "version=1\nprojects=['a','b']\n[profiles.python]\npython='3.13.1'\n[profiles.engine]\ngodot='4.7.3'\n[assignments]\na=['python']\nb=['engine']\n";
    fs::write(root.join("local.toml"), inventory).unwrap();

    let preview = |ok| run(root, &["upgrade", "plan", "--inventory", "local.toml"], ok);
    let apply = || {
        run(
            root,
            &[
                "upgrade",
                "apply",
                "--inventory",
                "local.toml",
                "--plan",
                "plan.json",
                "--state-dir",
                ".operations",
            ],
            false,
        )
    };
    let save = |report: &Value| fs::write(root.join("plan.json"), report.to_string()).unwrap();
    let initial = preview(true);
    assert_eq!(initial["summary"]["drift"], 2);
    save(&initial);

    fs::write(&second_manifest, &coupled).unwrap();
    let stale = apply();
    assert!(
        stale["error"]
            .as_str()
            .unwrap()
            .contains("no longer matches")
    );

    let blocked = preview(false);
    assert_eq!(blocked["summary"]["blocked"], 1);
    save(&blocked);
    assert!(
        apply()["error"]
            .as_str()
            .unwrap()
            .contains("blocked projects")
    );
    assert!(!root.join(".operations").exists());
    assert_eq!(fs::read_to_string(second_manifest).unwrap(), coupled);
    assert!(
        fs::read_to_string(first.join("mise.toml"))
            .unwrap()
            .contains("3.12.1")
    );
}

#[test]
fn fleet_evidence_is_scoped_to_each_observed_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let app = project(root, "app");
    let sha = git(&app, &["rev-parse", "HEAD"]);
    let mut data = json!({"version":1,"projects":{"app":{
        "ci":{"source":sha,"reference":"run-1","passed":true},
        "deployment":{"source":"another","reference":"run-2","passed":true},
        "live":{"source":sha,"reference":"run-3","passed":false}
    }}});
    fs::write(root.join("results.json"), data.to_string()).unwrap();
    let result = run(root, &["inspect", "--evidence", "results.json"], true);
    let app = &result["projects"][0];
    assert_eq!(app["managed_inputs_match_head"], true);
    for (name, state) in [
        ("ci", "passed"),
        ("deployment", "stale"),
        ("live", "failed"),
        ("authenticated", "unknown"),
    ] {
        assert_eq!(app["verification"][name]["state"], state);
    }
    for (stage, ok) in [("authenticated", true), ("live", false), ("bogus", false)] {
        data["projects"]["app"]["not_applicable"] = json!([stage]);
        fs::write(root.join("results.json"), data.to_string()).unwrap();
        let result = run(root, &["inspect", "--evidence", "results.json"], ok);
        if ok {
            assert_eq!(
                result["projects"][0]["verification"][stage]["state"],
                "not_applicable"
            );
        }
    }
}

#[test]
fn fleet_inspect_preserves_blocked_configuration_diagnostics() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let app = project(root, "app");
    fs::write(app.join("akros.toml"), "version=1\nstack='unknown'\n").unwrap();

    let report = run(root, &["inspect"], false);
    let row = &report["projects"][0];
    assert_eq!(row["status"], "blocked");
    let diagnostic = &row["inspection"]["error"];
    assert_eq!(diagnostic["code"], "CONFIG_INPUT");
    assert_eq!(diagnostic["path"], "akros.toml");
    assert_eq!(diagnostic["severity"], "error");
    assert!(diagnostic["fix"].is_string());
    assert_eq!(row["error"], diagnostic["message"]);

    let drift = run(root, &["drift"], false);
    assert_eq!(drift["projects"][0]["error"], row["error"]);
    assert!(drift["projects"][0].get("inspection").is_none());
}

#[test]
fn fleet_resolves_component_ownership_and_rejects_conflicts() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let app = project(root, "app");
    let identity = "name='Example'\nkind='product'\ncomponent='cli'\n";
    fs::write(
        app.join("akros.toml"),
        format!("version=1\nstack='rust-cli'\n[project]\n{identity}"),
    )
    .unwrap();
    let result = run(root, &["inspect"], true);
    let row = &result["projects"][0];
    assert_eq!(row["project"]["component"], "cli");
    assert_eq!(row["inspection"]["capabilities"], json!(["test"]));
    assert_eq!(row["inspection"]["configuration_health"], "invalid");
    assert!(
        !row["inspection"]["recommended_actions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    fs::write(
        root.join("inventory"),
        format!("version=1\n[identities.app]\n{identity}"),
    )
    .unwrap();
    let args = ["inspect", "--inventory", "inventory"];
    assert_eq!(
        run(root, &args, true)["projects"][0]["project"]["kind"],
        "product"
    );
    for invalid in [
        "kind='other'",
        "name='  '",
        "component='other'",
        "component='bad\\nlabel'",
    ] {
        let field = invalid.split('=').next().unwrap();
        let original = identity.lines().find(|s| s.starts_with(field)).unwrap();
        fs::write(
            root.join("inventory"),
            format!(
                "version=1\n[identities.app]\n{}",
                identity.replace(original, invalid)
            ),
        )
        .unwrap();
        assert_eq!(run(root, &args, false)["ok"], false);
    }
}

#[test]
fn graph_includes_explicit_native_projects_and_operation_history_is_queryable() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    project(root, "a");
    let b = project(root, "b");
    fs::remove_file(b.join("akros.toml")).unwrap();
    fs::write(root.join("scope.toml"),"version=1\nprojects=['a','b']\n[dependencies]\na=['b']\n[identities.b]\nname='Example'\nkind='tool'\ncomponent='cli'").unwrap();
    let impact = run(root, &["impact", "b", "--inventory", "scope.toml"], true);
    assert_eq!(impact["order"], json!(["b", "a"]));
    assert_eq!(impact["inventory"]["b"]["project"]["name"], "Example");
    assert_eq!(
        run(
            root,
            &["dependents", "b", "--inventory", "scope.toml"],
            true
        )["direct_dependents"],
        json!(["a"])
    );
    let plan = run(root, &["upgrade", "plan"], true);
    fs::write(root.join("review"), plan.to_string()).unwrap();
    let result = run(
        root,
        &[
            "upgrade",
            "apply",
            "--state-dir",
            ".journal",
            "--plan",
            "review",
        ],
        true,
    );
    let id = result["operation_id"].as_str().unwrap();
    for args in [vec!["list"], vec!["inspect", id], vec!["resume", id]] {
        let output = Command::new(env!("CARGO_BIN_EXE_akros"))
            .arg("operations")
            .args(args)
            .args(["--state-dir", ".journal"])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains(id));
    }
}
