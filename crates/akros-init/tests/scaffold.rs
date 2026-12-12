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
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    let written = akros_init::initialize(root, Stack::RustCli, None, &pin(), false).unwrap();
    assert_eq!(written.len(), 8);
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
fn validation_and_publication_have_separate_cache_access() {
    let ci: serde_json::Value = serde_saphyr::from_str(include_str!(
        "../../../templates/rust-cli/.github/workflows/ci.yml"
    ))
    .unwrap();
    let release: serde_json::Value = serde_saphyr::from_str(include_str!(
        "../../../templates/rust-cli/.github/workflows/release.yml"
    ))
    .unwrap();
    assert_eq!(ci["cache-mode"], "read");
    assert_eq!(release["cache-mode"], "none");

    let composite: serde_json::Value =
        serde_saphyr::from_str(include_str!("../../../actions/app/action.yml")).unwrap();
    let cache_steps: Vec<_> = composite["runs"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|step| {
            step["uses"]
                .as_str()
                .is_some_and(|action| action.starts_with("actions/cache"))
        })
        .collect();
    let [save, restore] = cache_steps.as_slice() else {
        panic!("expected separate cache save and restore steps");
    };
    assert_eq!(save["uses"], "actions/cache@v6");
    assert_eq!(restore["uses"], "actions/cache/restore@v6");
    let save_condition = save["if"].as_str().unwrap();
    assert!(save_condition.contains("github.event_name == 'push'"));
    assert!(save_condition.contains("github.ref == 'refs/heads/main'"));
    assert!(save_condition.contains("/.github/workflows/ci.yml@refs/heads/main"));
    assert!(!save_condition.contains("||"));
    let restore_condition = restore["if"].as_str().unwrap();
    assert!(restore_condition.contains("github.event_name"));
    assert!(restore_condition.contains("/.github/workflows/ci.yml@"));
    assert!(!restore_condition.contains("||"));
    assert_eq!(restore["with"]["key"], save["with"]["key"]);
}

#[test]
fn rendered_scaffolds_cover_all_enrolled_stacks() {
    use akros_config::Delivery::Komizo;
    for (stack, delivery) in [
        (Stack::GodotGame, None),
        (Stack::GodotAddon, None),
        (Stack::ReactNative, None),
        (Stack::GithubActions, None),
        (Stack::GodotGame, Some(Komizo)),
        (Stack::ReactNative, Some(Komizo)),
    ] {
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
        fs::write(root.join("tests/smoke.txt"), "Example test fixture\n").unwrap();
        if stack == Stack::ReactNative {
            fs::create_dir(root.join("app")).unwrap();
            fs::write(root.join("app/package.json"), "{}\n").unwrap();
            fs::write(root.join("app/bun.lock"), "{}\n").unwrap();
        }
        akros_init::initialize(root, stack, delivery, &pin(), false).unwrap();
        assert_eq!(akros_config::Config::load(root).unwrap().delivery, delivery);
        for name in ["deploy.yml", "ops.yml"] {
            let path = format!(".github/workflows/{name}");
            assert_eq!(root.join(&path).exists(), delivery.is_some());
            assert_eq!(
                akros_init::template(stack, delivery, &path, &pin()).is_ok(),
                delivery.is_some()
            );
        }
        assert_eq!(
            akros_config::Config::load(root).unwrap().stack_version,
            Some(1)
        );
        let mise = akros_config::read_toml(root, "mise.toml").unwrap();
        let komizo = mise["tools"].get("github:nicodes/komizo");
        if delivery.is_some() {
            assert!(akros_init::initialize(root, stack, None, &pin(), true).is_err());
            let tool = komizo.unwrap();
            assert_eq!(tool["version"].as_str(), Some("v0.8.0"));
            assert_eq!(tool["matching"].as_str(), Some("komizo_"));
            let deploy = fs::read_to_string(root.join(".github/workflows/deploy.yml")).unwrap();
            assert!(deploy.contains("komizo packet build deploy/packet.toml"));
        } else {
            assert!(komizo.is_none());
        }
        let mut locks = String::new();
        for (name, spec) in mise["tools"].as_table().unwrap() {
            let version = spec
                .as_str()
                .or_else(|| spec.get("version").and_then(toml::Value::as_str))
                .unwrap();
            locks.push_str(&format!("[[tools.{name:?}]]\nversion = {version:?}\n"));
        }
        fs::write(root.join("mise.lock"), locks).unwrap();
        let findings = akros_check::check(root).unwrap();
        assert!(findings.is_empty(), "{}: {findings:#?}", stack.as_str());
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

    assert!(akros_init::initialize(root, Stack::RustCli, None, &pin(), false).is_err());
    assert!(!root.join("akros.toml").exists());
    assert_eq!(
        fs::read_to_string(&existing).unwrap(),
        "example: unchanged\n"
    );

    akros_init::initialize(root, Stack::RustCli, None, &pin(), true).unwrap();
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
