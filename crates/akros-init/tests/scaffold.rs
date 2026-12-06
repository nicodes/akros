use akros_config::{Pin, ReleaseTag, Stack};
use std::fs;
use std::process::Command;
use tempfile::tempdir;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn pin() -> Pin {
    Pin::from_release(SHA, ReleaseTag::parse("v0.0.1").unwrap()).unwrap()
}

#[test]
fn r_stack_rust_cli_scaffold_matches_the_checker() {
    let fixture = tempdir().unwrap();
    let root = fixture.path();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    fs::create_dir(root.join("tests")).unwrap();
    fs::write(root.join("tests/smoke.txt"), "Example app test\n").unwrap();
    let written = akros_init::initialize(root, Stack::RustCli, &pin(), false).unwrap();
    assert_eq!(written.len(), 7);
    fs::write(
        root.join("mise.lock"),
        r#"[[tools."github:nicodes/akros"]]
version = "0.0.1"
[[tools.gh]]
version = "2.83.0"
[[tools.rust]]
version = "1.94.0"
[[tools."aqua:rustsec/rustsec/cargo-audit"]]
version = "0.23.0"
"#,
    )
    .unwrap();
    let findings = akros_check::check(root).unwrap();
    assert!(findings.is_empty(), "{findings:#?}");
    assert_eq!(Pin::load(root).unwrap(), pin());
    let merge_workflow: serde_json::Value = serde_saphyr::from_str(
        &fs::read_to_string(root.join(".github/workflows/merge.yml")).unwrap(),
    )
    .unwrap();
    let merge_condition = merge_workflow["jobs"]["merge"]["if"].as_str().unwrap();
    assert!(merge_condition.contains("github.event.workflow_run.conclusion != 'skipped' &&"));
    let command = Command::new("actionlint")
        .current_dir(root)
        .env("MISE_TRUSTED_CONFIG_PATHS", root)
        .status();
    if std::env::var_os("CI").is_some() {
        assert!(command.unwrap().success());
    } else if let Ok(status) = command {
        assert!(status.success());
    }
}

#[test]
fn r_stack_rust_cli_init_preserves_existing_mise_and_refuses_collisions() {
    let fixture = tempdir().unwrap();
    let root = fixture.path();
    fs::write(
        root.join("mise.toml"),
        r#"# App-owned comment
[tools]
rust = "1.90.0"
[tasks.build]
description = "App-specific build"
run = "./build.sh"
[settings.task]
output = "prefix"
"#,
    )
    .unwrap();
    fs::create_dir(root.join(".github")).unwrap();
    let existing = root.join(".github/dependabot.yml");
    fs::write(&existing, "example: unchanged\n").unwrap();

    assert!(akros_init::initialize(root, Stack::RustCli, &pin(), false).is_err());
    assert!(!root.join("akros.toml").exists());
    assert_eq!(
        fs::read_to_string(&existing).unwrap(),
        "example: unchanged\n"
    );

    akros_init::initialize(root, Stack::RustCli, &pin(), true).unwrap();
    let mise = fs::read_to_string(root.join("mise.toml")).unwrap();
    for snippet in [
        "# App-owned comment",
        "rust = \"1.90.0\"",
        "./build.sh",
        "output = \"prefix\"",
        "run_auto_install = false",
        "0.0.1",
    ] {
        assert!(mise.contains(snippet), "missing {snippet} in {mise}");
    }
}
