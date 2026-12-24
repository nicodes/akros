use std::fs;
use std::path::Path;
use std::process::{Command, Output};

/// An Akros release the app pins but this binary is not, so a delegating command would fetch it.
const OLDER_AKROS: &str = "0123456789abcdef0123456789abcdef01234567";
const PINNED: &str = "f9aaa401b16055648cd2c92c620af7376b91e190";
const STALE: &str = "13d3902afee594cac69f8a7a5a61980a6e2894a3";
const DEPLOY: &str = ".github/workflows/deploy.yml";
const OPS: &str = ".github/workflows/ops.yml";
const KEYS: &[&str] = &[
    "applied",
    "changes",
    "check",
    "error",
    "not_replaced",
    "notices",
    "ok",
    "refusals",
    "replaced",
    "version",
];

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

fn ops(komizo_ref: &str, padding: usize) -> String {
    format!(
        "{}on: {{schedule: [{{cron: '0 0 * * *'}}]}}\npermissions: {{}}\njobs:\n  operate:\n    \
         uses: nicodes/komizo/.github/workflows/operations-packet.yml@{PINNED}\n    with:\n      komizo-ref: {komizo_ref}\n",
        "# padding\n".repeat(padding)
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

fn command(root: &Path, arguments: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_akros"));
    command
        .arg("fix")
        .args(arguments)
        .current_dir(root)
        .env("AKROS_CACHE", root.join("cache"))
        .env_remove("AKROS_ALLOW_DOWNLOAD")
        .env_remove("AKROS_DELEGATED")
        .env_remove("AKROS_DEV");
    command
}

fn fix(root: &Path, arguments: &[&str]) -> Output {
    let output = command(root, arguments).output().unwrap();
    // The fix runs in the installed binary and never fetches the app's pinned Akros.
    assert!(!root.join("cache").exists());
    output
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn report(output: &Output) -> serde_json::Value {
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let keys: Vec<_> = report.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, KEYS, "{report}");
    assert_eq!(report["version"], 1);
    report
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap()
}

fn leftovers(root: &Path) -> Vec<String> {
    fs::read_dir(root.join(".github/workflows"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("akros-fix"))
        .collect()
}

#[test]
fn fix_delivery_refs_rewrites_the_input_and_is_idempotent() {
    let app = app();
    let root = app.path();
    fs::write(root.join(DEPLOY), deploy(STALE, STALE)).unwrap();
    // The checkout is never edited; it is reported as a notice.
    let fixed = deploy(PINNED, STALE);

    let output = fix(root, &["delivery-refs", "--check"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(read(root, DEPLOY), deploy(STALE, STALE));
    assert!(stdout(&output).contains(&format!(
        "would update {DEPLOY}:11: komizo-ref in job publish {STALE} -> {PINNED} (the commit pinned by uses at line 9)"
    )));

    let output = fix(root, &["delivery-refs"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(read(root, DEPLOY), fixed);
    assert_eq!(
        stdout(&output),
        format!(
            "updated {DEPLOY}:11: komizo-ref in job publish {STALE} -> {PINNED} (the commit pinned by uses at line 9)\n\
             notice {DEPLOY}:17: Not changed; line 17 still references {STALE}, a checkout of nicodes/komizo in job smoke, while the workflow pins {PINNED}\n"
        )
    );

    let output = fix(root, &["delivery-refs"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(read(root, DEPLOY), fixed);
    assert!(stdout(&output).contains("matches the pinned Komizo workflow commit"));

    let output = fix(root, &["delivery-refs", "--check", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let report = report(&output);
    assert_eq!(report["ok"], true);
    assert_eq!(report["error"], serde_json::Value::Null);
    assert_eq!(report["changes"], serde_json::json!([]));
    assert_eq!(report["notices"][0]["line"], 17);
    assert_eq!(report["notices"][0]["value"], STALE);
}

#[test]
fn fix_delivery_refs_updates_the_four_terminal_delivery_calls_together() {
    let app = app();
    let root = app.path();
    fs::write(
        root.join("akros.toml"),
        "version = 1\nstack = 'godot-game'\ndelivery = 'komizo'\n",
    )
    .unwrap();
    let fixture = include_str!("../../../tests/fixtures/terminal-notification.yml");
    let old = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let stale = fixture.replace(&format!("@{old}"), &format!("@{PINNED}"));
    fs::write(root.join(DEPLOY), &stale).unwrap();

    let output = fix(root, &["delivery-refs", "--check", "--format=json"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let preview = report(&output);
    let jobs: Vec<_> = preview["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| change["job"].as_str().unwrap())
        .collect();
    assert_eq!(jobs, ["attest", "publish", "deploy", "notify"]);
    assert_eq!(read(root, DEPLOY), stale);

    let output = fix(root, &["delivery-refs"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(read(root, DEPLOY), fixture.replace(old, PINNED));
    let output = fix(root, &["delivery-refs", "--check", "--format=json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(report(&output)["changes"], serde_json::json!([]));

    for (invalid, reason) in [
        (
            stale.replace(
                &format!("notify.yml@{PINNED}"),
                &format!("notify.yml@{old}"),
            ),
            "pins more than one Komizo commit",
        ),
        (
            stale.replace("revision: ${{ github.sha }}", "revision: ${{ github.ref }}"),
            "pass the three upstream results",
        ),
    ] {
        fs::write(root.join(DEPLOY), &invalid).unwrap();
        let output = fix(root, &["delivery-refs"]);
        assert_eq!(output.status.code(), Some(65), "{output:?}");
        assert!(stdout(&output).contains(reason), "{output:?}");
        assert_eq!(read(root, DEPLOY), invalid);
    }

    fs::remove_file(root.join(DEPLOY)).unwrap();
    fs::write(root.join(OPS), &stale).unwrap();
    let output = fix(root, &["delivery-refs"]);
    assert_eq!(output.status.code(), Some(65), "{output:?}");
    assert!(stdout(&output).contains("Call the terminal Komizo notification in deploy.yml"));
    assert_eq!(read(root, OPS), stale);
}

#[test]
fn fix_delivery_refs_reports_json_changes() {
    let app = app();
    let root = app.path();
    fs::write(root.join(DEPLOY), deploy(STALE, PINNED)).unwrap();
    let output = fix(root, &["delivery-refs", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        report(&output),
        serde_json::json!({
            "version": 1, "ok": true, "check": false, "applied": true, "error": null,
            "changes": [{"path": DEPLOY, "line": 11, "job": "publish", "key": "komizo-ref",
                         "from": STALE, "to": PINNED, "uses_line": 9}],
            "notices": [], "refusals": [], "replaced": [DEPLOY], "not_replaced": [],
        })
    );
}

#[test]
fn fix_delivery_refs_refuses_a_form_it_does_not_edit() {
    let app = app();
    let root = app.path();
    let source = deploy(&format!("&pin {STALE}"), STALE).replace('"', "");
    fs::write(root.join(DEPLOY), &source).unwrap();

    let output = fix(root, &["delivery-refs", "--check"]);
    assert_eq!(output.status.code(), Some(65), "{output:?}");
    assert!(stdout(&output).contains(&format!(
        "refused {DEPLOY}:11: Line 11 puts an anchor on the value, so akros fix delivery-refs does not change komizo-ref in job publish. Set it to {PINNED} by hand"
    )), "{}", stdout(&output));
    let output = fix(root, &["delivery-refs"]);
    assert_eq!(output.status.code(), Some(65), "{output:?}");
    assert_eq!(read(root, DEPLOY), source);
}

#[test]
fn fix_delivery_refs_refuses_ambiguous_workflows_without_writing() {
    let app = app();
    let root = app.path();
    fs::write(root.join(DEPLOY), deploy(STALE, STALE)).unwrap();
    let source = format!(
        "on: {{schedule: [{{cron: '0 0 * * *'}}]}}\npermissions: {{}}\njobs:\n  \
         a:\n    uses: nicodes/komizo/.github/workflows/operations-packet.yml@{PINNED}\n    with: {{komizo-ref: {PINNED}}}\n  \
         b:\n    uses: nicodes/komizo/.github/workflows/operations-packet.yml@{STALE}\n    with: {{komizo-ref: {STALE}}}\n"
    );
    fs::write(root.join(OPS), &source).unwrap();

    let output = fix(root, &["delivery-refs"]);
    assert_eq!(output.status.code(), Some(65), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains(&format!(
        "refused {OPS}:1: This workflow pins more than one Komizo commit"
    )));
    assert!(text.contains("No workflow was changed"));
    assert_eq!(read(root, DEPLOY), deploy(STALE, STALE));
    assert_eq!(read(root, OPS), source);

    let report = report(&fix(root, &["delivery-refs", "--format=json"]));
    assert_eq!(report["ok"], false);
    assert_eq!(report["refusals"][0]["path"], OPS);
    assert_eq!(report["replaced"], serde_json::json!([]));
    assert_eq!(report["not_replaced"], serde_json::json!([DEPLOY]));
}

/// A workflow file, how to prepare it, and the refusal it must produce.
#[cfg(unix)]
type Case = (&'static str, fn(&Path), &'static str);

#[cfg(unix)]
#[test]
fn fix_delivery_refs_names_unreadable_linked_and_oversized_workflows() {
    use std::os::unix::fs::symlink;
    let cases: [Case; 5] = [
        (
            DEPLOY,
            |root| {
                fs::write(root.join("target.yml"), deploy(STALE, PINNED)).unwrap();
                fs::remove_file(root.join(DEPLOY)).unwrap();
                symlink(root.join("target.yml"), root.join(DEPLOY)).unwrap();
            },
            "symbolic link and needs a change. Align komizo-ref in the linked file by hand",
        ),
        (
            OPS,
            |root| symlink(root.join("missing.yml"), root.join(OPS)).unwrap(),
            "symbolic link to a missing file",
        ),
        (
            ".github/workflows/ci.yml",
            |root| {
                fs::write(
                    root.join(".github/workflows/ci.yml"),
                    "#".repeat(1024 * 1024 + 1),
                )
                .unwrap()
            },
            "larger than 1 MiB",
        ),
        (
            ".github/workflows/release.yml",
            |root| {
                fs::write(
                    root.join(".github/workflows/release.yml"),
                    [0xff, 0xfe, b'\n'],
                )
                .unwrap()
            },
            "not UTF-8 text",
        ),
        (
            ".github/workflows",
            |root| {
                fs::rename(root.join(".github/workflows"), root.join("elsewhere")).unwrap();
                symlink(root.join("elsewhere"), root.join(".github/workflows")).unwrap();
            },
            "The workflows directory is a symbolic link",
        ),
    ];
    for (path, prepare, message) in cases {
        let app = app();
        let root = app.path();
        fs::write(root.join(DEPLOY), deploy(STALE, PINNED)).unwrap();
        prepare(root);
        let output = fix(root, &["delivery-refs", "--format", "json"]);
        assert_eq!(output.status.code(), Some(65), "{path}: {output:?}");
        let report = report(&output);
        let refusal = &report["refusals"][0];
        assert_eq!(refusal["path"], path, "{report}");
        assert!(
            refusal["message"].as_str().unwrap().contains(message),
            "{report}"
        );
        assert_eq!(report["replaced"], serde_json::json!([]));
    }
}

/// Only the workflows `akros check` compares can be edited, so only they can refuse. Other odd
/// files and a symlinked workflow that needs no change do not block the command.
#[cfg(unix)]
#[test]
fn fix_delivery_refs_ignores_files_it_cannot_edit() {
    use std::os::unix::fs::symlink;
    let app = app();
    let root = app.path();
    let workflows = root.join(".github/workflows");
    fs::write(root.join(DEPLOY), deploy(STALE, PINNED)).unwrap();
    symlink(root.join("missing.yml"), workflows.join("dangling.yml")).unwrap();
    fs::write(workflows.join("large.yml"), "#".repeat(1024 * 1024 + 1)).unwrap();
    fs::write(workflows.join("binary.yml"), [0xff, 0xfe, b'\n']).unwrap();
    fs::write(root.join("aligned.yml"), ops(PINNED, 0)).unwrap();
    symlink(root.join("aligned.yml"), root.join(OPS)).unwrap();
    let leftover = ".deploy.yml.akros-fix-1-0-00000000.tmp";
    fs::write(workflows.join(leftover), "partial").unwrap();

    let output = fix(root, &["delivery-refs", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let report = report(&output);
    assert_eq!(report["refusals"], serde_json::json!([]));
    assert_eq!(report["replaced"], serde_json::json!([DEPLOY]));
    assert_eq!(
        report["notices"][0]["path"],
        format!(".github/workflows/{leftover}")
    );
    assert_eq!(report["notices"][0]["job"], serde_json::Value::Null);
    assert!(
        report["notices"][0]["message"]
            .as_str()
            .unwrap()
            .contains("interrupted akros fix run")
    );
    assert_eq!(
        fs::read_to_string(workflows.join(leftover)).unwrap(),
        "partial"
    );
    assert_eq!(read(root, DEPLOY), deploy(PINNED, PINNED));
}

/// Run the fix under a small file-size limit, with the limit signal ignored so the write
/// fails with an error, as on a full disk.
#[cfg(unix)]
fn limited(root: &Path, arguments: &str) -> Output {
    let output = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "ulimit -f 8; trap '' XFSZ; exec \"$0\" fix {arguments}"
        ))
        .arg(env!("CARGO_BIN_EXE_akros"))
        .current_dir(root)
        .env("AKROS_CACHE", root.join("cache"))
        .env_remove("AKROS_ALLOW_DOWNLOAD")
        .env_remove("AKROS_DELEGATED")
        .env_remove("AKROS_DEV")
        .output()
        .unwrap();
    assert!(!root.join("cache").exists());
    output
}

/// A file-size limit stands in for a full disk: the second, larger file cannot be written.
#[cfg(unix)]
#[test]
fn fix_delivery_refs_never_leaves_a_partial_file() {
    let app = app();
    let root = app.path();
    fs::write(root.join(DEPLOY), deploy(STALE, PINNED)).unwrap();
    let large = ops(STALE, 8192);
    fs::write(root.join(OPS), &large).unwrap();
    assert!(deploy(STALE, PINNED).len() < 2048 && large.len() > 64 * 1024);

    let output = limited(root, "delivery-refs --format json");
    assert_eq!(output.status.code(), Some(74), "{output:?}");
    let report = report(&output);
    assert_eq!(report["ok"], false);
    assert_eq!(report["applied"], false);
    assert_eq!(report["error"]["path"], OPS);
    assert_eq!(report["replaced"], serde_json::json!([DEPLOY]));
    assert_eq!(report["not_replaced"], serde_json::json!([OPS]));
    assert_eq!(read(root, DEPLOY), deploy(PINNED, PINNED));
    assert_eq!(read(root, OPS), large);
    assert_eq!(leftovers(root), Vec::<String>::new());

    let output = limited(root, "delivery-refs");
    assert_eq!(output.status.code(), Some(74), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains(&format!("not updated {OPS}:")), "{text}");
    assert!(
        text.contains(&format!("error {OPS}: could not replace the file")),
        "{text}"
    );
    assert!(text.contains(&format!("not replaced {OPS}")), "{text}");

    // Without the limit, the remaining file is still reported and then aligned.
    assert_eq!(
        fix(root, &["delivery-refs", "--check"]).status.code(),
        Some(1)
    );
    assert_eq!(fix(root, &["delivery-refs"]).status.code(), Some(0));
    assert_eq!(read(root, OPS), ops(PINNED, 8192));
    assert_eq!(leftovers(root), Vec::<String>::new());
}

#[test]
fn fix_reports_every_exit_path_with_the_same_json_keys() {
    let outside = tempfile::tempdir().unwrap();
    let output = fix(outside.path(), &["delivery-refs", "--format", "json"]);
    assert_eq!(output.status.code(), Some(78), "{output:?}");
    let missing = report(&output);
    assert_eq!(missing["error"]["path"], "akros.toml");
    assert_eq!(missing["check"], false);

    let app = app();
    let output = fix(
        app.path(),
        &["delivery-refs", "--check", "--format", "json", "--write"],
    );
    assert_eq!(output.status.code(), Some(64), "{output:?}");
    let report = report(&output);
    assert_eq!(report["check"], true);
    assert!(
        report["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Usage:")
    );
}

#[test]
fn fix_rejects_unknown_subjects_and_flags() {
    let app = app();
    for arguments in [&[][..], &["komizo"][..], &["delivery-refs", "--write"][..]] {
        assert_eq!(fix(app.path(), arguments).status.code(), Some(64));
    }
    let output = fix(app.path(), &["--help"]);
    assert!(output.status.success());
    let help = stdout(&output);
    assert!(help.starts_with("Usage: akros fix delivery-refs"));
    for code in ["  0 ", "  1 ", "  64 ", "  65 ", "  74 ", "  78 "] {
        assert!(help.contains(code), "{code}");
    }
}
