use akros_config::{Config, PIN_PATH, Pin, ReleaseTag, Rule, parse_yaml, proof::CI};
use akros_init::workflow::{Drift, Workflow, check_ci, render, render_ci, update};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::process::Command;

const CONFIG: &str = "version = 2\n[[recipes]]\nname = 'godot-addon'\npath = 'addon'\n";
const DECLARATION: &str = "[workflows]\nci = 'godot-addon'\n";
const RELEASE: &str = "[workflows.release]\nkind = 'godot-addon'\naddon = '@example_fixture'\nenvironment = 'release'\n";
const RUST_CONFIG: &str = "version = 2\n[[recipes]]\nname = 'rust-cli'\npath = '.'\n";
const GODOT_APP_CONFIG: &str = "version = 2\n[[recipes]]\nname = 'godot-app'\npath = 'app'\n";
const SOURCE_BOUND_CI: &str = "[workflows]\nci = 'godot-app-source-bound'\n";
const PREPARED_APPLICATION: &str = "[workflows.ci]\nkind = 'prepared-application'\n";
const NATIVE_RELEASE: &str =
    "[workflows.release]\nkind = 'rust-cli-native'\nbinary = 'example-cli'\nbaseline = '1.2.3'\n";
const EXPECTED: &[u8] = include_bytes!("fixtures/generated-workflow/ci.yml");
const EXPECTED_RELEASE: &[u8] = include_bytes!("fixtures/generated-workflow/release.yml");
const OLD_PIN: &str = "name: App\nruns:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@1111111111111111111111111111111111111111  # v1.0.0\n";

fn fixture(config: &str) -> tempfile::TempDir {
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
    fs::create_dir(root.join("addon")).unwrap();
    fs::write(
        root.join("addon/plugin.cfg"),
        "[plugin]\nname = \"Lantern\"\n",
    )
    .unwrap();
    fs::write(root.join("akros.toml"), config).unwrap();
    app
}

#[test]
fn source_checks_are_opt_in_and_use_the_fixed_script() {
    let default = Config::parse(CONFIG).unwrap();
    assert!(Workflow::SourceChecks.template(&default).is_none());
    let config = Config::parse(&format!(
        "{CONFIG}[workflows]\nsource_checks = 'bash-script'\n"
    ))
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let workflow = Workflow::SourceChecks;
    assert_eq!(
        workflow.check(root.path(), &config).unwrap(),
        Some(Drift::Missing)
    );
    assert_eq!(render(root.path(), &config).unwrap(), [workflow.path()]);
    let path = root.path().join(workflow.path());
    let output = fs::read_to_string(&path).unwrap();
    let document = parse_yaml(workflow.path(), &output).unwrap();
    assert_eq!(
        document["on"],
        json!({
            "pull_request": {"types": ["opened", "synchronize", "reopened", "ready_for_review"]}
        })
    );
    let job = &document["jobs"]["source-checks"];
    assert_eq!(job["permissions"], json!({"contents": "read"}));
    assert_eq!(job["runs-on"], "ubuntu-24.04");
    assert_eq!(job["timeout-minutes"], 5);
    assert_eq!(job["steps"][1]["with"]["task"], "binary-only");
    assert_eq!(job["steps"][2]["run"], "akros check");
    assert_eq!(job["steps"][3]["run"], "bash -e scripts/source-checks.sh");
    assert_eq!(workflow.check(root.path(), &config).unwrap(), None);
    fs::write(path, output + "# edited\n").unwrap();
    assert_eq!(
        workflow.check(root.path(), &config).unwrap(),
        Some(Drift::Edited)
    );
    assert!(
        Config::parse(&format!(
            "{CONFIG}[workflows]\nsource_checks = 'other.sh'\n"
        ))
        .is_err()
    );
}

fn drift_findings(root: &Path) -> Vec<akros_check::Finding> {
    akros_check::check(root)
        .unwrap()
        .into_iter()
        .filter(|finding| finding.rule == Rule::WorkflowDrift)
        .collect()
}

#[test]
fn workflow_update_previews_and_applies_only_the_candidate_pin_and_declared_workflows() {
    let recipes = format!("{CONFIG}[[recipes]]\nname = 'rust-cli'\npath = '.'\n");
    let original = format!("delivery = 'komizo'\n{recipes}{DECLARATION}merge = 'ci'\n{RELEASE}");
    let original_config = Config::parse(&original).unwrap();
    let app = fixture(&original);
    let root = app.path();
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join(PIN_PATH), OLD_PIN).unwrap();
    render(root, &original_config).unwrap();
    let attributes = root.join(".gitattributes");
    let original_attributes = "*.txt text eol=lf\n/.github/workflows/*.yml text eol=crlf\n";
    fs::write(&attributes, original_attributes).unwrap();
    let authored = root.join(".github/workflows/audit.yml");
    fs::write(&authored, "name: Audit\n").unwrap();
    let edited_ci = String::from_utf8(EXPECTED.to_vec())
        .unwrap()
        .replace("actions/checkout@v7", "actions/checkout@v8");
    fs::write(root.join(CI), &edited_ci).unwrap();
    assert_eq!(drift_findings(root).len(), 1);

    let declarations = format!(
        "{DECLARATION}merge = 'ci'\npreview_signal = 'ubuntu-24.04'\nsource_checks = 'bash-script'\n{RELEASE}validation_timeout = 25\n\n[workflows.deploy]\nkind = 'komizo-private-fixture'\nkomizo_ref = '{}'\napplication = 'example-fixture'\ncore_ref = '{}'\ncore_release = 'v1.0.0'\nbackup_ref = '{}'\n\n[workflows.security]\nkind = 'rust-cli-native'\ndaily_at_utc = '04:07'\n\n[workflows.documentation]\nhistory = 'full'\n\n[workflows.maintenance]\nkind = 'tools'\nschedule = 'daily'\n",
        "a".repeat(40),
        "b".repeat(40),
        "c".repeat(40)
    );
    let target = Pin::from_release(&"2".repeat(40), ReleaseTag::parse("v1.1.0").unwrap()).unwrap();
    let target_render = |staged: &Path| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(staged)?.permissions().mode() & 0o077, 0);
        }
        assert_eq!(Pin::load(staged).unwrap(), target);
        let candidate = Config::parse(&fs::read_to_string(staged.join("akros.toml"))?)?;
        assert_eq!(render(staged, &candidate)?.len(), Workflow::ALL.len());
        Ok(())
    };
    let expected = [
        "akros.toml",
        PIN_PATH,
        ".gitattributes",
        CI,
        Workflow::Release.path(),
        Workflow::Deploy.path(),
        Workflow::Security.path(),
        Workflow::Documentation.path(),
        Workflow::Maintenance.path(),
        Workflow::PreviewSignal.path(),
        Workflow::SourceChecks.path(),
    ];
    assert_eq!(
        update(root, &target, Some(&declarations), false, target_render).unwrap(),
        expected
    );
    assert_eq!(fs::read_to_string(root.join(PIN_PATH)).unwrap(), OLD_PIN);
    assert_eq!(
        fs::read_to_string(root.join("akros.toml")).unwrap(),
        original
    );
    assert_eq!(fs::read_to_string(root.join(CI)).unwrap(), edited_ci);
    assert_eq!(
        fs::read_to_string(&attributes).unwrap(),
        original_attributes
    );
    assert!(!root.join(Workflow::Deploy.path()).exists());
    assert!(!root.join(Workflow::Security.path()).exists());
    assert!(!root.join(Workflow::Maintenance.path()).exists());
    assert!(!root.join(Workflow::PreviewSignal.path()).exists());
    assert!(!root.join(Workflow::SourceChecks.path()).exists());

    assert_eq!(
        update(root, &target, Some(&declarations), true, target_render).unwrap(),
        expected
    );
    assert_eq!(Pin::load(root).unwrap(), target);
    let source = fs::read_to_string(root.join("akros.toml")).unwrap();
    let config = Config::parse(&source).unwrap();
    assert_eq!(config.version, original_config.version);
    assert_eq!(config.delivery, original_config.delivery);
    assert_eq!(config.recipes, original_config.recipes);
    assert!(source.contains("validation_timeout = 25"));
    let security = fs::read_to_string(root.join(Workflow::Security.path())).unwrap();
    assert!(security.contains("cron: '7 4 * * *'"));
    assert_eq!(fs::read_to_string(authored).unwrap(), "name: Audit\n");
    assert!(drift_findings(root).is_empty());
    let mut expected_attributes = original_attributes.to_owned();
    for workflow in Workflow::ALL {
        expected_attributes.push_str(&format!("/{} text eol=lf\n", workflow.path()));
    }
    assert_eq!(
        fs::read_to_string(&attributes).unwrap(),
        expected_attributes
    );
    assert!(
        update(root, &target, None, true, target_render)
            .unwrap()
            .is_empty()
    );
    for args in [
        &["add", "."][..],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Update workflows",
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
    }
    let checkout = tempfile::tempdir().unwrap();
    let status = Command::new("git")
        .args(["clone", "-q", "-c", "core.autocrlf=true", "--"])
        .arg(root)
        .arg(checkout.path())
        .status()
        .unwrap();
    assert!(status.success());
    for workflow in Workflow::ALL {
        let path = workflow.path();
        assert_eq!(
            fs::read(root.join(path)).unwrap(),
            fs::read(checkout.path().join(path)).unwrap()
        );
    }
    assert_eq!(
        fs::read(checkout.path().join(".github/workflows/audit.yml")).unwrap(),
        b"name: Audit\r\n"
    );
}

#[test]
fn documentation_policy_preserves_the_direct_check_and_checkout_modes() {
    use serde_json::json;

    let privacy_aware = json!("${{ github.event.repository.private && 1 || 0 }}");
    for (history, depth) in [
        ("", privacy_aware.clone()),
        ("history = 'privacy-aware'\n", privacy_aware),
        ("history = 'full'\n", json!(0)),
    ] {
        let config =
            Config::parse(&format!("{CONFIG}[workflows.documentation]\n{history}")).unwrap();
        let workflow = Workflow::Documentation;
        let yaml = workflow.template(&config).unwrap();
        assert_eq!(
            akros_config::parse_yaml(workflow.path(), &yaml).unwrap(),
            json!({
                "name": "Documentation policy",
                "run-name": "${{ case(github.event.pull_request.draft == true, format('Draft PR #{0} · ', github.event.pull_request.number), '') }}${{ github.event.pull_request.title || github.event.head_commit.message || github.ref_name }}",
                "on": {
                    "push": { "branches": ["main"], "tags": ["**"] },
                    "pull_request": { "types": ["opened", "synchronize", "reopened", "ready_for_review"] },
                    "merge_group": null,
                    "workflow_dispatch": null
                },
                "permissions": {},
                "jobs": {
                    "documentation-policy": {
                        "if": "${{ (github.event.pull_request.draft != true) }}",
                        "name": "${{ case(github.event.pull_request.draft == true, 'Draft - ', '') }}Documentation policy",
                        "runs-on": "ubuntu-24.04",
                        "timeout-minutes": 3,
                        "permissions": { "contents": "read" },
                        "steps": [
                            {
                                "name": "Check out source",
                                "uses": "actions/checkout@v7",
                                "with": { "persist-credentials": false, "fetch-depth": depth }
                            },
                            {
                                "name": "Check documentation boundary",
                                "env": { "REQUIRE_CLEAN_HISTORY": "${{ !github.event.repository.private }}" },
                                "run": "python3 .github/scripts/check-documentation.py"
                            }
                        ]
                    }
                }
            })
        );
    }
}

#[test]
fn documentation_policy_is_opt_in_and_reports_drift_at_its_fixed_path() {
    let app = fixture(CONFIG);
    let root = app.path();
    let workflow = Workflow::Documentation;
    let path = workflow.path();
    assert_eq!(path, ".github/workflows/documentation-policy.yml");
    assert!(workflow.template(&Config::load(root).unwrap()).is_none());
    assert!(drift_findings(root).is_empty());

    let declaration = "[workflows.documentation]\n";
    for invalid in [
        format!("version = 1\nstack = 'github-actions'\n{declaration}"),
        format!("{CONFIG}{declaration}history = 'shallow'\n"),
        format!("{CONFIG}{declaration}history = 0\n"),
        format!("{CONFIG}{declaration}run = 'custom script'\n"),
    ] {
        let error = Config::parse(&invalid).unwrap_err();
        assert!(
            error.to_string().contains("workflows.documentation"),
            "{error}"
        );
    }
    fs::write(root.join("akros.toml"), format!("{CONFIG}{declaration}")).unwrap();
    let config = Config::load(root).unwrap();
    assert_eq!(workflow.check(root, &config).unwrap(), Some(Drift::Missing));
    assert_eq!(render(root, &config).unwrap(), [path]);
    assert!(render(root, &config).unwrap().is_empty());
    assert!(drift_findings(root).is_empty());

    fs::write(root.join(path), "name: Altered\n").unwrap();
    assert_eq!(workflow.check(root, &config).unwrap(), Some(Drift::Edited));
    let findings = drift_findings(root);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].path, path);
}

#[test]
fn workflow_update_keeps_explicit_workflow_declarations_byte_stable() {
    let original = format!(
        "{CONFIG}\n[project]\nname = 'Lantern'\nkind = 'package'\ncomponent = 'Addon'\n\n[merge]\nmode = 'auto'\n\n# Managed workflows for this caller.\n[workflows]\nci  = 'godot-addon' # Keep this comment.\nmerge = 'ci'\n"
    );
    let app = fixture(&original);
    let root = app.path();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join(PIN_PATH), OLD_PIN).unwrap();
    let pin = Pin::load(root).unwrap();
    render(root, &Config::parse(&original).unwrap()).unwrap();

    let declarations = format!("[workflows]\nci = \"godot-addon\"\nmerge = \"ci\"\n\n{RELEASE}");
    let target_render = |staged: &Path| {
        let config = Config::parse(&fs::read_to_string(staged.join("akros.toml"))?)?;
        render(staged, &config)?;
        Ok(())
    };
    assert_eq!(
        update(root, &pin, Some(&declarations), true, target_render).unwrap(),
        ["akros.toml", ".gitattributes", Workflow::Release.path()]
    );
    let second = update(root, &pin, Some(&declarations), true, target_render).unwrap();
    assert!(second.is_empty(), "second apply planned {second:?}");
    assert_eq!(
        fs::read_to_string(root.join("akros.toml")).unwrap(),
        format!("{original}\n{RELEASE}")
    );
}

#[test]
fn workflow_update_refuses_a_failed_render_or_changed_destination_before_writing() {
    let original = format!("{CONFIG}{DECLARATION}");
    let app = fixture(&original);
    let root = app.path();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join(PIN_PATH), OLD_PIN).unwrap();
    let target = Pin::from_release(&"2".repeat(40), ReleaseTag::parse("v1.1.0").unwrap()).unwrap();
    for declarations in [
        "version = 2\n[workflows]\nci = 'godot-addon'\n",
        "[workflows]\nmerge = 'ci'\n",
    ] {
        assert!(
            update(root, &target, Some(declarations), true, |_| {
                panic!("refuse invalid update scope before invoking a renderer")
            })
            .is_err()
        );
    }
    let error = update(root, &target, None, true, |_| Err("target failed".into())).unwrap_err();
    assert_eq!(error.to_string(), "target failed");
    assert!(!root.join(CI).exists());

    let config = Config::parse(&original).unwrap();
    render(root, &config).unwrap();
    let error = update(root, &target, None, true, |staged| {
        render(staged, &config)?;
        fs::write(root.join(CI), "name: Concurrent change\n")?;
        Ok(())
    })
    .unwrap_err();
    assert!(error.to_string().contains("changed while preparing"));
    assert_eq!(fs::read_to_string(root.join(PIN_PATH)).unwrap(), OLD_PIN);
    assert_eq!(
        fs::read_to_string(root.join("akros.toml")).unwrap(),
        original
    );
    assert_eq!(
        fs::read_to_string(root.join(CI)).unwrap(),
        "name: Concurrent change\n"
    );
}

#[test]
fn render_writes_only_ci_and_check_detects_missing_and_edited_bytes() {
    let config = format!("{CONFIG}{DECLARATION}");
    let app = fixture(&config);
    let root = app.path();
    let declaration = Config::load(root).unwrap();
    let ci = root.join(CI);
    assert_eq!(check_ci(root, &declaration).unwrap(), Some(Drift::Missing));
    assert!(!root.join(".github").exists());
    let missing = drift_findings(root);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].path, CI);
    assert_eq!(missing[0].json()["severity"], "error");
    assert!(missing[0].message.contains("missing"));

    assert!(render_ci(root, &declaration).unwrap());
    assert_eq!(fs::read(&ci).unwrap(), EXPECTED);
    assert_eq!(check_ci(root, &declaration).unwrap(), None);
    assert!(drift_findings(root).is_empty());

    let release = root.join(".github/workflows/release.yml");
    fs::write(&release, "name: Release\n").unwrap();
    let mise = root.join("mise.toml");
    fs::write(&mise, "# Authored tasks\n").unwrap();
    let mut edited = EXPECTED.to_vec();
    edited.extend_from_slice(b"# Local edit\n");
    fs::write(&ci, &edited).unwrap();
    assert_eq!(check_ci(root, &declaration).unwrap(), Some(Drift::Edited));
    let findings = drift_findings(root);
    assert_eq!(findings.len(), 1);
    assert!(findings[0].message.contains("differs"));
    assert_eq!(fs::read(&ci).unwrap(), edited);

    assert!(render_ci(root, &declaration).unwrap());
    assert_eq!(fs::read(&ci).unwrap(), EXPECTED);
    assert!(!render_ci(root, &declaration).unwrap());
    assert_eq!(fs::read(&ci).unwrap(), EXPECTED);
    assert_eq!(fs::read_to_string(&release).unwrap(), "name: Release\n");
    assert_eq!(fs::read_to_string(&mise).unwrap(), "# Authored tasks\n");
    assert_eq!(fs::read_to_string(root.join("akros.toml")).unwrap(), config);
}

#[test]
fn workflows_are_opt_in_and_use_the_version_two_recipe() {
    for config in [CONFIG, "version = 1\nstack = 'godot-addon'\n"] {
        let app = fixture(config);
        let root = app.path();
        let declaration = Config::load(root).unwrap();
        assert_eq!(check_ci(root, &declaration).unwrap(), None);
        assert!(drift_findings(root).is_empty());
        assert!(render_ci(root, &declaration).is_err());
        assert!(!root.join(".github").exists());
    }
    for config in [
        format!("version = 1\nstack = 'godot-addon'\n{DECLARATION}"),
        format!(
            "{}{DECLARATION}",
            CONFIG.replace("godot-addon", "godot-app")
        ),
        format!(
            "{}{}",
            CONFIG,
            DECLARATION.replace("godot-addon", "../ci.yml")
        ),
    ] {
        let error = Config::parse(&config).unwrap_err();
        assert!(error.to_string().contains("workflows.ci"), "{error}");
    }
}

#[test]
fn javascript_package_ci_preserves_the_single_job_and_source_dispatch() {
    let declaration = "[workflows]\nci = 'javascript-package'\n";
    for config in [CONFIG, "version = 1\nstack = 'github-actions'\n"] {
        let error = Config::parse(&format!("{config}{declaration}")).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("javascript-package CI requires a version 2 github-actions recipe")
        );
    }

    let app = fixture(&format!(
        "version = 2\n[[recipes]]\nname = 'github-actions'\npath = '.'\n{declaration}"
    ));
    let root = app.path();
    let config = Config::load(root).unwrap();
    assert_eq!(check_ci(root, &config).unwrap(), Some(Drift::Missing));
    assert!(render_ci(root, &config).unwrap());
    assert!(!render_ci(root, &config).unwrap());
    assert_eq!(check_ci(root, &config).unwrap(), None);
    assert!(drift_findings(root).is_empty());

    let workflow = akros_config::read_yaml(root, CI).unwrap();
    let dispatch = &workflow["on"]["workflow_dispatch"]["inputs"];
    assert_eq!(dispatch.as_object().unwrap().len(), 1);
    assert_eq!(dispatch["source"]["type"], "string");
    assert_eq!(dispatch["source"]["required"], false);
    let jobs = workflow["jobs"].as_object().unwrap();
    assert_eq!(jobs.len(), 1);
    let job = &jobs["test"];
    assert_eq!(job["runs-on"], "ubuntu-22.04");
    assert_eq!(job["timeout-minutes"], 10);
    assert_eq!(job["if"], "github.event.pull_request.draft != true");
    assert_eq!(
        job["steps"][1]["run"],
        "test \"$GITHUB_SHA\" = \"$EXPECTED_SOURCE\""
    );

    fs::write(root.join(CI), "name: ci\n").unwrap();
    assert_eq!(check_ci(root, &config).unwrap(), Some(Drift::Edited));
    assert_eq!(drift_findings(root).len(), 1);
}

#[test]
fn source_bound_godot_ci_requires_the_app_layout_and_preserves_the_body() {
    for base in [
        CONFIG,
        "version = 1\nstack = 'godot-game'\n",
        "version = 2\n[[recipes]]\nname = 'godot-app'\npath = '.'\n",
    ] {
        let error = Config::parse(&format!("{base}{SOURCE_BOUND_CI}")).unwrap_err();
        assert!(error.to_string().contains("workflows.ci"));
    }
    let error = Config::parse(&format!(
        "{GODOT_APP_CONFIG}[workflows.ci]\nkind = 'godot-app-source-bound'\nrunner = 'ubuntu-24.04'\n"
    ))
    .unwrap_err();
    assert!(error.to_string().contains("workflows.ci"));

    let config = Config::parse(&format!("{GODOT_APP_CONFIG}{SOURCE_BOUND_CI}")).unwrap();
    let output = Workflow::Ci.template(&config).unwrap();
    let body = output
        .strip_prefix("# Generated by Akros. Run akros workflow render to update this file.\n")
        .unwrap();
    assert_eq!(
        akros_config::sha256::digest(body.as_bytes()),
        "8eafb4e3bb637282fab0aa13325c86a6c8debbce14124112a2e0460ea1da9c95"
    );
}

#[test]
fn source_bound_godot_ci_uses_opt_in_drift_and_workflow_updates() {
    let app = fixture(GODOT_APP_CONFIG);
    let root = app.path();
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/project.godot"), "config_version=5\n").unwrap();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join(PIN_PATH), OLD_PIN).unwrap();
    let ci = root.join(CI);
    fs::create_dir_all(ci.parent().unwrap()).unwrap();
    let authored = "name: Existing CI\n";
    fs::write(&ci, authored).unwrap();
    let tasks = root.join("mise.toml");
    fs::write(&tasks, "# Authored product tasks\n").unwrap();
    let undeclared = Config::load(root).unwrap();
    assert!(render_ci(root, &undeclared).is_err());
    assert_eq!(check_ci(root, &undeclared).unwrap(), None);
    assert!(drift_findings(root).is_empty());
    assert_eq!(fs::read_to_string(&ci).unwrap(), authored);

    let target = Pin::from_release(&"2".repeat(40), ReleaseTag::parse("v1.1.0").unwrap()).unwrap();
    let target_render = |staged: &Path| {
        let config = Config::parse(&fs::read_to_string(staged.join("akros.toml"))?)?;
        assert_eq!(render(staged, &config)?, [CI]);
        Ok(())
    };
    let expected = ["akros.toml", PIN_PATH, ".gitattributes", CI];
    assert_eq!(
        update(root, &target, Some(SOURCE_BOUND_CI), false, target_render).unwrap(),
        expected
    );
    assert_eq!(fs::read_to_string(&ci).unwrap(), authored);
    assert_eq!(
        update(root, &target, Some(SOURCE_BOUND_CI), true, target_render).unwrap(),
        expected
    );
    assert!(
        update(root, &target, None, true, target_render)
            .unwrap()
            .is_empty()
    );

    let config = Config::load(root).unwrap();
    assert_eq!(check_ci(root, &config).unwrap(), None);
    assert!(drift_findings(root).is_empty());
    assert!(!render_ci(root, &config).unwrap());
    fs::write(&ci, authored).unwrap();
    assert_eq!(check_ci(root, &config).unwrap(), Some(Drift::Edited));
    assert_eq!(drift_findings(root)[0].path, CI);
    fs::remove_file(&ci).unwrap();
    assert_eq!(check_ci(root, &config).unwrap(), Some(Drift::Missing));
    assert_eq!(drift_findings(root)[0].path, CI);
    assert!(render_ci(root, &config).unwrap());
    assert_eq!(check_ci(root, &config).unwrap(), None);
    assert_eq!(
        fs::read_to_string(tasks).unwrap(),
        "# Authored product tasks\n"
    );
}

#[test]
fn prepared_application_ci_renders_each_fixed_report_policy_byte_for_byte() {
    for (reports, body_sha256) in [
        (
            "browser-integration-e2e",
            "07bbfdd77b489404701440bcad2180387f4ea6eabb9e447cbc3236ee53ca5291",
        ),
        (
            "security-integration",
            "4d76f965042f3da3a8aaa17485b728fd7dba26bf743f5162029b30a2d84c3634",
        ),
    ] {
        let declaration =
            format!("{RUST_CONFIG}{PREPARED_APPLICATION}qualification_reports = '{reports}'\n");
        let config = Config::parse(&declaration).unwrap();
        let delivered = Config::parse(&format!("delivery = 'komizo'\n{declaration}")).unwrap();
        let expected = Workflow::Ci.template(&config).unwrap();
        assert_eq!(Workflow::Ci.template(&delivered).unwrap(), expected);
        let body = expected
            .strip_prefix("# Generated by Akros. Run akros workflow render to update this file.\n")
            .unwrap();
        assert_eq!(akros_config::sha256::digest(body.as_bytes()), body_sha256);
    }
}

#[test]
fn prepared_application_ci_rejects_missing_or_free_form_options() {
    for options in [
        "",
        "qualification_reports = 'arbitrary'\n",
        "qualification_reports = ['.artifacts/integration/']\n",
        "qualification_reports = 'security-integration'\nrunner = 'ubuntu-24.04'\n",
        "qualification_reports = 'security-integration'\ncommand = 'echo fixture'\n",
    ] {
        let error =
            Config::parse(&format!("{RUST_CONFIG}{PREPARED_APPLICATION}{options}")).unwrap_err();
        assert!(error.to_string().contains("workflows.ci"));
    }
    let error = Config::parse(&format!(
        "version = 1\nstack = 'godot-game'\n{PREPARED_APPLICATION}qualification_reports = 'security-integration'\n"
    ))
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("requires configuration version 2")
    );
}

#[test]
fn prepared_application_ci_updates_and_reports_drift_at_the_ci_path() {
    let base = format!("delivery = 'komizo'\n{RUST_CONFIG}");
    let signal = "[workflows]\npreview_signal = 'ubuntu-24.04'\n";
    let original = format!("{base}{signal}");
    let app = fixture(&original);
    let root = app.path();
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join(PIN_PATH), OLD_PIN).unwrap();
    let signal_path = Workflow::PreviewSignal.path();
    let config = Config::load(root).unwrap();
    assert_eq!(render(root, &config).unwrap(), [signal_path]);
    let signal_bytes = fs::read(root.join(signal_path)).unwrap();
    let ci = root.join(CI);
    let authored = "name: Existing CI\n";
    fs::write(&ci, authored).unwrap();
    assert!(render(root, &config).unwrap().is_empty());
    assert!(drift_findings(root).is_empty());
    assert_eq!(fs::read_to_string(&ci).unwrap(), authored);

    let declarations = format!(
        "{signal}{PREPARED_APPLICATION}qualification_reports = 'browser-integration-e2e'\n"
    );
    let target = Pin::from_release(&"2".repeat(40), ReleaseTag::parse("v1.1.0").unwrap()).unwrap();
    let target_render = |staged: &Path| {
        let config = Config::parse(&fs::read_to_string(staged.join("akros.toml"))?)?;
        assert_eq!(render(staged, &config)?, [CI, signal_path]);
        Ok(())
    };
    let expected = ["akros.toml", PIN_PATH, ".gitattributes", CI];
    assert_eq!(
        update(root, &target, Some(&declarations), false, target_render).unwrap(),
        expected
    );
    assert_eq!(fs::read_to_string(&ci).unwrap(), authored);
    assert_eq!(
        update(root, &target, Some(&declarations), true, target_render).unwrap(),
        expected
    );
    assert!(
        update(root, &target, None, true, target_render)
            .unwrap()
            .is_empty()
    );

    let config = Config::load(root).unwrap();
    assert!(render(root, &config).unwrap().is_empty());
    assert!(drift_findings(root).is_empty());
    fs::write(&ci, authored).unwrap();
    assert_eq!(check_ci(root, &config).unwrap(), Some(Drift::Edited));
    assert_eq!(drift_findings(root)[0].path, CI);
    fs::remove_file(&ci).unwrap();
    assert_eq!(check_ci(root, &config).unwrap(), Some(Drift::Missing));
    assert_eq!(drift_findings(root)[0].path, CI);
    assert_eq!(render(root, &config).unwrap(), [CI]);
    assert_eq!(fs::read(root.join(signal_path)).unwrap(), signal_bytes);
}

#[test]
fn merge_and_release_are_independent_and_report_drift_at_their_own_paths() {
    for (declaration, workflow, other) in [
        (
            "[workflows]\nmerge = 'ci'\n",
            Workflow::Merge,
            Workflow::Release,
        ),
        (RELEASE, Workflow::Release, Workflow::Merge),
    ] {
        let app = fixture(&format!("{CONFIG}{declaration}"));
        let root = app.path();
        let config = Config::load(root).unwrap();
        assert_eq!(workflow.check(root, &config).unwrap(), Some(Drift::Missing));
        assert_eq!(other.check(root, &config).unwrap(), None);
        let findings = drift_findings(root);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].path, workflow.path());

        fs::create_dir_all(root.join(".github/workflows")).unwrap();
        fs::write(root.join(other.path()), "name: existing\n").unwrap();
        assert_eq!(render(root, &config).unwrap(), [workflow.path()]);
        let generated = fs::read(root.join(workflow.path())).unwrap();
        if workflow == Workflow::Release {
            assert_eq!(generated, EXPECTED_RELEASE);
        } else {
            let template = include_str!("../../../templates/rust-cli/.github/workflows/merge.yml");
            let (_, content) = std::str::from_utf8(&generated)
                .unwrap()
                .split_once('\n')
                .unwrap();
            assert_eq!(content, template.replace("\r\n", "\n"));
        }
        assert!(render(root, &config).unwrap().is_empty());
        assert!(drift_findings(root).is_empty());
        assert!(!root.join(CI).exists());
        assert_eq!(
            fs::read_to_string(root.join(other.path())).unwrap(),
            "name: existing\n"
        );

        fs::write(root.join(workflow.path()), "name: edited\n").unwrap();
        assert_eq!(workflow.check(root, &config).unwrap(), Some(Drift::Edited));
        let findings = drift_findings(root);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].path, workflow.path());
    }
}

#[test]
fn merge_profiles_preserve_the_shared_job_and_render_fixed_listener_options() {
    let path = ".github/workflows/merge.yml";
    let config = Config::parse(&format!("{CONFIG}[workflows]\nmerge = 'ci'\n")).unwrap();
    let standard = Workflow::Merge.template(&config).unwrap();
    let standard = parse_yaml(path, &standard).unwrap();
    let legacy_guard = "github.event_name != 'workflow_run' || contains(fromJSON('[\"pull_request\",\"push\",\"workflow_dispatch\"]'), github.event.workflow_run.event)";

    for (profile, delivery, workflows, runner, condition) in [
        (
            "ci-legacy",
            "",
            json!(["ci"]),
            "ubuntu-24.04",
            json!(legacy_guard),
        ),
        (
            "ci-deploy-blacksmith",
            "delivery = 'komizo'\n",
            json!(["ci", "Deploy"]),
            "blacksmith-2vcpu-ubuntu-2404",
            standard["jobs"]["merge"]["if"].clone(),
        ),
    ] {
        let config = format!(
            "version = 2\n{delivery}[[recipes]]\nname = 'godot-app'\npath = '.'\n\
             [workflows]\nmerge = '{profile}'\n"
        );
        let app = fixture(&config);
        let root = app.path();
        fs::write(root.join("project.godot"), "config_version=5\n").unwrap();
        let config = Config::load(root).unwrap();
        assert_eq!(render(root, &config).unwrap(), [path]);
        let rendered = fs::read_to_string(root.join(path)).unwrap();
        assert!(!rendered.contains('\r'));
        let output = parse_yaml(path, &rendered).unwrap();
        let mut expected = standard.clone();
        expected["on"]["workflow_run"]["workflows"] = workflows;
        expected["jobs"]["merge"]["runs-on"] = json!(runner);
        expected["jobs"]["merge"]["if"] = condition;
        assert_eq!(output, expected, "{profile}");
        assert_eq!(Workflow::Merge.check(root, &config).unwrap(), None);
        assert_eq!(
            akros_check::check(root)
                .unwrap()
                .iter()
                .any(|finding| finding.path == path && finding.rule == Rule::MergeSkipped),
            profile == "ci-legacy",
        );

        fs::write(root.join(path), rendered.replace('\n', "\r\n")).unwrap();
        assert_eq!(
            Workflow::Merge.check(root, &config).unwrap(),
            Some(Drift::Edited)
        );
        assert_eq!(drift_findings(root)[0].path, path);
    }
}

#[test]
fn merge_profiles_require_version_two_and_the_declared_delivery() {
    for (config, expected) in [
        (
            format!("{CONFIG}[workflows]\nmerge = 'ci-deploy-blacksmith'\n"),
            "requires delivery",
        ),
        (
            "version = 1\nstack = 'rust-cli'\n[workflows]\nmerge = 'ci-legacy'\n".into(),
            "requires configuration version 2",
        ),
        (
            format!("{CONFIG}[workflows]\nmerge = {{ runner = 'ubuntu-24.04' }}\n"),
            "merge",
        ),
    ] {
        let error = Config::parse(&config).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn release_options_preserve_planning_and_companion_assets() {
    let config = Config::parse(&format!(
        "{CONFIG}{RELEASE}tag_prefix = 'gd-v'\ninitial = 'bump'\nvalidation_timeout = 30\npublish_timeout = 20\nresume = true\nevidence_assets = ['evidence.txt']\n"
    )).unwrap();
    let template = Workflow::Release.template(&config).unwrap();
    assert!(template.contains("--tag-prefix 'gd-v' --baseline 0.0.0 --bump \"$BUMP\" --version-file addon/plugin.cfg --resume true"));
    assert!(template.contains("    timeout-minutes: 30\n"));
    assert!(template.contains("    timeout-minutes: 20\n    environment: 'release'"));
    assert!(
        template.contains(
            "            dist/evidence.txt\n            dist/@example_fixture.zip.sha256"
        )
    );
    assert_eq!(
        template
            .matches("--addon-checksum true --evidence-assets 'evidence.txt'")
            .count(),
        2
    );
    assert_eq!(template.matches("fetch-depth: 0").count(), 2);

    let config = Config::parse(&format!(
        "{CONFIG}{RELEASE}mode = 'plugin'\nchecksum = false\n"
    ))
    .unwrap();
    let template = Workflow::Release.template(&config).unwrap();
    assert!(template.contains("--mode plugin --version-file addon/plugin.cfg"));
    for unexpected in ["inputs.bump", "--addon-checksum", "zip.sha256", "--resume"] {
        assert!(!template.contains(unexpected), "{unexpected}");
    }
}

#[test]
fn native_cli_release_renders_only_release_and_preserves_archive_proof() {
    let app = fixture(&format!("{RUST_CONFIG}{NATIVE_RELEASE}"));
    let root = app.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = 'example-cli'\nversion = '0.0.0'\n",
    )
    .unwrap();
    let config = Config::load(root).unwrap();
    let release = Workflow::Release.path();
    assert_eq!(render(root, &config).unwrap(), [release]);
    assert!(render(root, &config).unwrap().is_empty());
    assert!(drift_findings(root).is_empty());
    assert!(!root.join(CI).exists());

    let workflow = akros_config::read_yaml(root, release).unwrap();
    assert_eq!(
        workflow["on"]["workflow_dispatch"]["inputs"]["bump"]["options"],
        serde_json::json!(["patch", "minor", "major"])
    );
    let jobs = &workflow["jobs"];
    assert_eq!(jobs.as_object().unwrap().len(), 4);
    assert_eq!(jobs["identity"]["if"], "github.ref == 'refs/heads/main'");
    let plan = jobs["identity"]["steps"][2]["run"].as_str().unwrap();
    assert!(plan.contains(
        "--tag-prefix 'cli-v' --first \"$FIRST_VERSION\" --bump \"$BUMP\" --baseline 1.2.3"
    ));

    let native = &jobs["native"];
    let matrix = native["strategy"]["matrix"]["include"].as_array().unwrap();
    let targets = [
        ("x86_64-unknown-linux-musl", "ubuntu-24.04", "tar.gz"),
        ("aarch64-unknown-linux-musl", "ubuntu-24.04-arm", "tar.gz"),
        ("x86_64-apple-darwin", "macos-15-intel", "tar.gz"),
        ("aarch64-apple-darwin", "macos-26", "tar.gz"),
        ("x86_64-pc-windows-msvc", "windows-2025", "zip"),
        ("aarch64-pc-windows-msvc", "windows-11-arm", "zip"),
    ];
    assert_eq!(matrix.len(), targets.len());
    for (entry, (target, runner, extension)) in matrix.iter().zip(targets) {
        assert_eq!(entry["target"], target);
        assert_eq!(entry["runner"], runner);
        assert_eq!(entry["extension"], extension);
        assert_eq!(entry["timeout_minutes"], 25);
    }
    assert_eq!(native["steps"][1]["with"]["cache"], "cargo");

    let accept = &jobs["accept"];
    let publish = &jobs["publish"];
    assert_eq!(accept["timeout-minutes"], 5);
    assert_eq!(accept["permissions"]["id-token"], "write");
    assert_eq!(accept["steps"][3]["with"]["subject-path"], "release-dist/*");
    let manifest = accept["steps"][2]["run"].as_str().unwrap();
    let names = manifest
        .lines()
        .find_map(|line| line.strip_prefix("expected=("))
        .unwrap()
        .trim_end_matches(')')
        .split_ascii_whitespace()
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "example-cli_Darwin_arm64.tar.gz",
            "example-cli_Darwin_x86_64.tar.gz",
            "example-cli_Linux_arm64.tar.gz",
            "example-cli_Linux_x86_64.tar.gz",
            "example-cli_Windows_arm64.zip",
            "example-cli_Windows_x86_64.zip",
        ]
    );
    assert!(manifest.contains("sha256sum -- \"${expected[@]}\" > checksums.txt"));
    assert_eq!(publish["needs"], serde_json::json!(["identity", "accept"]));
    assert_eq!(publish["steps"][2]["with"]["name"], "accepted-release");
    assert!(publish["permissions"].get("id-token").is_none());

    fs::write(root.join(release), "name: edited\n").unwrap();
    assert_eq!(
        Workflow::Release.check(root, &config).unwrap(),
        Some(Drift::Edited)
    );
    let findings = drift_findings(root);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].path, release);
}

#[test]
fn native_cli_release_declaration_requires_safe_inputs_and_a_root_rust_recipe() {
    for (source, field) in [
        (
            format!(
                "{RUST_CONFIG}{}",
                NATIVE_RELEASE.replace("example-cli", "bad; binary")
            ),
            "workflows.release.binary",
        ),
        (
            format!(
                "{RUST_CONFIG}{}",
                NATIVE_RELEASE.replace("example-cli", "../other")
            ),
            "workflows.release.binary",
        ),
        (
            format!(
                "{RUST_CONFIG}{}",
                NATIVE_RELEASE.replace("1.2.3", "1.2.3-alpha")
            ),
            "workflows.release.baseline",
        ),
        (
            format!(
                "{RUST_CONFIG}{}",
                NATIVE_RELEASE.replace("1.2.3", "18446744073709551616.0.0")
            ),
            "workflows.release.baseline",
        ),
        (
            format!(
                "{}{NATIVE_RELEASE}",
                RUST_CONFIG.replace("path = '.'", "path = 'cli'")
            ),
            "workflows.release",
        ),
        (format!("{CONFIG}{NATIVE_RELEASE}"), "workflows.release"),
        (
            format!("{RUST_CONFIG}{NATIVE_RELEASE}environment = 'release'\n"),
            "unknown field",
        ),
    ] {
        let error = Config::parse(&source).unwrap_err();
        assert!(error.to_string().contains(field), "{error}");
    }
}

#[test]
fn release_declarations_refuse_unsafe_or_unsupported_values() {
    for (config, field) in [
        (
            format!(
                "{CONFIG}{}",
                RELEASE.replace("@example_fixture", "@example_bad;name")
            ),
            "addon",
        ),
        (
            format!("{CONFIG}{}", RELEASE.replace("'release'", "\"release'\"")),
            "environment",
        ),
        (
            format!("{CONFIG}{RELEASE}tag_prefix = '../v'\n"),
            "tag_prefix",
        ),
        (
            format!("{CONFIG}{RELEASE}evidence_assets = ['../../asset.txt']\n"),
            "evidence_assets",
        ),
        (
            format!("{CONFIG}{RELEASE}evidence_assets = ['checksums.txt']\n"),
            "evidence_assets",
        ),
        (
            format!("{CONFIG}{RELEASE}evidence_assets = ['evidence.txt', 'evidence.txt']\n"),
            "evidence_assets",
        ),
        (
            format!("{CONFIG}{RELEASE}publish_timeout = 0\n"),
            "publish_timeout",
        ),
        (
            format!("{CONFIG}{RELEASE}validation_timeout = 181\n"),
            "validation_timeout",
        ),
        (
            format!("{CONFIG}{RELEASE}path = '../release.yml'\n"),
            "path",
        ),
        (
            format!(
                "{}{RELEASE}",
                CONFIG.replace("path = 'addon'", "path = 'other'")
            ),
            "workflows.release",
        ),
    ] {
        let error = Config::parse(&config).unwrap_err().to_string();
        assert!(error.contains(field), "{error}");
    }
}

#[cfg(unix)]
#[test]
fn a_nonregular_release_path_stops_render_before_any_declared_file_changes() {
    use std::os::unix::fs::symlink;

    let app = fixture(&format!("{CONFIG}[workflows]\nmerge = 'ci'\n{RELEASE}"));
    let root = app.path();
    let config = Config::load(root).unwrap();
    fs::create_dir_all(root.join(".github/workflows")).unwrap();
    fs::write(root.join(Workflow::Merge.path()), "name: existing\n").unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    symlink(outside.path(), root.join(Workflow::Release.path())).unwrap();
    assert!(render(root, &config).is_err());
    assert!(Workflow::Release.check(root, &config).is_err());
    assert_eq!(
        fs::read_to_string(root.join(Workflow::Merge.path())).unwrap(),
        "name: existing\n"
    );
    assert_eq!(fs::read(outside.path()).unwrap(), b"");
    let findings = drift_findings(root);
    assert!(
        findings
            .iter()
            .any(|finding| finding.path == Workflow::Release.path())
    );
}

#[test]
fn render_and_check_refuse_nonregular_and_oversized_output() {
    let app = fixture(&format!("{CONFIG}{DECLARATION}"));
    let root = app.path();
    let declaration = Config::load(root).unwrap();
    let ci = root.join(CI);
    fs::create_dir_all(&ci).unwrap();
    assert!(render_ci(root, &declaration).is_err());
    assert!(check_ci(root, &declaration).is_err());
    assert_eq!(drift_findings(root).len(), 1);
    assert!(ci.is_dir());

    fs::remove_dir(&ci).unwrap();
    let length = 1024 * 1024 + 1;
    fs::File::create(&ci).unwrap().set_len(length).unwrap();
    assert!(render_ci(root, &declaration).is_err());
    assert!(check_ci(root, &declaration).is_err());
    assert_eq!(drift_findings(root).len(), 1);
    assert_eq!(fs::metadata(&ci).unwrap().len(), length);
}

#[cfg(unix)]
#[test]
fn render_and_check_refuse_symlinks_in_the_workflow_path() {
    use std::os::unix::fs::symlink;

    let outside = tempfile::tempdir().unwrap();
    fs::create_dir(outside.path().join("workflows")).unwrap();
    let external_ci = outside.path().join("workflows/ci.yml");
    fs::write(&external_ci, EXPECTED).unwrap();

    for relative in [".github", ".github/workflows", CI] {
        let app = fixture(&format!("{CONFIG}{DECLARATION}"));
        let root = app.path();
        let declaration = Config::load(root).unwrap();
        let linked = root.join(relative);
        fs::create_dir_all(linked.parent().unwrap()).unwrap();
        let external = outside.path().join(
            relative
                .strip_prefix(".github")
                .unwrap()
                .trim_start_matches('/'),
        );
        symlink(external, &linked).unwrap();
        assert!(render_ci(root, &declaration).is_err());
        assert!(check_ci(root, &declaration).is_err());
        assert_eq!(drift_findings(root).len(), 1);
        assert!(linked.symlink_metadata().unwrap().is_symlink());
        assert_eq!(fs::read(&external_ci).unwrap(), EXPECTED);
    }
}

#[cfg(unix)]
#[test]
fn launcher_uses_the_same_cached_pin_for_render_template_and_checks() {
    use akros_config::sha256;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    const PIN: &str = "8ef0b12c908fccb6e1d913d20e45766d8573ce42";
    const PINNED_CI: &[u8] = b"# Fixture from the pinned Akros release\nname: ci\n";
    const PINNED_MERGE: &[u8] = b"# Fixture from the pinned Akros release\nname: merge\n";
    const PINNED_RELEASE: &[u8] = b"# Fixture from the pinned Akros release\nname: release\n";
    let app = fixture(&format!("{CONFIG}{DECLARATION}merge = 'ci'\n{RELEASE}"));
    let root = app.path();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(
        root.join(".akros/action.yml"),
        format!(
            "runs:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@{PIN}  # v0.1.0\n"
        ),
    )
    .unwrap();
    for (name, contents) in [
        ("ci", PINNED_CI),
        ("merge", PINNED_MERGE),
        ("release", PINNED_RELEASE),
    ] {
        fs::write(root.join(format!("pinned-{name}.yml")), contents).unwrap();
    }
    let cache = root.join("cache");
    let entry = cache.join("bin").join(PIN);
    for directory in [&cache, &cache.join("bin"), &entry] {
        fs::create_dir(directory).unwrap();
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let pinned_binary = r#"#!/bin/sh
set -eu
test "$AKROS_DELEGATED" = 1
cd "$AKROS_APP_ROOT"
case "$1 $2" in
    'workflow render')
        mkdir -p .github/workflows
        for name in ci merge release; do
            cp "pinned-$name.yml" ".github/workflows/$name.yml"
        done
        ;;
    'template .github/workflows/ci.yml'|'template .github/workflows/merge.yml'|'template .github/workflows/release.yml')
        cat "pinned-${2##*/}"
        ;;
    'workflow check'|'check --format')
        for name in ci merge release; do
            cmp "pinned-$name.yml" ".github/workflows/$name.yml" >/dev/null
        done
        ;;
    *) exit 99 ;;
esac
"#;
    let binary = entry.join("akros");
    fs::write(&binary, pinned_binary).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        entry.join("verified.json"),
        serde_json::to_vec(&json!({
            "sha": PIN,
            "tag": "v0.1.0",
            "asset_sha256": "b".repeat(64),
            "binary_sha256": sha256::digest(pinned_binary.as_bytes()),
            "verified_at": 1,
        }))
        .unwrap(),
    )
    .unwrap();
    let run = |arguments: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_akros"))
            .args(arguments)
            .current_dir(root.join("addon"))
            .env("AKROS_CACHE", &cache)
            .env_remove("AKROS_DEV")
            .env_remove("AKROS_DELEGATED")
            .env_remove("AKROS_ALLOW_DOWNLOAD")
            .output()
            .unwrap()
    };
    let result = run(&["workflow", "render"]);
    assert!(result.status.success(), "{:?}", result.stderr);
    for (workflow, contents) in
        Workflow::ALL
            .into_iter()
            .zip([PINNED_CI, PINNED_MERGE, PINNED_RELEASE])
    {
        let path = workflow.path();
        assert_eq!(fs::read(root.join(path)).unwrap(), contents);
        let template = run(&["template", path]);
        assert!(template.status.success(), "{:?}", template.stderr);
        assert_eq!(template.stdout, contents);
    }
    for arguments in [&["workflow", "check"][..], &["check", "--format", "json"]] {
        assert!(run(arguments).status.success());
    }
    fs::write(root.join(Workflow::Release.path()), EXPECTED_RELEASE).unwrap();
    for arguments in [&["workflow", "check"][..], &["check", "--format", "json"]] {
        assert_eq!(run(arguments).status.code(), Some(1));
    }
}
