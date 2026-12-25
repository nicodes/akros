use akros_config::{Config, parse_yaml};
use akros_init::workflow::Workflow;
use serde_json::json;

const PACKAGE: &str = "version = 2\n[[recipes]]\nname = 'rust-package'\npath = '.'\n";
const BACKEND: &str = "version = 2\n[[recipes]]\nname = 'rust-backend'\npath = 'service'\n";
const WEBSITE: &str = "version = 2\n[[recipes]]\nname = 'typescript-website'\npath = '.'\n";
const ADVISORY: &str =
    "[workflows.security]\nkind = 'dependency-advisory'\ndaily_at_utc = '04:17'\n";

#[test]
fn advisory_security_accepts_only_a_daily_utc_time_on_version_two() {
    for recipe in [PACKAGE, BACKEND] {
        let config = Config::parse(&format!("{recipe}{ADVISORY}")).unwrap();
        assert!(Workflow::Security.template(&config).is_some());
    }
    let old = Config::parse(&format!("version = 1\nstack = 'rust-cli'\n{ADVISORY}")).unwrap_err();
    assert!(old.to_string().contains("requires configuration version 2"));
    let time =
        Config::parse(&format!("{PACKAGE}{ADVISORY}").replace("04:17", "24:00")).unwrap_err();
    assert!(time.to_string().contains("daily UTC time in HH:MM"));
    let missing = Config::parse(&format!(
        "{PACKAGE}[workflows.security]\nkind = 'dependency-advisory'\n"
    ))
    .unwrap_err();
    assert!(missing.to_string().contains("daily_at_utc"));
    for field in [
        "runner = 'ubuntu-latest'",
        "task = 'other'",
        "timeout = 45",
        "permissions = { issues = 'write' }",
    ] {
        let error = Config::parse(&format!("{PACKAGE}{ADVISORY}{field}\n")).unwrap_err();
        assert!(error.to_string().contains("unknown field"));
    }
}

#[test]
fn advisory_security_renders_the_read_only_job() {
    let config = Config::parse(&format!("{PACKAGE}{ADVISORY}")).unwrap();
    let workflow = Workflow::Security;
    let template = workflow.template(&config).unwrap();
    assert!(!template.contains('\r'));
    assert_eq!(
        parse_yaml(workflow.path(), &template).unwrap(),
        json!({
            "name": "Security",
            "on": {"schedule": [{"cron": "17 4 * * *"}], "workflow_dispatch": null},
            "permissions": {},
            "concurrency": {"group": "security-${{ github.ref }}", "cancel-in-progress": false},
            "jobs": {"audit": {
                "name": "Dependency advisories",
                "if": "github.ref == 'refs/heads/main'",
                "runs-on": "ubuntu-24.04",
                "timeout-minutes": 20,
                "permissions": {"contents": "read"},
                "env": {"MISE_LOCKED": "true"},
                "steps": [
                    {"uses": "actions/checkout@v7", "with": {"persist-credentials": false}},
                    {"uses": "./.akros"},
                    {"run": "mise run test:security"},
                ],
            }},
        })
    );
}

#[test]
fn website_advisory_security_adds_setup_and_runs_only_a_fixed_task() {
    let profile = ADVISORY.replace("dependency-advisory", "website-advisory");
    for task in ["test:security", "vuln"] {
        let config = Config::parse(&format!("{WEBSITE}{profile}task = '{task}'\n")).unwrap();
        let actual = Workflow::Security.template(&config).unwrap();
        let parsed = parse_yaml(Workflow::Security.path(), &actual).unwrap();
        let commands = parsed["jobs"]["audit"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|step| step["run"].as_str())
            .collect::<Vec<_>>();
        let selected = format!("mise run {task}");
        assert_eq!(commands, ["mise run setup", selected.as_str()]);
    }
    assert!(Config::parse(&format!("{WEBSITE}{profile}task = 'custom'\n")).is_err());
    assert!(Config::parse(&format!("{PACKAGE}{profile}task = 'vuln'\n")).is_err());
}
