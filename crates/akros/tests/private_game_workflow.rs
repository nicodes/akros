use akros_config::{Config, Rule, parse_yaml, proof::DEPLOY, sha256};
use akros_init::workflow::{Drift, Workflow, render};
use serde_json::json;
use std::fs;
use std::process::Command;

const CONFIG: &str =
    "version = 2\ndelivery = 'komizo'\n[[recipes]]\nname = 'godot-app'\npath = '.'\n";
const DEPLOYMENT: &str = r#"[workflows.deploy]
kind = "komizo-private-game"
komizo_ref = "4444444444444444444444444444444444444444"
application = "example-game"
deployment_url = "https://game.example.org/"
"#;

#[test]
fn private_game_deploy_keeps_the_full_graph_and_inline_sender() {
    let config = Config::parse(&format!("{CONFIG}{DEPLOYMENT}")).unwrap();
    let rendered = Workflow::Deploy.template(&config).unwrap();
    assert_eq!(
        sha256::digest(rendered.as_bytes()),
        "bed0f238571c66a72bb4d6af8dca0ac765511665e5668669ef0ed4f3ad442bd7"
    );
    let workflow = parse_yaml(DEPLOY, &rendered).unwrap();
    assert_eq!(workflow["on"]["push"]["branches"], json!(["main"]));
    assert_eq!(
        workflow["on"]["workflow_dispatch"]["inputs"]["source"]["type"],
        "string"
    );
    assert_eq!(workflow["permissions"], json!({}));
    assert_eq!(workflow["jobs"].as_object().unwrap().len(), 6);
    let jobs = &workflow["jobs"];
    let build = &jobs["build-test"];
    assert_eq!(build["name"], "Build and test delivery");
    assert_eq!(
        build["if"],
        "github.ref == 'refs/heads/main' && (inputs.source == '' || inputs.source == github.sha)"
    );
    assert_eq!(
        build["outputs"]["packet"],
        "${{ steps.packet.outputs.artifact-id }}"
    );
    assert_eq!(jobs["cold-setup"]["name"], "Verify cold setup");
    assert_eq!(
        jobs["cold-setup"]["steps"][2]["run"],
        "timeout 1450 python3 -B tests/contracts/test_cold_checkout.py"
    );
    assert_eq!(jobs["attest"]["needs"], json!(["build-test", "cold-setup"]));
    assert_eq!(
        jobs["publish"]["with"]["proof-artifact-id"],
        "${{ needs.attest.outputs.proof-artifact-id }}"
    );
    assert_eq!(
        jobs["deploy"]["with"]["publication-artifact-id"],
        "${{ needs.publish.outputs.publication-artifact-id }}"
    );
    assert_eq!(
        jobs["deploy"]["with"]["health-urls"],
        "https://game.example.org/\nhttps://game.example.org/release-manifest.json ${{ github.sha }}\n"
    );
    for job in ["attest", "publish", "deploy"] {
        let reference = jobs[job]["uses"].as_str().unwrap();
        let pin = jobs[job]["with"]["komizo-ref"].as_str().unwrap();
        assert_eq!(reference.rsplit_once('@').unwrap().1, pin);
    }
    let notify = &jobs["notify"];
    assert_eq!(notify["name"], "Notify delivery status");
    assert_eq!(notify["needs"], json!(["build-test", "publish", "deploy"]));
    assert_eq!(
        notify["if"],
        "${{ !cancelled() && (needs.deploy.result == 'success' || contains(needs.*.result, 'failure')) }}"
    );
    assert_eq!(
        notify["environment"],
        json!({"name": "Production", "deployment": false})
    );
    assert_eq!(notify["permissions"], json!({"contents": "read"}));
    assert_eq!(notify["runs-on"], "blacksmith-2vcpu-ubuntu-2404");
    assert_eq!(notify["timeout-minutes"], 3);
    assert_eq!(
        notify["steps"][2],
        json!({
            "uses": "nicodes/komizo/actions/notify-discord@4444444444444444444444444444444444444444",
            "continue-on-error": true,
            "timeout-minutes": 1,
            "with": {
                "webhook-url": "${{ secrets.DISCORD_WEBHOOK_URL }}",
                "deployment-url": "https://game.example.org/",
                "environment": "Production",
                "status": "${{ needs.deploy.result == 'success' && 'success' || 'failure' }}",
                "revision": "${{ github.sha }}"
            }
        })
    );
}

#[test]
fn private_game_deploy_requires_a_godot_app_recipe_and_keeps_fixed_paths() {
    let other = CONFIG.replace("godot-app", "react-native-app");
    Config::parse(&other).unwrap();
    let error = Config::parse(&format!("{other}{DEPLOYMENT}")).unwrap_err();
    assert!(error.to_string().contains("workflows.deploy"), "{error}");
    assert!(
        error.to_string().contains("requires a godot-app recipe"),
        "{error}"
    );

    let root = Config::parse(&format!("{CONFIG}{DEPLOYMENT}")).unwrap();
    let nested = CONFIG.replace("path = '.'", "path = 'app'");
    let nested = Config::parse(&format!("{nested}{DEPLOYMENT}")).unwrap();
    assert_eq!(
        Workflow::Deploy.template(&nested).unwrap(),
        Workflow::Deploy.template(&root).unwrap()
    );

    let parent = CONFIG.replace("path = '.'", "path = '../app'");
    let error = Config::parse(&format!("{parent}{DEPLOYMENT}")).unwrap_err();
    assert!(error.to_string().contains("recipes[0].path"), "{error}");
}

#[test]
fn private_game_deploy_rejects_unbounded_inputs_and_raw_workflow_values() {
    for url in [
        "http://game.example.org/",
        "https://game.example.org",
        "https://game.example.org/path",
        "https://game.example.org//",
        "https://game.example.org/?checked=false",
        "https://user@game.example.org/",
        "https://game.example.org:443/",
        "https://game..example.org/",
        "https://-game.example.org/",
    ] {
        let edited = DEPLOYMENT.replace("https://game.example.org/", url);
        let error = Config::parse(&format!("{CONFIG}{edited}")).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("workflows.deploy.deployment_url"),
            "{error}"
        );
    }
    for (old, replacement, field) in [
        (
            "4444444444444444444444444444444444444444",
            "main",
            "komizo_ref",
        ),
        ("example-game", "bad/name", "application"),
    ] {
        let error = Config::parse(&format!("{CONFIG}{}", DEPLOYMENT.replace(old, replacement)))
            .unwrap_err();
        assert!(error.to_string().contains(field), "{error}");
    }
    for field in [
        "run",
        "yaml",
        "path",
        "environment",
        "runner",
        "webhook_url",
    ] {
        let error =
            Config::parse(&format!("{CONFIG}{DEPLOYMENT}{field} = 'override'\n")).unwrap_err();
        assert!(error.to_string().contains(field), "{error}");
    }
}

#[test]
fn private_game_render_owns_only_deploy_and_detects_missing_or_edited_bytes() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    let configuration = format!("{CONFIG}{DEPLOYMENT}");
    fs::write(root.join("akros.toml"), &configuration).unwrap();
    fs::write(
        root.join("project.godot"),
        "[application]\nconfig/name=\"Example game\"\n",
    )
    .unwrap();
    let config = Config::parse(&configuration).unwrap();
    let path = root.join(DEPLOY);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let ops = root.join(".github/workflows/ops.yml");
    fs::write(&ops, "name: Existing operations\n").unwrap();
    let drift = || {
        akros_check::check(root)
            .unwrap()
            .into_iter()
            .filter(|finding| finding.rule == Rule::WorkflowDrift && finding.path == DEPLOY)
            .count()
    };
    assert_eq!(
        Workflow::Deploy.check(root, &config).unwrap(),
        Some(Drift::Missing)
    );
    assert_eq!(drift(), 1);
    assert_eq!(render(root, &config).unwrap(), [DEPLOY]);
    let expected = fs::read(&path).unwrap();
    assert!(render(root, &config).unwrap().is_empty());
    assert_eq!(drift(), 0);
    fs::write(&path, "name: Local edit\n").unwrap();
    assert_eq!(
        Workflow::Deploy.check(root, &config).unwrap(),
        Some(Drift::Edited)
    );
    assert_eq!(drift(), 1);
    assert_eq!(render(root, &config).unwrap(), [DEPLOY]);
    assert_eq!(fs::read(&path).unwrap(), expected);
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(render(root, &config).is_err());
    assert!(Workflow::Deploy.check(root, &config).is_err());
    assert_eq!(drift(), 1);
    assert_eq!(
        fs::read_to_string(&ops).unwrap(),
        "name: Existing operations\n"
    );
}
