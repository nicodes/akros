use akros_config::{Config, Rule, proof::CI};
use akros_init::workflow::{Drift, check_ci, render_ci};
use std::fs;
use std::path::Path;
use std::process::Command;

const CONFIG: &str = "version = 2\n[[recipes]]\nname = 'godot-addon'\npath = 'addon'\n";
const DECLARATION: &str = "[workflows]\nci = 'godot-addon'\n";
const EXPECTED: &[u8] = include_bytes!("fixtures/generated-workflow/ci.yml");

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

fn drift_findings(root: &Path) -> Vec<akros_check::Finding> {
    akros_check::check(root)
        .unwrap()
        .into_iter()
        .filter(|finding| finding.rule == Rule::WorkflowDrift)
        .collect()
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
    const PINNED_YAML: &[u8] = b"# Fixture from the pinned Akros release\nname: ci\n";
    let app = fixture(&format!("{CONFIG}{DECLARATION}"));
    let root = app.path();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(
        root.join(".akros/action.yml"),
        format!(
            "runs:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@{PIN}  # v0.1.0\n"
        ),
    )
    .unwrap();
    fs::write(root.join("pinned-ci.yml"), PINNED_YAML).unwrap();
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
        cp pinned-ci.yml .github/workflows/ci.yml
        ;;
    'template .github/workflows/ci.yml')
        cat pinned-ci.yml
        ;;
    'workflow check'|'check --format')
        cmp pinned-ci.yml .github/workflows/ci.yml >/dev/null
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
    let output = root.join(CI);
    assert_eq!(fs::read(&output).unwrap(), PINNED_YAML);
    let template = run(&["template", CI]);
    assert!(template.status.success(), "{:?}", template.stderr);
    assert_eq!(template.stdout, PINNED_YAML);
    for arguments in [&["workflow", "check"][..], &["check", "--format", "json"]] {
        assert!(run(arguments).status.success());
    }
    fs::write(&output, EXPECTED).unwrap();
    for arguments in [&["workflow", "check"][..], &["check", "--format", "json"]] {
        assert_eq!(run(arguments).status.code(), Some(1));
    }
}
