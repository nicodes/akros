use std::fs;
use std::process::Command;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn r_setup_delegate_refuses_download_outside_setup() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join("akros.toml"), "version = 1\nstack = 'rust-cli'\n").unwrap();
    fs::write(root.join(".akros/action.yml"), format!("runs:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@{COMMIT}  # v0.0.1\n")).unwrap();

    let cache = root.join("cache");
    let command = |argument| {
        Command::new(env!("CARGO_BIN_EXE_akros"))
            .arg(argument)
            .current_dir(root)
            .env("AKROS_CACHE", &cache)
            .env_remove("AKROS_ALLOW_DOWNLOAD")
            .env_remove("AKROS_DELEGATED")
            .output()
            .unwrap()
    };
    let output = command("check");
    assert_eq!(output.status.code(), Some(69));
    assert!(String::from_utf8_lossy(&output.stderr).contains("mise run setup"));
    assert!(!cache.exists());
    assert!(command("--self-version").status.success());
    assert!(String::from_utf8_lossy(&command("--which").stdout).contains(COMMIT));
    assert!(!cache.exists());
}

#[test]
fn delegation_rejects_an_existing_loop_and_distinguishes_download_failure() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join("akros.toml"), "version = 1\nstack = 'rust-cli'\n").unwrap();
    fs::write(
        root.join(".akros/action.yml"),
        format!("runs:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@{COMMIT}  # v0.0.1\n"),
    ).unwrap();

    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_akros"));
        command
            .current_dir(root)
            .env("AKROS_CACHE", root.join("cache"))
            .env("PATH", "")
            .env_remove("AKROS_DEV")
            .env_remove("AKROS_DELEGATED");
        command
    };
    let looped = command()
        .env("AKROS_DELEGATED", "1")
        .arg("check")
        .output()
        .unwrap();
    assert_eq!(looped.status.code(), Some(78));
    assert!(String::from_utf8_lossy(&looped.stderr).contains("does not match"));

    let unavailable = command().arg("--fetch").output().unwrap();
    assert_eq!(unavailable.status.code(), Some(69));
}

#[cfg(unix)]
#[test]
fn delegation_preserves_arguments_and_exit_status_for_a_cached_binary() {
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;

    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join("akros.toml"), "version = 1\nstack = 'rust-cli'\n").unwrap();
    fs::write(root.join(".akros/action.yml"), format!("runs:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@{COMMIT}  # v0.0.1\n")).unwrap();

    let cache = root.join("cache");
    let entry = cache.join("bin").join(COMMIT);
    for path in [&cache, &cache.join("bin"), &entry] {
        fs::create_dir(path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let fixture = b"#!/bin/sh\n[ \"$AKROS_DELEGATED\" = 1 ] && [ \"$1\" = check ] && [ \"$2\" = '--format=github' ] || exit 99\nexit 42\n";
    let binary = entry.join("akros");
    fs::write(&binary, fixture).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        entry.join("verified.json"),
        serde_json::to_vec(&json!({
            "sha": COMMIT,
            "tag": "v0.0.1",
            "asset_sha256": "a".repeat(64),
            "binary_sha256": format!("{:x}", Sha256::digest(fixture)),
            "verified_at": 1,
        }))
        .unwrap(),
    )
    .unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_akros"))
        .args(["check", "--format=github"])
        .current_dir(root)
        .env("AKROS_CACHE", cache)
        .env_remove("AKROS_DEV")
        .env_remove("AKROS_DELEGATED")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(42));
}

#[test]
fn agent_commands_report_missing_configuration_as_json() {
    let app = tempfile::tempdir().unwrap();
    for args in [
        &["check", "--format", "json"][..],
        &["stack", "plan", "--format", "json"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_akros"))
            .args(args)
            .current_dir(app.path())
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        let value: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["ok"], false);
        assert!(value["error"].as_str().unwrap().contains("akros.toml"));
    }
}

#[test]
fn inspect_reads_a_cold_checkout_without_using_the_pinned_binary() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(
        root.join("akros.toml"),
        "version = 1\nstack = 'godot-game'\ninvalid = true\n",
    )
    .unwrap();
    fs::write(root.join(".akros/action.yml"), format!(
        "runs:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@{COMMIT}  # v0.0.1\n"
    )).unwrap();
    fs::write(
        root.join("mise.toml"),
        "[tasks.dev]\nrun = 'echo BODY_NOT_FOR_INSPECTION'\n",
    )
    .unwrap();
    let cache = root.join("cache");

    let output = Command::new(env!("CARGO_BIN_EXE_akros"))
        .args(["inspect", "--format", "json"])
        .current_dir(root)
        .env("AKROS_CACHE", &cache)
        .env("AKROS_DELEGATED", "1")
        .env("AKROS_ALLOW_DOWNLOAD", "1")
        .env("PATH", "")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(!cache.exists());
    assert!(output.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("BODY_NOT_FOR_INSPECTION"));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["version"], 1);
    assert_eq!(report["ok"], false);
    assert_eq!(report["action_pin"]["commit"], COMMIT);
    assert_eq!(
        report["commands"]["dev"],
        serde_json::json!(["mise", "run", "dev"])
    );
    assert!(
        report["error"]["message"]
            .as_str()
            .unwrap()
            .contains("invalid"),
        "{report}"
    );
}

#[test]
fn check_and_plan_keep_json_on_a_missing_cached_binary() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join("akros.toml"), "version = 1\nstack = 'rust-cli'\n").unwrap();
    fs::write(root.join(".akros/action.yml"), format!(
        "runs:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@{COMMIT}  # v0.0.1\n"
    )).unwrap();
    for args in [
        &["check", "--format=json"][..],
        &["stack", "plan", "--format", "json"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_akros"))
            .args(args)
            .current_dir(root)
            .env("AKROS_CACHE", root.join("cache"))
            .env_remove("AKROS_ALLOW_DOWNLOAD")
            .env_remove("AKROS_DELEGATED")
            .env_remove("AKROS_DEV")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(69));
        assert!(output.stderr.is_empty());
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["version"], 1);
        assert_eq!(report["ok"], false);
        assert!(report["error"].as_str().unwrap().contains("mise run setup"));
    }
}

#[test]
fn top_level_help_is_discoverable_with_a_malformed_action_pin() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join("akros.toml"), "version = 1\nstack = 'rust-cli'\n").unwrap();
    fs::write(root.join(".akros/action.yml"), "invalid pin\n").unwrap();
    for args in [&[][..], &["-h"], &["--help"], &["help"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_akros"))
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("inspect"));
    }
    let version = Command::new(env!("CARGO_BIN_EXE_akros"))
        .arg("--version")
        .current_dir(root)
        .output()
        .unwrap();
    assert_eq!(version.status.code(), Some(78));
}

#[cfg(unix)]
#[test]
fn inspect_restricts_git_inventory_and_keeps_git_stderr_private() {
    use std::os::unix::fs::PermissionsExt;

    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    fs::write(root.join("akros.toml"), "version = 1\nstack = 'rust-cli'\n").unwrap();
    let git = root.join("git");
    fs::write(
        &git,
        r#"#!/bin/sh
if [ "$1" = -c ] && [ "$2" = core.fsmonitor=false ] && [ "$3" = ls-files ] &&
   [ "$GIT_NO_LAZY_FETCH" = 1 ] && [ "$GIT_OPTIONAL_LOCKS" = 0 ]; then
  : > git-was-restricted
fi
echo INVENTORY_STDERR_MUST_STAY_PRIVATE >&2
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o700)).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_akros"))
        .args(["inspect", "--format", "json"])
        .current_dir(root)
        .env("PATH", root)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(root.join("git-was-restricted").exists());
    assert!(output.stderr.is_empty());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["error"]["message"],
        "cannot inventory the repository with git ls-files"
    );
}
