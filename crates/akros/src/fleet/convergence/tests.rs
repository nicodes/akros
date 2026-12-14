use super::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn checkout(root: &Path, key: &str) -> PathBuf {
    let path = root.join(key);
    fs::create_dir(&path).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "seed",
    ]);
    path
}

fn write(checkout: &Path, path: &str, source: &str) {
    let path = checkout.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, source).unwrap();
}

fn group_row<'a>(report: &'a Value, name: &str, ecosystem: &str) -> &'a Value {
    report["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["name"] == name && group["ecosystem"] == ecosystem)
        .unwrap()
}

#[test]
fn groups_actual_manifest_requirements_and_reports_review_candidates() {
    let root = tempfile::tempdir().unwrap();
    let first = checkout(root.path(), "first");
    let second = checkout(root.path(), "second");
    write(
        &first,
        "Cargo.toml",
        r#"
[workspace]
members = ["crates/member"]
[workspace.dependencies]
serde_alias = { package = "serde", version = "1.0" }
"#,
    );
    write(
        &first,
        "crates/member/Cargo.toml",
        r#"
[package]
name = "member"
workspace = "../.."
[dependencies]
serde_alias.workspace = true
[target.'cfg(unix)'.build-dependencies]
other = { version = "0.8", path = "/home/private-example/location" }
"#,
    );
    write(
        &second,
        "Cargo.toml",
        r#"
[package]
name = "other-example"
[dev-dependencies]
serde = "^1.2.0"
other = { git = "https://test:git-only-secret@example.invalid/project" }
"#,
    );
    write(
        &first,
        "app/package.json",
        r#"{"dependencies":{"react":"18.2.0","alias":"npm:@scope/widget@^2.0.0","remote":"https://test:npm-only-secret@example.invalid/pkg.tgz"}}"#,
    );
    write(
        &second,
        "package.json",
        r#"{"peerDependencies":{"react":"^19.0.0","@scope/widget":"~2.2.0","remote":"^1.0.0"}}"#,
    );
    write(
        &first,
        "mise.toml",
        r#"
[tools]
"github:rhysd/actionlint" = { version = "v1.2.3", asset_pattern = "hidden-mise-option" }
"cargo:example-cli" = ["1.2.3", "2.0.0"]
"#,
    );
    write(
        &second,
        ".config/mise/config.toml",
        r#"
[tools]
"github:rhysd/actionlint" = "v1.3.4"
"cargo:example-cli" = [{ version = "2.0.0" }, "1.2.3"]
"#,
    );
    let members = BTreeMap::from([
        (
            "first".into(),
            BTreeMap::from([("github:rhysd/actionlint".into(), "9.9.9".into())]),
        ),
        ("second".into(), Pins::new()),
    ]);
    let result = report(root.path(), &members).unwrap();
    assert_eq!(result, report(root.path(), &members).unwrap());
    assert_eq!(result["version"], 1);
    assert_eq!(result["input"], "working_tree");
    assert_eq!(result["ok"], true, "{result:#}");
    assert_eq!(
        result["checkouts"]["first"]["head"].as_str().unwrap().len(),
        40
    );
    assert_eq!(
        result["checkouts"]["first"]["manifests"]["app/package.json"]
            .as_str()
            .unwrap()
            .len(),
        64
    );

    let serde = group_row(&result, "serde", "cargo");
    assert_eq!(serde["checkout_count"], 2);
    assert_eq!(serde["candidate"]["version"], "1.2.0");
    assert_eq!(serde["status"], "compatible_requirements");
    assert_eq!(
        serde["observations"][1]["inherited_from"]["section"],
        "workspace.dependencies"
    );
    assert_eq!(serde["observations"][1]["name"], "serde_alias");
    assert_eq!(
        group_row(&result, "react", "npm")["status"],
        "incompatible_requirements"
    );
    assert_eq!(
        group_row(&result, "@scope/widget", "npm")["candidate"]["version"],
        "2.2.0"
    );
    assert_eq!(
        group_row(&result, "github:rhysd/actionlint", "mise")["candidate"]["version"],
        "v1.3.4"
    );
    assert_eq!(
        group_row(&result, "cargo:example-cli", "mise")["status"],
        "different_pins"
    );
    assert_eq!(
        group_row(&result, "remote", "npm")["status"],
        "review_required"
    );
    assert_eq!(
        group_row(&result, "other", "cargo")["status"],
        "review_required"
    );
    let serialized = result.to_string();
    for confidential in [
        "private-example",
        "git-only-secret",
        "npm-only-secret",
        "hidden-mise-option",
        "9.9.9",
    ] {
        assert!(!serialized.contains(confidential));
    }
}

#[test]
fn input_diagnostics_keep_partial_results_and_omit_untrusted_content() {
    let root = tempfile::tempdir().unwrap();
    let valid = checkout(root.path(), "valid");
    write(&valid, "package.json", "{\"private-parser-detail\":");
    write(
        &valid,
        "Cargo.toml",
        r#"
[package]
name = "example"
workspace = "../../private-directory"
[dependencies]
absent.workspace = true
present = "1.2"
"#,
    );
    write(
        &valid,
        "mise.toml",
        r#"
[tools]
"asdf:https://user:tool-secret@example.invalid/plugin" = "1.2.3"
available = ["latest", "ref:private-ref"]
"#,
    );
    let result = report(
        root.path(),
        &BTreeMap::from([
            ("invalid".into(), Pins::new()),
            ("valid".into(), Pins::new()),
        ]),
    )
    .unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(
        group_row(&result, "present", "cargo")["status"],
        "single_source"
    );
    assert_eq!(
        group_row(&result, "available", "mise")["status"],
        "review_required"
    );
    let codes: BTreeSet<_> = result["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|diagnostic| diagnostic["code"].as_str().unwrap())
        .collect();
    assert_eq!(
        codes,
        BTreeSet::from([
            "invalid_checkout",
            "invalid_package_json",
            "redacted_tool_identity",
            "unresolved_workspace_dependency"
        ])
    );
    for confidential in [
        "private-parser-detail",
        "private-directory",
        "private-ref",
        "tool-secret",
    ] {
        assert!(!result.to_string().contains(confidential));
    }
}

#[cfg(unix)]
#[test]
fn never_reads_a_manifest_symlink() {
    let root = tempfile::tempdir().unwrap();
    let valid = checkout(root.path(), "valid");
    let outside = root.path().join("outside.json");
    fs::write(&outside, r#"{"dependencies":{"outside-secret":"1.2.3"}}"#).unwrap();
    std::os::unix::fs::symlink(&outside, valid.join("package.json")).unwrap();
    let result = report(
        root.path(),
        &BTreeMap::from([("valid".into(), Pins::new())]),
    )
    .unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["diagnostics"][0]["code"], "unreadable_manifest");
    assert!(!result.to_string().contains("outside-secret"));
    assert!(!result.to_string().contains(outside.to_str().unwrap()));
}
