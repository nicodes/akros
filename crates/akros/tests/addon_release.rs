use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn git(root: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(arguments)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn plan(root: &Path, mode: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_akros"))
        .args([
            "release",
            "plan",
            "--tag-prefix",
            "v",
            "--baseline",
            "0.0.0",
            "--mode",
            mode,
            "--resume",
            "true",
            "--version-file",
            "addon/plugin.cfg",
        ])
        .env_remove("GITHUB_OUTPUT")
        .current_dir(root)
        .output()
        .unwrap()
}

fn tag(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<Value>(&output.stdout).unwrap()["tag"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn r_release_uses_a_stable_plugin_version_and_resumes_only_the_exact_tagged_head() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    git(root, &["init", "-q"]);
    git(root, &["commit", "--allow-empty", "-m", "previous release"]);
    git(root, &["tag", "v0.0.1"]);
    fs::create_dir(root.join("addon")).unwrap();
    let plugin = root.join("addon/plugin.cfg");
    fs::write(&plugin, "[plugin]\nversion=\"0.0.2\"\n").unwrap();
    git(root, &["add", "addon/plugin.cfg"]);
    git(root, &["commit", "-m", "current release"]);
    assert_eq!(tag(plan(root, "bump")), "v0.0.2");
    git(root, &["tag", "v0.0.2"]);
    assert_eq!(tag(plan(root, "bump")), "v0.0.2");
    git(root, &["commit", "--allow-empty", "-m", "later source"]);
    assert!(!plan(root, "bump").status.success());
    fs::write(&plugin, "[plugin]\nversion=\"1.2.3\"\n").unwrap();
    assert_eq!(tag(plan(root, "plugin")), "v1.2.3");
}
