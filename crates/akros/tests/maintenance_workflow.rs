use akros_config::{Config, parse_yaml};
use akros_init::workflow::Workflow;
use serde_json::{Value, json};

const CONFIG: &str = "version = 2\n[[recipes]]\nname = 'rust-cli'\npath = '.'\n";
const TOOLS: &str = "kind = 'tools'\nschedule = 'daily'\n";
const TOOLS_AND_PACKAGES: &str = "kind = 'tools-and-packages'\n";

fn maintenance(declaration: &str) -> Value {
    let config = Config::parse(&format!("{CONFIG}[workflows.maintenance]\n{declaration}")).unwrap();
    let workflow = Workflow::Maintenance;
    let template = workflow.template(&config).unwrap();
    assert!(!template.contains('\r'));
    parse_yaml(workflow.path(), &template).unwrap()
}

#[test]
fn maintenance_accepts_only_the_existing_schedule_selectors() {
    let config = Config::parse(CONFIG).unwrap();
    assert!(Workflow::Maintenance.template(&config).is_none());
    let old = Config::parse(&format!(
        "version = 1\nstack = 'rust-cli'\n[workflows.maintenance]\n{TOOLS}"
    ))
    .unwrap_err();
    assert!(old.to_string().contains("requires configuration version 2"));

    for declaration in [
        "kind = 'tools'\n",
        "kind = 'tools'\nschedule = 'tuesday'\n",
        "kind = 'tools'\nschedule = '21 9 * * *'\n",
        "kind = 'tools'\nschedule = 'daily'\nrunner = 'ubuntu-24.04'\n",
        "kind = 'tools-and-packages'\nschedule = 'daily'\n",
        "kind = 'tools-and-packages'\npackage_path = 'elsewhere'\n",
        "kind = 'arbitrary'\n",
    ] {
        let error =
            Config::parse(&format!("{CONFIG}[workflows.maintenance]\n{declaration}")).unwrap_err();
        assert!(error.to_string().contains("workflows.maintenance"));
    }
}

#[test]
fn maintenance_preserves_the_fixed_tool_report() {
    for (schedule, cron) in [("daily", "21 9 * * *"), ("monday", "53 9 * * 1")] {
        let workflow = maintenance(&format!("kind = 'tools'\nschedule = '{schedule}'\n"));
        assert_eq!(
            workflow,
            json!({
                "name": "Maintenance",
                "on": {"workflow_dispatch": null, "schedule": [{"cron": cron}]},
                "permissions": {},
                "concurrency": {"group": "dependency-maintenance-tools", "cancel-in-progress": false},
                "jobs": {"tools": {
                    "name": "Check tool versions",
                    "if": "github.ref == 'refs/heads/main'",
                    "runs-on": "blacksmith-2vcpu-ubuntu-2404",
                    "timeout-minutes": 45,
                    "permissions": {"contents": "read"},
                    "steps": [
                        {"uses": "actions/checkout@v7", "with": {"persist-credentials": false}},
                        {"uses": "./.akros"},
                        {
                            "name": "Record currently available tool updates",
                            "env": {"MISE_GITHUB_TOKEN": "${{ github.token }}"},
                            "run": "mkdir -p .artifacts\nmise outdated --local --bump --json > .artifacts/tool-updates.json\n",
                        },
                        {"uses": "actions/upload-artifact@v7", "if": "always()", "with": {
                            "name": "tool-updates", "path": ".artifacts/tool-updates.json",
                            "if-no-files-found": "warn", "retention-days": 30, "include-hidden-files": true,
                        }},
                    ],
                }},
            })
        );
    }
}

#[test]
fn maintenance_routes_each_monday_schedule_and_manual_dispatch() {
    let mut expected = maintenance(TOOLS);
    expected["on"]["schedule"] = json!([{"cron": "25 9 * * 1"}, {"cron": "25 13 * * 1"}]);
    expected["jobs"]["tools"]["if"] = json!(
        "github.ref == 'refs/heads/main' && (github.event_name == 'workflow_dispatch' || github.event.schedule == '25 9 * * 1')"
    );
    expected["jobs"]["packages"] = json!({
        "name": "Check package versions",
        "if": "github.ref == 'refs/heads/main' && (github.event_name == 'workflow_dispatch' || github.event.schedule == '25 13 * * 1')",
        "runs-on": "blacksmith-2vcpu-ubuntu-2404",
        "timeout-minutes": 130,
        "permissions": {"contents": "read"},
        "steps": [
            {"uses": "actions/checkout@v7", "with": {"persist-credentials": false}},
            {"uses": "./.akros"},
            {"run": "mise install --locked bun"},
            {
                "name": "Record available app package updates", "working-directory": "app",
                "run": "mkdir -p ../.artifacts\nbun outdated > ../.artifacts/package-updates.txt\n",
            },
            {"uses": "actions/upload-artifact@v7", "if": "always()", "with": {
                "name": "package-updates", "path": ".artifacts/package-updates.txt",
                "if-no-files-found": "warn", "retention-days": 30,
            }},
        ],
    });
    assert_eq!(maintenance(TOOLS_AND_PACKAGES), expected);
}
