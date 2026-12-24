use akros_config::{Config, Rule, proof::CI};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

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

fn workflow(root: &Path, action: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_akros"))
        .args(["workflow", action])
        .current_dir(root)
        .output()
        .unwrap()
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
    let ci = root.join(CI);
    assert_eq!(workflow(root, "check").status.code(), Some(1));
    assert!(!root.join(".github").exists());
    let missing = drift_findings(root);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].path, CI);
    assert_eq!(missing[0].json()["severity"], "error");
    assert!(missing[0].message.contains("missing"));

    let output = workflow(&root.join("addon"), "render");
    assert!(output.status.success(), "{:?}", output.stderr);
    assert_eq!(output.stdout, format!("{CI}\n").as_bytes());
    assert_eq!(fs::read(&ci).unwrap(), EXPECTED);
    assert!(workflow(root, "check").status.success());
    assert!(drift_findings(root).is_empty());

    let release = root.join(".github/workflows/release.yml");
    fs::write(&release, "name: Release\n").unwrap();
    let mise = root.join("mise.toml");
    fs::write(&mise, "# Authored tasks\n").unwrap();
    let mut edited = EXPECTED.to_vec();
    edited.extend_from_slice(b"# Local edit\n");
    fs::write(&ci, &edited).unwrap();
    assert_eq!(workflow(root, "check").status.code(), Some(1));
    let findings = drift_findings(root);
    assert_eq!(findings.len(), 1);
    assert!(findings[0].message.contains("differs"));
    assert_eq!(fs::read(&ci).unwrap(), edited);

    assert!(workflow(root, "render").status.success());
    assert_eq!(fs::read(&ci).unwrap(), EXPECTED);
    let again = workflow(root, "render");
    assert!(again.status.success());
    assert!(again.stdout.is_empty());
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
        assert!(workflow(root, "check").status.success());
        assert!(drift_findings(root).is_empty());
        assert_eq!(workflow(root, "render").status.code(), Some(1));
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
fn render_and_check_refuse_nonregular_and_oversized_output() {
    let app = fixture(&format!("{CONFIG}{DECLARATION}"));
    let root = app.path();
    let ci = root.join(CI);
    fs::create_dir_all(&ci).unwrap();
    assert_eq!(workflow(root, "render").status.code(), Some(1));
    assert_eq!(workflow(root, "check").status.code(), Some(1));
    assert_eq!(drift_findings(root).len(), 1);
    assert!(ci.is_dir());

    fs::remove_dir(&ci).unwrap();
    let length = 1024 * 1024 + 1;
    fs::File::create(&ci).unwrap().set_len(length).unwrap();
    assert_eq!(workflow(root, "render").status.code(), Some(1));
    assert_eq!(workflow(root, "check").status.code(), Some(1));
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
        let linked = root.join(relative);
        fs::create_dir_all(linked.parent().unwrap()).unwrap();
        let external = outside.path().join(
            relative
                .strip_prefix(".github")
                .unwrap()
                .trim_start_matches('/'),
        );
        symlink(external, &linked).unwrap();
        let rendered = workflow(root, "render");
        assert_eq!(rendered.status.code(), Some(1));
        assert_eq!(workflow(root, "check").status.code(), Some(1));
        assert_eq!(drift_findings(root).len(), 1);
        assert!(linked.symlink_metadata().unwrap().is_symlink());
        assert_eq!(fs::read(&external_ci).unwrap(), EXPECTED);
    }
}
