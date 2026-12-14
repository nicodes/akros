use super::*;
use std::process::Command;

const SOURCE: &str = r#"
name: ci
on:
  push:
    branches: [main]
  pull_request:
    types: [opened, ready_for_review]
permissions: {}
jobs:
  validate:
    name: Build and test
    permissions:
      contents: read
    runs-on: ${{ matrix.runner }}
    strategy:
      matrix:
        runner: [ubuntu-24.04]
        include:
          - runner: windows-2025
    steps:
      - run: mise run setup
      - name: Compile
        run: mise run build
      - name: Test
        run: mise run test
      - run: mise run test:e2e
      - run: mise run test && echo done
  reusable:
    uses: ./.github/workflows/other.yml
    with:
      runner: ubuntu-24.04
"#;

#[test]
fn recognizes_exact_phases_and_records_runner_matrix_and_permissions() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join(DIRECTORY)).unwrap();
    let path = root.path().join(CI);
    fs::write(&path, SOURCE).unwrap();
    let original = workflow(root.path(), CI).unwrap();
    let job = &original["jobs"][1];
    assert_eq!(original["triggers"], json!(["pull_request", "push"]));
    assert_eq!(
        job["runner_candidates"],
        json!(["ubuntu-24.04", "windows-2025"])
    );
    assert_eq!(job["permissions"], json!({"contents": "read"}));
    assert_eq!(job["phases"].as_array().unwrap().len(), 3);
    assert_eq!(original["jobs"][0]["runner_input"], "ubuntu-24.04");
    assert_eq!(original["jobs"][0]["permission_source"], "workflow");
    let findings = phase_findings(&original);
    assert_eq!(findings.len(), 2);
    assert_eq!(findings[0]["pointer"], "/jobs/validate/steps/0/name");
    assert_eq!(findings[0]["expected"], "Setup");
    assert_eq!(findings[0]["actual"], Value::Null);
    assert_eq!(findings[1]["expected"], "Build");
    assert_eq!(findings[1]["actual"], "Compile");

    fs::write(
        &path,
        SOURCE
            .replace(
                "- run: mise run setup",
                "- name: Setup\n        run: mise run setup",
            )
            .replace("name: Compile", "name: Build"),
    )
    .unwrap();
    let corrected = workflow(root.path(), CI).unwrap();
    assert!(phase_findings(&corrected).is_empty());
    assert_eq!(original["variant"], corrected["variant"]);
    assert_ne!(original["sha256"], corrected["sha256"]);
    fs::write(&path, SOURCE.replace("windows-2025", "windows-11-arm")).unwrap();
    assert_ne!(
        original["variant"],
        workflow(root.path(), CI).unwrap()["variant"]
    );
}

#[test]
fn groups_recipe_ingredients_and_preserves_native_workflows() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for key in ["enrolled", "native"] {
        let repo = root.join(key);
        fs::create_dir_all(repo.join(DIRECTORY)).unwrap();
        fs::write(repo.join(CI), SOURCE).unwrap();
        let output = Command::new("git")
            .current_dir(&repo)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.org",
                "-c",
                "commit.gpgsign=false",
                "init",
                "-q",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        let output = Command::new("git")
            .current_dir(&repo)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.org",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "source",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
    }
    fs::write(
        root.join("enrolled").join(CONFIG_PATH),
        "version=2\nrecipes=[{name='rust-backend',path='.',ingredients=['postgres']}]\n",
    )
    .unwrap();
    fs::write(
        root.join("enrolled/Cargo.toml"),
        "[package]\nname='fixture'\nversion='0.1.0'\n",
    )
    .unwrap();
    let report = report(
        root,
        &BTreeMap::from([
            ("enrolled".to_owned(), Pins::new()),
            ("native".to_owned(), Pins::new()),
        ]),
    )
    .unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["summary"]["divergent"], 1);
    assert_eq!(report["summary"]["native"], 1);
    assert_eq!(report["projects"][1]["findings"], json!([]));
    assert_eq!(
        report["recipes"]["rust-backend"]["optional_ingredients"]["postgres"][0]["repository"],
        "enrolled"
    );
}
