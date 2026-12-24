use akros_config::{Config, Rule, parse_yaml, proof::DEPLOY, sha256};
use akros_init::workflow::{Drift, Workflow, render};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::process::Command;

const CONFIG: &str =
    "version = 2\ndelivery = 'komizo'\n[[recipes]]\nname = 'godot-app'\npath = '.'\n";
const DEPLOYMENT: &str = r#"[workflows.deploy]
kind = "komizo-private-fixture"
komizo_ref = "1111111111111111111111111111111111111111"
application = "example-fixture"
core_ref = "2222222222222222222222222222222222222222"
core_release = "v0.7.1"
backup_ref = "3333333333333333333333333333333333333333"
"#;

fn config() -> Config {
    Config::parse(&format!("{CONFIG}{DEPLOYMENT}")).unwrap()
}

#[test]
fn private_fixture_workflow_keeps_its_guards_and_proof_bindings() {
    let rendered = Workflow::Deploy.template(&config()).unwrap();
    assert_eq!(
        sha256::digest(rendered.as_bytes()),
        "6633bf31dc2d9f573cd4ef176fc6d2d80a3b7f9dd2b24ac9174e6e32fa180b10"
    );
    let workflow = parse_yaml(DEPLOY, &rendered).unwrap();
    assert_eq!(
        workflow["on"],
        json!({
            "push": {"branches": ["main"]},
            "workflow_dispatch": {"inputs": {"source": {
                "description": "Expected merged main revision", "type": "string"
            }}}
        })
    );
    assert_eq!(workflow["permissions"], json!({}));
    let jobs = workflow["jobs"].as_object().unwrap();
    assert_eq!(jobs.len(), 5);
    let build = &jobs["build-test"];
    assert_eq!(build["name"], "Build and test delivery");
    assert_eq!(build["if"], "github.ref == 'refs/heads/main'");
    assert_eq!(
        build["steps"][1]["run"],
        "test \"$GITHUB_SHA\" = \"$EXPECTED_SOURCE\""
    );
    assert_eq!(
        build["steps"][8]["with"]["name"],
        "komizo-packet-${{ github.sha }}-${{ github.run_id }}-${{ github.run_attempt }}"
    );
    assert_eq!(
        build["outputs"]["packet"],
        "${{ steps.packet.outputs.artifact-id }}"
    );
    for (job, provider) in [
        ("attest", "attest-packet-private"),
        ("publish", "publish-packet"),
    ] {
        let job = &jobs[job];
        let provider_ref = "1111111111111111111111111111111111111111";
        assert_eq!(
            job["uses"],
            format!("nicodes/komizo/.github/workflows/{provider}.yml@{provider_ref}")
        );
        assert_eq!(job["with"]["komizo-ref"].as_str(), Some(provider_ref));
        assert_eq!(
            job["with"]["packet-artifact-id"],
            "${{ needs.build-test.outputs.packet }}"
        );
        assert!(job.get("runs-on").is_none());
    }
    assert_eq!(
        jobs["publish"]["with"]["proof-artifact-id"],
        "${{ needs.attest.outputs.proof-artifact-id }}"
    );
    let activation = &jobs["deploy-fixture"];
    assert_eq!(activation["environment"], "packet-fixture");
    assert_eq!(activation["permissions"]["id-token"], "write");
    assert_eq!(
        activation["steps"][2]["with"]["artifact-ids"],
        "${{ needs.verify-registry.outputs.host-inputs }}"
    );
    assert_eq!(
        activation["steps"][3]["with"]["artifact-ids"],
        "${{ needs.publish.outputs.publication-artifact-id }}"
    );
    assert_eq!(activation["steps"][7]["if"], "always()");
}

#[test]
fn deploy_declaration_accepts_only_typed_fixture_fields() {
    assert!(
        Workflow::Deploy
            .template(&Config::parse(CONFIG).unwrap())
            .is_none()
    );
    let disabled = CONFIG.replace("delivery = 'komizo'\n", "");
    assert!(Config::parse(&format!("{disabled}{DEPLOYMENT}")).is_err());
    let legacy = "version = 1\nstack = 'godot-game'\ndelivery = 'komizo'\n";
    assert!(Config::parse(&format!("{legacy}{DEPLOYMENT}")).is_err());

    for (field, example, invalid) in [
        (
            "komizo_ref",
            "1111111111111111111111111111111111111111",
            "main",
        ),
        (
            "core_ref",
            "2222222222222222222222222222222222222222",
            "main",
        ),
        (
            "backup_ref",
            "3333333333333333333333333333333333333333",
            "HEAD",
        ),
        ("core_release", "v0.7.1", "v0.7.1-rc.1"),
        ("application", "example-fixture", "untrusted/path"),
    ] {
        let edited = DEPLOYMENT.replace(example, invalid);
        let error = Config::parse(&format!("{CONFIG}{edited}")).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("workflows.deploy.{field}")),
            "{error}"
        );
    }
    for option in ["run", "yaml", "environment", "path", "runs_on"] {
        let error =
            Config::parse(&format!("{CONFIG}{DEPLOYMENT}{option} = 'unknown'\n")).unwrap_err();
        assert!(error.to_string().contains(option), "{error}");
    }
}

fn drift_messages(root: &Path) -> Vec<String> {
    akros_check::check(root)
        .unwrap()
        .into_iter()
        .filter(|finding| finding.rule == Rule::WorkflowDrift && finding.path == DEPLOY)
        .map(|finding| finding.message)
        .collect()
}

#[test]
fn deploy_render_writes_one_path_and_existing_check_reports_drift() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    fs::write(root.join("akros.toml"), format!("{CONFIG}{DEPLOYMENT}")).unwrap();
    fs::write(
        root.join("project.godot"),
        "[application]\nconfig/name=\"Example fixture\"\n",
    )
    .unwrap();
    let config = config();
    assert_eq!(
        Workflow::Deploy.check(root, &config).unwrap(),
        Some(Drift::Missing)
    );
    assert_eq!(drift_messages(root).len(), 1);

    let ops = root.join(".github/workflows/ops.yml");
    fs::create_dir_all(ops.parent().unwrap()).unwrap();
    fs::write(&ops, "name: existing ops\n").unwrap();
    assert_eq!(render(root, &config).unwrap(), [DEPLOY]);
    let deployment = root.join(DEPLOY);
    assert_eq!(
        fs::read(&deployment).unwrap(),
        Workflow::Deploy.template(&config).unwrap().as_bytes()
    );
    assert!(render(root, &config).unwrap().is_empty());
    assert!(drift_messages(root).is_empty());
    assert_eq!(fs::read_to_string(&ops).unwrap(), "name: existing ops\n");
    assert!(!root.join(".github/workflows/ci.yml").exists());

    fs::write(&deployment, "name: edited\n").unwrap();
    assert_eq!(
        Workflow::Deploy.check(root, &config).unwrap(),
        Some(Drift::Edited)
    );
    assert_eq!(drift_messages(root).len(), 1);

    fs::remove_file(&deployment).unwrap();
    fs::create_dir(&deployment).unwrap();
    assert!(render(root, &config).is_err());
    assert!(Workflow::Deploy.check(root, &config).is_err());
    assert!(deployment.is_dir());
    assert_eq!(drift_messages(root).len(), 1);
}
