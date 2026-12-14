use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn repo() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    assert!(
        Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    fs::write(root.join("akros.toml"),r#"version=2
recipes=[{name="rust-backend",path="api",ingredients=["postgres"]},{name="typescript-website",path="web"}]"#).unwrap();
    fs::create_dir(root.join("api")).unwrap();
    fs::create_dir(root.join("web")).unwrap();
    fs::write(root.join("api/Cargo.toml"), "[dependencies]\naxum='0.8'").unwrap();
    fs::write(
        root.join("web/package.json"),
        r#"{"dependencies":{"astro":"6.0.0"}}"#,
    )
    .unwrap();
    fs::write(
        root.join("mise.toml"),
        r#"[tasks]
setup="echo hidden"
build="echo hidden"
test="echo hidden"
"recipe:api:test"="echo hidden"
"#,
    )
    .unwrap();
    tmp
}

fn command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_akros"));
    command
        .current_dir(root.join("api"))
        .env_remove("AKROS_RUNNING_PHASE")
        .env_remove("AKROS_RUNNING_TESTS");
    command
}

fn result(cmd: &mut Command, success: bool) -> Value {
    let output = cmd.args(["--format", "json"]).output().unwrap();
    assert_eq!(output.status.success(), success, "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!report.to_string().contains("echo hidden"));
    assert_eq!(report["ok"], success);
    report
}

#[test]
fn local_preview_needs_neither_a_cached_release_nor_a_valid_action() {
    let tmp = repo();
    let root = tmp.path();
    let report = result(command(root).arg("doctor"), false);
    assert_eq!(report["recipes"][1]["ingredients"][0]["name"], "astro");
    assert_eq!(
        report["recipes"][0]["ingredients"][0]["source"],
        "api/Cargo.toml"
    );
    assert_eq!(report["recipes"][0]["ingredients"][1]["source"], "explicit");
    assert!(report["stack"].is_null());
    let plan = result(
        command(root).args(["plan", "test", "--changed", "api/src/main.rs"]),
        true,
    );
    assert_eq!(
        plan["next_command"],
        json!(["mise", "run", "recipe:api:test"])
    );
    assert_eq!(plan["configuration_ok"], false);
    result(command(root).args(["plan", "dev"]), false);
    result(command(root).args(["plan", "--recipe", "missing"]), false);
    result(
        command(root).args(["plan", "--changed", "api/a", "--recipe", "api"]),
        false,
    );
    result(command(root).arg("test"), false);
    fs::remove_file(root.join("api/Cargo.toml")).unwrap();
    let invalid = result(command(root).arg("plan"), false);
    assert!(invalid["error"].as_str().unwrap().contains("Cargo.toml"));
}

#[test]
#[cfg(unix)]
fn explicit_setup_runs_once_at_the_root_and_preserves_machine_output() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = repo();
    let root = tmp.path();
    let fake = root.join("mise");
    fs::write(
        &fake,
        "#!/bin/sh\necho child\necho \"$@\" >> invoked\nexit \"$SIMULATE\"\n",
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(root.to_owned())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let setup = || {
        let mut cmd = command(root);
        cmd.env("PATH", &path).arg("setup");
        cmd
    };
    result(setup().env("SIMULATE", "0"), true);
    result(
        setup()
            .env("SIMULATE", "0")
            .env("AKROS_RUNNING_PHASE", "setup"),
        false,
    );
    assert_eq!(result(setup().env("SIMULATE", "7"), false)["exit_code"], 7);
    assert_eq!(
        fs::read_to_string(root.join("invoked")).unwrap(),
        "run setup\nrun setup\n"
    );
}
