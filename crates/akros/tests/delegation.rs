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
