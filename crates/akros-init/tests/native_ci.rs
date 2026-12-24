use akros_config::{CiWorkflow, Config, Rule, proof::CI};
use akros_init::workflow::{self, Workflow};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

const CONFIG: &str = "version = 2\n[[recipes]]\nname = 'rust-cli'\npath = '.'\n";
const DECLARATION: &str = "[workflows]\nci = 'rust-cli-native'\n";

fn config() -> Config {
    Config::parse(&format!("{CONFIG}{DECLARATION}")).unwrap()
}

#[test]
fn native_ci_uses_the_existing_five_platform_contract() {
    let config = config();
    assert_eq!(config.workflows.ci, Some(CiWorkflow::RustCliNative));
    let source = Workflow::Ci.template(&config).unwrap();
    let ci: Value = serde_saphyr::from_str(&source).unwrap();
    assert_eq!(ci["name"], "ci");
    assert_eq!(ci["on"].as_object().unwrap().len(), 4);
    assert_eq!(
        ci["on"]["pull_request"]["types"],
        json!(["opened", "synchronize", "reopened", "ready_for_review"])
    );
    assert_eq!(
        ci["on"]["merge_group"]["types"],
        json!(["checks_requested"])
    );
    assert_eq!(ci["on"]["push"]["branches"], json!(["main"]));
    let inputs = ci["on"]["workflow_dispatch"]["inputs"].as_object().unwrap();
    assert_eq!(inputs.len(), 3);
    for name in ["head", "pr", "source"] {
        assert_eq!(inputs[name]["type"], "string");
    }
    assert!(ci.get("cache-mode").is_none());
    assert_eq!(ci["jobs"].as_object().unwrap().len(), 2);
    let test = &ci["jobs"]["test"];
    let native = &ci["jobs"]["native"];
    assert_eq!(
        test["name"],
        "${{ github.event.pull_request.draft == true && 'Draft - Test' || inputs.head != '' && 'Validate dependency merge' || 'Test' }}"
    );
    assert_eq!(test["runs-on"], "ubuntu-24.04");
    assert_eq!(test["timeout-minutes"], 45);
    assert_eq!(
        native["name"],
        "${{ github.event.pull_request.draft == true && 'Draft - Build and test' || 'Build and test' }} (${{ matrix.platform }}-${{ matrix.arch }})"
    );
    assert_eq!(native["runs-on"], "${{ matrix.runner }}");
    assert_eq!(native["timeout-minutes"], "${{ matrix.timeout_minutes }}");
    assert_eq!(native["defaults"]["run"]["shell"], "bash");
    assert_eq!(native["strategy"]["fail-fast"], false);
    let matrix = &native["strategy"]["matrix"]["include"];
    assert_eq!(
        matrix,
        &json!([
            {"target": "x86_64-unknown-linux-musl", "runner": "ubuntu-24.04", "platform": "Linux", "arch": "x86_64", "timeout_minutes": 55},
            {"target": "aarch64-unknown-linux-musl", "runner": "ubuntu-24.04-arm", "platform": "Linux", "arch": "arm64", "timeout_minutes": 25},
            {"target": "aarch64-apple-darwin", "runner": "macos-15", "platform": "Darwin", "arch": "arm64", "timeout_minutes": 25},
            {"target": "x86_64-apple-darwin", "runner": "macos-15-intel", "platform": "Darwin", "arch": "x86_64", "timeout_minutes": 25},
            {"target": "x86_64-pc-windows-msvc", "runner": "windows-2025", "platform": "Windows", "arch": "x86_64", "timeout_minutes": 25},
        ])
    );
    for job in [test, native] {
        assert_eq!(job["if"], "github.event.pull_request.draft != true");
        assert_eq!(job["permissions"], json!({"contents": "read"}));
        let steps = job["steps"].as_array().unwrap();
        assert_eq!(steps[0]["uses"], "actions/checkout@v7");
        assert_eq!(steps[0]["with"]["persist-credentials"], false);
        assert_eq!(steps[1]["name"], "Confirm dispatched source");
        assert_eq!(steps[2]["name"], "Prepare proposed dependency merge");
        assert_eq!(
            steps[3],
            json!({"uses": "./.akros", "with": {"cache": "cargo"}})
        );
    }
    assert_eq!(test["steps"][2]["with"]["task"], "prepare-merge");
    assert_eq!(
        test["steps"].as_array().unwrap().last().unwrap()["env"]["AKROS_TREE"],
        "${{ steps.merge.outputs.tree }}"
    );
    let prepare = native["steps"][2]["run"].as_str().unwrap();
    assert!(prepare.contains("test \"$GITHUB_ACTOR\" = 'github-actions[bot]'"));
    assert!(
        prepare.contains("test \"$(git show -s --format=%P HEAD)\" = \"$AKROS_BASE $AKROS_HEAD\"")
    );
}

fn has_workflow_drift(root: &Path) -> bool {
    akros_check::check(root)
        .unwrap()
        .iter()
        .any(|finding| finding.rule == Rule::WorkflowDrift && finding.path == CI)
}

#[test]
fn native_ci_renders_deterministically_and_reports_drift() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let config = config();
    let authored = format!("{CONFIG}{DECLARATION}");
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    fs::write(root.join("akros.toml"), &authored).unwrap();
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    assert_eq!(
        workflow::check_ci(root, &config).unwrap(),
        Some(workflow::Drift::Missing)
    );
    assert!(has_workflow_drift(root));
    assert!(workflow::render_ci(root, &config).unwrap());
    let ci = root.join(CI);
    let rendered = fs::read_to_string(&ci).unwrap();
    assert_eq!(rendered, Workflow::Ci.template(&config).unwrap());
    assert!(!workflow::render_ci(root, &config).unwrap());
    assert_eq!(workflow::check_ci(root, &config).unwrap(), None);
    assert!(!has_workflow_drift(root));

    fs::write(&ci, rendered.replace('\n', "\r\n")).unwrap();
    assert_eq!(
        workflow::check_ci(root, &config).unwrap(),
        Some(workflow::Drift::Edited)
    );
    assert!(has_workflow_drift(root));

    let changed = rendered.replace("macos-15-intel", "macos-15");
    fs::write(&ci, &changed).unwrap();
    assert_eq!(
        workflow::check_ci(root, &config).unwrap(),
        Some(workflow::Drift::Edited)
    );
    assert!(has_workflow_drift(root));
    assert_eq!(fs::read_to_string(&ci).unwrap(), changed);
    assert!(workflow::render_ci(root, &config).unwrap());
    assert_eq!(fs::read_to_string(&ci).unwrap(), rendered);
    assert_eq!(
        fs::read_to_string(root.join("akros.toml")).unwrap(),
        authored
    );
}

#[test]
fn native_ci_refuses_a_different_recipe_or_a_nonregular_destination() {
    let legacy = format!("version = 1\nstack = 'rust-cli'\n{DECLARATION}");
    let wrong_recipe = format!(
        "{}{DECLARATION}",
        CONFIG.replace("rust-cli", "rust-package")
    );
    for authored in [legacy, wrong_recipe] {
        let error = Config::parse(&authored).unwrap_err();
        assert!(error.to_string().contains("workflows.ci"));
        assert!(error.to_string().contains("version 2 rust-cli recipe"));
    }
    let fixture = tempfile::tempdir().unwrap();
    let ci = fixture.path().join(CI);
    fs::create_dir_all(&ci).unwrap();
    assert!(workflow::check_ci(fixture.path(), &config()).is_err());
    assert!(workflow::render_ci(fixture.path(), &config()).is_err());
    assert!(ci.is_dir());
}
