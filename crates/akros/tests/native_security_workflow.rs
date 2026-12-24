use akros_config::{Config, Rule, parse_yaml};
use akros_init::workflow::{Drift, Workflow, render};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::process::Command;

const ROOT_RUST: &str = "version = 2\n[[recipes]]\nname = 'rust-cli'\npath = '.'\n";
const SECURITY: &str = "[workflows.security]\nkind = 'rust-cli-native'\ndaily_at_utc = '04:07'\n";

#[test]
fn native_security_accepts_only_a_daily_utc_time_and_root_rust_cli() {
    for (time, cron) in [("00:00", "0 0 * * *"), ("23:59", "59 23 * * *")] {
        let config =
            Config::parse(&format!("{ROOT_RUST}{SECURITY}").replace("04:07", time)).unwrap();
        let template = Workflow::Security.template(&config).unwrap();
        assert!(template.contains(&format!("cron: '{cron}'")));
    }
    for time in ["4:07", "04:7", "24:00", "02:60", "02:15Z", "15 2 * * *"] {
        let error =
            Config::parse(&format!("{ROOT_RUST}{SECURITY}").replace("04:07", time)).unwrap_err();
        assert!(error.to_string().contains("daily UTC time in HH:MM"));
    }
    for base in [
        "version = 1\nstack = 'rust-cli'\n".to_owned(),
        ROOT_RUST.replace("rust-cli", "rust-package"),
        ROOT_RUST.replace("'.'", "'tools'"),
    ] {
        let error = Config::parse(&format!("{base}{SECURITY}")).unwrap_err();
        assert!(error.to_string().contains("version 2 rust-cli recipe at ."));
    }
    let unknown = Config::parse(&format!("{ROOT_RUST}{SECURITY}timeout = 2\n")).unwrap_err();
    assert!(unknown.to_string().contains("unknown field"));
    assert!(
        Config::parse(&format!("{ROOT_RUST}{SECURITY}").replace("rust-cli-native", "other"))
            .is_err()
    );
}

#[test]
fn native_security_keeps_the_audit_and_alert_contract() {
    let config = Config::parse(&format!("{ROOT_RUST}{SECURITY}")).unwrap();
    let path = Workflow::Security.path();
    let template = Workflow::Security.template(&config).unwrap();
    assert!(!template.contains('\r'));
    let document = parse_yaml(path, &template).unwrap();
    assert_eq!(document["name"], "Security");
    assert_eq!(
        document["on"],
        json!({"schedule": [{"cron": "7 4 * * *"}], "workflow_dispatch": null})
    );
    assert_eq!(document["permissions"], json!({}));
    assert_eq!(
        document["concurrency"],
        json!({"group": "security-${{ github.ref }}", "cancel-in-progress": false})
    );
    assert_eq!(document["jobs"].as_object().unwrap().len(), 1);
    let audit = &document["jobs"]["audit"];
    assert!(audit.get("name").is_none());
    assert_eq!(audit["if"], "github.ref == 'refs/heads/main'");
    assert_eq!(audit["runs-on"], "ubuntu-24.04");
    assert_eq!(audit["timeout-minutes"], 75);
    assert_eq!(
        audit["permissions"],
        json!({"contents": "read", "issues": "write"})
    );
    let steps = audit["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 5);
    assert_eq!(
        steps[..4],
        [
            json!({"uses": "actions/checkout@v7", "with": {"persist-credentials": false}}),
            json!({"uses": "./.akros", "with": {"cache": "cargo"}}),
            json!({"run": "mise run setup"}),
            json!({"run": "mise run test:security"}),
        ]
    );
    let alert = &steps[4];
    assert_eq!(alert["name"], "Report security check failure");
    assert_eq!(alert["if"], "failure()");
    assert_eq!(alert["env"], json!({"GH_TOKEN": "${{ github.token }}"}));
    let command = alert["run"].as_str().unwrap();
    assert!(command.contains("gh issue list --state open"));
    assert!(command.contains("gh issue comment"));
    assert!(command.contains("gh issue create"));
}

fn security_drift(root: &Path) -> bool {
    akros_check::check(root).unwrap().iter().any(|finding| {
        finding.rule == Rule::WorkflowDrift && finding.path == Workflow::Security.path()
    })
}

#[test]
fn native_security_render_is_opt_in_and_reports_exact_drift() {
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
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    let config_path = root.join("akros.toml");
    fs::write(&config_path, ROOT_RUST).unwrap();
    let workflow = Workflow::Security;
    let path = root.join(workflow.path());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "name: Authored audit\n").unwrap();
    assert!(!security_drift(root));
    assert!(render(root, &Config::load(root).unwrap()).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "name: Authored audit\n");
    fs::remove_file(&path).unwrap();

    let authored = format!("{ROOT_RUST}{SECURITY}");
    fs::write(&config_path, &authored).unwrap();
    let config = Config::load(root).unwrap();
    assert_eq!(workflow.check(root, &config).unwrap(), Some(Drift::Missing));
    assert!(security_drift(root));

    assert_eq!(render(root, &config).unwrap(), [workflow.path()]);
    assert_eq!(workflow.check(root, &config).unwrap(), None);
    assert!(!security_drift(root));
    assert!(render(root, &config).unwrap().is_empty());
    let edited = fs::read_to_string(&path)
        .unwrap()
        .replace("7 4 * * *", "8 4 * * *");
    fs::write(&path, &edited).unwrap();
    assert_eq!(workflow.check(root, &config).unwrap(), Some(Drift::Edited));
    assert!(security_drift(root));
    assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    assert_eq!(fs::read_to_string(config_path).unwrap(), authored);

    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(workflow.check(root, &config).is_err());
    assert!(render(root, &config).is_err());
    assert!(path.is_dir());
}
