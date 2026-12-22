use std::fs;
use std::path::Path;
use std::process::{Command, Output};

/// An Akros release the app pins but this binary is not, so a delegating command would fetch it.
const OLDER_AKROS: &str = "0123456789abcdef0123456789abcdef01234567";
const PINNED: &str = "f9aaa401b16055648cd2c92c620af7376b91e190";
const STALE: &str = "13d3902afee594cac69f8a7a5a61980a6e2894a3";

fn deploy(komizo_ref: &str, checkout_ref: &str) -> String {
    format!(
        "# Deliver the app.
name: deploy
on:
  push:
permissions: {{}}
jobs:
  publish:
    permissions: {{packages: write}}
    uses: nicodes/komizo/.github/workflows/deploy-packet.yml@{PINNED} # Dependabot bumps this
    with:
      komizo-ref: \"{komizo_ref}\"   # keep equal to the pin
  smoke:
    runs-on: ubuntu-24.04
    permissions: {{contents: read}}
    steps:
      - uses: actions/checkout@v7
        with: {{repository: nicodes/komizo, ref: '{checkout_ref}', persist-credentials: false}}
"
    )
}

fn app() -> tempfile::TempDir {
    let app = tempfile::tempdir().unwrap();
    let root = app.path();
    fs::create_dir_all(root.join(".akros")).unwrap();
    fs::create_dir_all(root.join(".github/workflows")).unwrap();
    fs::write(root.join("akros.toml"), "version = 1\nstack = 'rust-cli'\n").unwrap();
    fs::write(
        root.join(".akros/action.yml"),
        format!(
            "runs:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@{OLDER_AKROS}  # v0.0.1\n"
        ),
    )
    .unwrap();
    app
}

fn fix(root: &Path, arguments: &[&str]) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_akros"))
        .arg("fix")
        .args(arguments)
        .current_dir(root)
        .env("AKROS_CACHE", root.join("cache"))
        .env_remove("AKROS_ALLOW_DOWNLOAD")
        .env_remove("AKROS_DELEGATED")
        .env_remove("AKROS_DEV")
        .output()
        .unwrap();
    // The fix runs in the installed binary and never fetches the app's pinned Akros.
    assert!(!root.join("cache").exists());
    output
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn fix_delivery_refs_rewrites_stale_references_and_is_idempotent() {
    let app = app();
    let root = app.path();
    let path = root.join(".github/workflows/deploy.yml");
    fs::write(&path, deploy(STALE, STALE)).unwrap();

    let output = fix(root, &["delivery-refs", "--check"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), deploy(STALE, STALE));
    assert!(stdout(&output).contains("would update .github/workflows/deploy.yml:11: komizo-ref"));

    let output = fix(root, &["delivery-refs"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), deploy(PINNED, PINNED));
    assert_eq!(
        stdout(&output),
        format!(
            "updated .github/workflows/deploy.yml:11: komizo-ref {STALE} -> {PINNED}\n\
             updated .github/workflows/deploy.yml:17: ref {STALE} -> {PINNED}\n"
        )
    );

    for arguments in [
        &["delivery-refs"][..],
        &["delivery-refs", "--check", "--format", "json"][..],
    ] {
        let output = fix(root, arguments);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), deploy(PINNED, PINNED));
        if arguments.len() > 1 {
            let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["version"], 1);
            assert_eq!(report["ok"], true);
            assert_eq!(report["changes"], serde_json::json!([]));
        } else {
            assert!(stdout(&output).contains("already match"));
        }
    }
}

#[test]
fn fix_delivery_refs_reports_json_changes() {
    let app = app();
    let root = app.path();
    fs::write(
        root.join(".github/workflows/deploy.yml"),
        deploy(STALE, PINNED),
    )
    .unwrap();
    let output = fix(root, &["delivery-refs", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report,
        serde_json::json!({
            "version": 1, "ok": true, "check": false, "applied": true,
            "changes": [{"path": ".github/workflows/deploy.yml", "line": 11,
                         "key": "komizo-ref", "from": STALE, "to": PINNED}],
            "refusals": [],
        })
    );
}

#[test]
fn fix_delivery_refs_refuses_ambiguous_workflows_without_writing() {
    let app = app();
    let root = app.path();
    let stale = root.join(".github/workflows/deploy.yml");
    fs::write(&stale, deploy(STALE, STALE)).unwrap();
    let ambiguous = root.join(".github/workflows/ops.yml");
    let source = format!(
        "on: {{schedule: [{{cron: '0 0 * * *'}}]}}\npermissions: {{}}\njobs:\n  \
         a:\n    uses: nicodes/komizo/.github/workflows/operations-packet.yml@{PINNED}\n    with: {{komizo-ref: {PINNED}}}\n  \
         b:\n    uses: nicodes/komizo/.github/workflows/operations-packet.yml@{STALE}\n    with: {{komizo-ref: {STALE}}}\n"
    );
    fs::write(&ambiguous, &source).unwrap();

    let output = fix(root, &["delivery-refs"]);
    assert_eq!(output.status.code(), Some(65), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains(
        "refused .github/workflows/ops.yml:1: This workflow pins more than one Komizo commit"
    ));
    assert!(text.contains("No workflow was changed"));
    assert_eq!(fs::read_to_string(&stale).unwrap(), deploy(STALE, STALE));
    assert_eq!(fs::read_to_string(&ambiguous).unwrap(), source);
}

#[test]
fn fix_rejects_unknown_subjects_and_flags() {
    let app = app();
    for arguments in [&[][..], &["komizo"][..], &["delivery-refs", "--write"][..]] {
        assert_eq!(fix(app.path(), arguments).status.code(), Some(64));
    }
    let output = fix(app.path(), &["--help"]);
    assert!(output.status.success());
    assert!(stdout(&output).starts_with("Usage: akros fix delivery-refs"));
}
