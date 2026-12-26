use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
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
    let command = |argument| launcher(root).arg(argument).output().unwrap();
    let output = command("check");
    assert_eq!(output.status.code(), Some(69));
    assert!(String::from_utf8_lossy(&output.stderr).contains("mise run setup"));
    assert!(!cache.exists());
    assert!(command("--self-version").status.success());
    let which = command("--which");
    assert!(which.status.success());
    assert_eq!(
        String::from_utf8_lossy(&which.stdout).trim_end(),
        format!(
            "v0.0.1 {}",
            cache
                .join("bin")
                .join(COMMIT)
                .join(if cfg!(windows) { "akros.exe" } else { "akros" })
                .display()
        )
    );
    let diagnostics = String::from_utf8_lossy(&which.stderr);
    assert!(diagnostics.contains("Installed launcher: akros "));
    assert!(diagnostics.contains(&format!("Repository pin: v0.0.1 ({COMMIT})")));
    assert!(diagnostics.contains("Repository pin local availability: unavailable"));
    assert!(diagnostics.contains("Evaluator for pinned commands: none"));
    assert_eq!(command("version").status.code(), Some(69));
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
    use akros_config::sha256;
    use serde_json::json;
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
    let fixture = b"#!/bin/sh\n[ \"$AKROS_DELEGATED\" = 1 ] || exit 99\nif [ \"$1\" = clean ]; then shift; rm -- \"$@\"; exit $?; fi\n[ \"$1\" = check ] && [ \"$2\" = '--format=github' ] || exit 99\nexit 42\n";
    let binary = entry.join("akros");
    fs::write(&binary, fixture).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        entry.join("verified.json"),
        serde_json::to_vec(&json!({
            "sha": COMMIT,
            "tag": "v0.0.1",
            "asset_sha256": "a".repeat(64),
            "binary_sha256": sha256::digest(fixture),
            "verified_at": 1,
        }))
        .unwrap(),
    )
    .unwrap();

    let result = launcher(root)
        .args(["check", "--format=github"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(42));
    let which = launcher(root).arg("--which").output().unwrap();
    assert!(which.status.success());
    let diagnostics = String::from_utf8_lossy(&which.stderr);
    assert!(diagnostics.contains("Repository pin local availability: available"));
    assert!(diagnostics.contains(&format!("Evaluator for pinned commands: v0.0.1 ({COMMIT})")));

    write_cleanup_paths(root);
    assert_cleanup_help(root);
    let before = file_tree(root);
    let literal = launcher(root)
        .args(["clean", "generated.txt", "--", "--help"])
        .output()
        .unwrap();
    assert_eq!(literal.status.code(), Some(64));
    assert_eq!(
        String::from_utf8_lossy(&literal.stderr).trim_end(),
        "error: Cannot safely delegate cleanup with --. Update the launcher and repository pin to the same release that supports this syntax before retrying."
    );
    assert_eq!(file_tree(root), before);
    let execution = launcher(root)
        .args(["clean", "generated.txt"])
        .output()
        .unwrap();
    assert!(execution.status.success(), "{execution:?}");
    assert!(!root.join("generated.txt").exists());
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
fn workflow_json_distinguishes_a_cold_pin_and_a_pin_that_did_not_load() {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join("akros.toml"), "version = 1\nstack = 'rust-cli'\n").unwrap();
    let pin = root.join(".akros/action.yml");
    fs::write(&pin, format!("runs:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@{COMMIT}  # v0.0.1\n")).unwrap();
    for code in [69, 78] {
        for (action, args) in [
            ("check", &["workflow", "check", "--format", "json"][..]),
            ("render", &["workflow", "render", "--format=json"][..]),
        ] {
            let output = launcher(root).args(args).output().unwrap();
            assert_eq!(output.status.code(), Some(code));
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["status"], "error");
            assert_eq!(report["ok"], false);
            assert_eq!(report["action"], action);
            assert!(report["error"].is_string());
            assert!(report["evaluator"].is_null());
            assert_eq!(report["checked_paths"], serde_json::json!([]));
            assert_eq!(report["written_paths"], serde_json::json!([]));
            if code == 69 {
                assert_eq!(report["target_pin"]["commit"], COMMIT);
            } else {
                assert!(report["target_pin"].is_null());
            }
        }
        fs::write(&pin, "invalid").unwrap();
    }
    assert!(!root.join("cache").exists());
    assert!(!root.join(".github").exists());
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

fn launcher(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_akros"));
    command
        .current_dir(root)
        .env("AKROS_CACHE", root.join("cache"))
        .env_remove("AKROS_DEV")
        .env_remove("AKROS_ALLOW_DOWNLOAD")
        .env_remove("AKROS_DELEGATED");
    command
}

fn empty_checkout() -> tempfile::TempDir {
    let app = tempfile::tempdir().unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(app.path())
            .status()
            .unwrap()
            .success()
    );
    app
}

const CLEANUP_PATHS: &[&str] = &["generated.txt", "--help", "-h", "--", "keep.txt"];

fn write_cleanup_paths(root: &Path) {
    for path in CLEANUP_PATHS {
        fs::write(root.join(path), path).unwrap();
    }
}

fn assert_cleanup_paths(root: &Path) {
    for path in CLEANUP_PATHS {
        assert_eq!(fs::read_to_string(root.join(path)).unwrap(), *path);
    }
}

fn file_tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut tree = BTreeMap::new();
    for item in root.read_dir().unwrap() {
        let item = item.unwrap();
        let path = item.path();
        if item.file_type().unwrap().is_dir() {
            tree.extend(file_tree(&path));
            tree.insert(path, None);
        } else {
            tree.insert(path.clone(), Some(fs::read(&path).unwrap()));
        }
    }
    tree
}

fn assert_cleanup_help(root: &Path) {
    let before = file_tree(root);
    for flag in ["--help", "-h"] {
        for args in [
            vec!["clean", flag],
            vec!["clean", flag, "generated.txt"],
            vec!["clean", "generated.txt", flag],
            vec!["clean", flag, "--", "generated.txt"],
        ] {
            let output = launcher(root)
                .env("AKROS_ALLOW_DOWNLOAD", "1")
                .args(&args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(text.starts_with("Usage: akros clean"), "{text}");
            assert!(
                text.contains("installed launcher (repository pin not loaded)"),
                "{text}"
            );
            assert!(
                text.contains("Through v0.24.0, use only top-level akros help"),
                "{text}"
            );
            assert!(output.stderr.is_empty(), "{output:?}");
            assert_eq!(file_tree(root), before, "{args:?} changed the fixture");
        }
    }
}

#[test]
fn cleanup_help_keeps_paths_with_no_pin_and_a_cold_pin() {
    let app = empty_checkout();
    let root = app.path();
    write_cleanup_paths(root);
    assert_cleanup_help(root);

    let literal = launcher(root)
        .args(["clean", "generated.txt", "--", "--help", "-h"])
        .output()
        .unwrap();
    assert!(literal.status.success(), "{literal:?}");
    for path in ["generated.txt", "--help", "-h"] {
        assert!(!root.join(path).exists());
    }
    assert!(root.join("--").is_file());
    assert!(root.join("keep.txt").is_file());

    assert!(
        Command::new("git")
            .args(["add", "keep.txt"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    write_cleanup_paths(root);
    let tracked = launcher(root)
        .args(["clean", "generated.txt", "keep.txt"])
        .output()
        .unwrap();
    assert!(!tracked.status.success());
    assert!(String::from_utf8_lossy(&tracked.stderr).contains("tracked source keep.txt"));
    assert_cleanup_paths(root);

    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(root.join("akros.toml"), "version = 1\nstack = 'rust-cli'\n").unwrap();
    fs::write(root.join(".akros/action.yml"), format!("runs:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@{COMMIT}  # v0.0.1\n")).unwrap();
    write_cleanup_paths(root);
    assert_cleanup_help(root);
    assert!(!root.join("cache").exists());
    let execution = launcher(root)
        .args(["clean", "generated.txt"])
        .output()
        .unwrap();
    assert_eq!(execution.status.code(), Some(69));
    assert_cleanup_paths(root);
}

#[cfg(unix)]
#[test]
fn cleanup_refuses_a_link_or_special_file_without_removing_other_paths() {
    use std::os::unix::{fs::symlink, net::UnixListener};

    let app = empty_checkout();
    let root = app.path();
    write_cleanup_paths(root);
    symlink("keep.txt", root.join("link")).unwrap();
    let _socket = UnixListener::bind(root.join("socket")).unwrap();
    for path in ["link", "socket"] {
        let output = launcher(root)
            .args(["clean", "generated.txt", path])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("refuses a link or special file"));
        assert!(root.join(path).symlink_metadata().is_ok());
        assert_cleanup_paths(root);
    }
}

#[test]
fn every_listed_command_prints_help_from_an_empty_checkout() {
    let app = empty_checkout();
    let root = app.path();
    let before = file_tree(root);
    let overview = launcher(root).arg("help").output().unwrap();
    let overview = String::from_utf8(overview.stdout).unwrap();
    for line in overview.lines().filter(|line| line.starts_with("  ")) {
        let command = line.split_whitespace().next().unwrap();
        for flag in ["--help", "-h"] {
            let output = launcher(root)
                .args([command, flag])
                .env("PATH", "")
                .output()
                .unwrap();
            assert!(output.status.success(), "{command} {flag}: {output:?}");
            let text = String::from_utf8_lossy(&output.stdout);
            let usage = if command == "help" {
                "Usage: akros <command>".to_owned()
            } else {
                format!("Usage: akros {command}")
            };
            assert!(text.contains(&usage), "{command} {flag}: {text}");
        }
    }
    for (command, action, option) in [
        ("godot", "test", "--script"),
        ("recipe", "security", "--strict"),
        ("release", "publish", "--assets"),
        ("workflow", "update", "--release"),
    ] {
        let output = launcher(root)
            .args([command, action, "ignored", "--help"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.contains(&format!("Usage: akros {command} {action}")),
            "{text}"
        );
        assert!(text.contains(option), "{text}");
    }
    assert_eq!(file_tree(root), before);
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
