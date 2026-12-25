use akros_config::{CiWorkflow, Config, PIN_PATH, Pin, ReleaseTag, Rule, proof::CI};
use akros_init::workflow::{self, Workflow};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

const CONFIG: &str = "version = 2\n[[recipes]]\nname = 'rust-cli'\npath = '.'\n";
const DECLARATION: &str = "[workflows]\nci = 'rust-cli-native'\n";
const SIX_PLATFORM: &str = "[workflows]\nci = 'rust-cli-native-six-platform'\n";
const SIX_PLATFORM_MACOS_15: &str = "[workflows]\nci = 'rust-cli-native-six-platform-macos-15'\n";
const SIX_PLATFORM_MACOS_15_WINDOWS_CACHE: &str =
    "[workflows]\nci = 'rust-cli-native-six-platform-macos-15-windows-cache'\n";

fn config() -> Config {
    Config::parse(&format!("{CONFIG}{DECLARATION}")).unwrap()
}

#[test]
fn native_ci_uses_the_existing_five_platform_contract() {
    let config = config();
    assert_eq!(config.workflows.ci, Some(CiWorkflow::RustCliNative));
    let source = Workflow::Ci.template(&config).unwrap();
    let ci: Value = serde_saphyr::from_str(&source).unwrap();
    assert_eq!(ci["name"], "ci");
    assert_eq!(ci["on"].as_object().unwrap().len(), 4);
    assert_eq!(
        ci["on"]["pull_request"]["types"],
        json!(["opened", "synchronize", "reopened", "ready_for_review"])
    );
    assert_eq!(
        ci["on"]["merge_group"]["types"],
        json!(["checks_requested"])
    );
    assert_eq!(ci["on"]["push"]["branches"], json!(["main"]));
    let inputs = ci["on"]["workflow_dispatch"]["inputs"].as_object().unwrap();
    assert_eq!(inputs.len(), 3);
    for name in ["head", "pr", "source"] {
        assert_eq!(inputs[name]["type"], "string");
    }
    assert!(ci.get("cache-mode").is_none());
    assert_eq!(ci["jobs"].as_object().unwrap().len(), 2);
    let test = &ci["jobs"]["test"];
    let native = &ci["jobs"]["native"];
    assert_eq!(
        test["name"],
        "${{ github.event.pull_request.draft == true && 'Draft - Test' || inputs.head != '' && 'Validate dependency merge' || 'Test' }}"
    );
    assert_eq!(test["runs-on"], "ubuntu-24.04");
    assert_eq!(test["timeout-minutes"], 45);
    assert_eq!(
        native["name"],
        "${{ github.event.pull_request.draft == true && 'Draft - Build and test' || 'Build and test' }} (${{ matrix.platform }}-${{ matrix.arch }})"
    );
    assert_eq!(native["runs-on"], "${{ matrix.runner }}");
    assert_eq!(native["timeout-minutes"], "${{ matrix.timeout_minutes }}");
    assert_eq!(native["defaults"]["run"]["shell"], "bash");
    assert_eq!(native["strategy"]["fail-fast"], false);
    let matrix = &native["strategy"]["matrix"]["include"];
    assert_eq!(
        matrix,
        &json!([
            {"target": "x86_64-unknown-linux-musl", "runner": "ubuntu-24.04", "platform": "Linux", "arch": "x86_64", "timeout_minutes": 55},
            {"target": "aarch64-unknown-linux-musl", "runner": "ubuntu-24.04-arm", "platform": "Linux", "arch": "arm64", "timeout_minutes": 25},
            {"target": "aarch64-apple-darwin", "runner": "macos-15", "platform": "Darwin", "arch": "arm64", "timeout_minutes": 25},
            {"target": "x86_64-apple-darwin", "runner": "macos-15-intel", "platform": "Darwin", "arch": "x86_64", "timeout_minutes": 25},
            {"target": "x86_64-pc-windows-msvc", "runner": "windows-2025", "platform": "Windows", "arch": "x86_64", "timeout_minutes": 25},
        ])
    );
    for job in [test, native] {
        assert_eq!(job["if"], "github.event.pull_request.draft != true");
        assert_eq!(job["permissions"], json!({"contents": "read"}));
        let steps = job["steps"].as_array().unwrap();
        assert_eq!(steps[0]["uses"], "actions/checkout@v7");
        assert_eq!(steps[0]["with"]["persist-credentials"], false);
        assert_eq!(steps[1]["name"], "Confirm dispatched source");
        assert_eq!(steps[2]["name"], "Prepare proposed dependency merge");
        assert_eq!(
            steps[3],
            json!({"uses": "./.akros", "with": {"cache": "cargo"}})
        );
    }
    assert_eq!(test["steps"][2]["with"]["task"], "prepare-merge");
    assert_eq!(
        test["steps"].as_array().unwrap().last().unwrap()["env"]["AKROS_TREE"],
        "${{ steps.merge.outputs.tree }}"
    );
    let prepare = native["steps"][2]["run"].as_str().unwrap();
    assert!(prepare.contains("test \"$GITHUB_ACTOR\" = 'github-actions[bot]'"));
    assert!(
        prepare.contains("test \"$(git show -s --format=%P HEAD)\" = \"$AKROS_BASE $AKROS_HEAD\"")
    );
}

#[test]
fn six_platform_ci_changes_only_the_native_matrix() {
    let five = Workflow::Ci.template(&config()).unwrap();
    assert_eq!(
        five,
        include_str!("../../../templates/rust-cli/native/ci.yml").replace("\r\n", "\n")
    );
    let old: Value = serde_saphyr::from_str(&five).unwrap();
    let config = Config::parse(&format!("{CONFIG}{SIX_PLATFORM}")).unwrap();
    assert_eq!(
        config.workflows.ci,
        Some(CiWorkflow::RustCliNativeSixPlatform)
    );
    let source = Workflow::Ci.template(&config).unwrap();
    let mut six: Value = serde_saphyr::from_str(&source).unwrap();
    let matrix = &mut six["jobs"]["native"]["strategy"]["matrix"]["include"];
    assert_eq!(
        *matrix,
        json!([
            {"target": "x86_64-unknown-linux-musl", "runner": "ubuntu-24.04", "platform": "Linux", "arch": "x86_64", "timeout_minutes": 55},
            {"target": "aarch64-unknown-linux-musl", "runner": "ubuntu-24.04-arm", "platform": "Linux", "arch": "arm64", "timeout_minutes": 25},
            {"target": "x86_64-apple-darwin", "runner": "macos-15-intel", "platform": "Darwin", "arch": "x86_64", "timeout_minutes": 25},
            {"target": "aarch64-apple-darwin", "runner": "macos-26", "platform": "Darwin", "arch": "arm64", "timeout_minutes": 25},
            {"target": "x86_64-pc-windows-msvc", "runner": "windows-2025", "platform": "Windows", "arch": "x86_64", "timeout_minutes": 25},
            {"target": "aarch64-pc-windows-msvc", "runner": "windows-11-arm", "platform": "Windows", "arch": "arm64", "timeout_minutes": 25},
        ])
    );
    *matrix = old["jobs"]["native"]["strategy"]["matrix"]["include"].clone();
    assert_eq!(six, old);
}

#[test]
fn six_platform_macos_15_changes_only_the_darwin_arm_runner_bytes() {
    let standard = Config::parse(&format!("{CONFIG}{SIX_PLATFORM}")).unwrap();
    let macos_15 = Config::parse(&format!("{CONFIG}{SIX_PLATFORM_MACOS_15}")).unwrap();
    assert_eq!(
        macos_15.workflows.ci,
        Some(CiWorkflow::RustCliNativeSixPlatformMacos15)
    );
    let standard = Workflow::Ci.template(&standard).unwrap();
    let actual = Workflow::Ci.template(&macos_15).unwrap();
    let row = "          - target: aarch64-apple-darwin\n            runner: macos-26\n";
    assert_eq!(standard.matches(row).count(), 1);
    let expected = standard.replacen(row, &row.replace("macos-26", "macos-15"), 1);
    assert_eq!(actual, expected);
}

#[test]
fn six_platform_windows_cache_changes_only_the_native_cache_bytes() {
    let standard = Config::parse(&format!("{CONFIG}{SIX_PLATFORM_MACOS_15}")).unwrap();
    let windows_cache =
        Config::parse(&format!("{CONFIG}{SIX_PLATFORM_MACOS_15_WINDOWS_CACHE}")).unwrap();
    let standard = Workflow::Ci.template(&standard).unwrap();
    let actual = Workflow::Ci.template(&windows_cache).unwrap();
    let plain_cache = "          cache: cargo\n      - name: Prepare musl toolchain\n";
    let trusted_cache = concat!(
        "          cache: >-\n",
        "            ${{ matrix.target == 'x86_64-pc-windows-msvc' &&\n",
        "            (github.event_name == 'push' && github.ref == 'refs/heads/main' ||\n",
        "             github.event_name == 'pull_request' && github.base_ref == 'main') &&\n",
        "            'cargo cargo-target' || 'cargo' }}\n",
        "      - name: Prepare musl toolchain\n",
    );
    assert_eq!(standard.matches(plain_cache).count(), 1);
    assert_eq!(actual, standard.replacen(plain_cache, trusted_cache, 1));
}

#[test]
fn six_platform_ci_uses_the_shared_updater_and_drift_check() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::write(root.join("akros.toml"), format!("{CONFIG}{DECLARATION}")).unwrap();
    fs::create_dir(root.join(".akros")).unwrap();
    fs::write(
        root.join(PIN_PATH),
        "name: Fixture setup\nruns:\n  using: composite\n  steps:\n    - uses: nicodes/akros/actions/app@1111111111111111111111111111111111111111 # v1.0.0\n",
    )
    .unwrap();
    assert!(workflow::render_ci(root, &config()).unwrap());
    let path = root.join(CI);
    let target = Pin::from_release(&"2".repeat(40), ReleaseTag::parse("v1.1.0").unwrap()).unwrap();
    let render = |staged: &Path| {
        let config = Config::parse(&fs::read_to_string(staged.join("akros.toml"))?)?;
        workflow::render(staged, &config)?;
        Ok(())
    };
    let profiles: [(&str, &[&str]); 3] = [
        (
            SIX_PLATFORM,
            &["akros.toml", PIN_PATH, ".gitattributes", CI],
        ),
        (SIX_PLATFORM_MACOS_15, &["akros.toml", CI]),
        (SIX_PLATFORM_MACOS_15_WINDOWS_CACHE, &["akros.toml", CI]),
    ];
    for (declaration, paths) in profiles {
        let original = fs::read_to_string(&path).unwrap();
        let config = Config::parse(&format!("{CONFIG}{declaration}")).unwrap();
        assert_eq!(
            workflow::check_ci(root, &config).unwrap(),
            Some(workflow::Drift::Edited)
        );
        assert_eq!(
            workflow::update(root, &target, Some(declaration), false, render).unwrap(),
            paths
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(
            workflow::update(root, &target, Some(declaration), true, render).unwrap(),
            paths
        );
        assert_eq!(Pin::load(root).unwrap(), target);
        let updated = Config::parse(&fs::read_to_string(root.join("akros.toml")).unwrap()).unwrap();
        assert_eq!(updated.workflows.ci, config.workflows.ci);
        assert_eq!(workflow::check_ci(root, &config).unwrap(), None);
        assert!(
            workflow::update(root, &target, Some(declaration), true, render)
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        fs::read_to_string(root.join(".gitattributes")).unwrap(),
        "/.github/workflows/ci.yml text eol=lf\n"
    );
}

fn has_workflow_drift(root: &Path) -> bool {
    akros_check::check(root)
        .unwrap()
        .iter()
        .any(|finding| finding.rule == Rule::WorkflowDrift && finding.path == CI)
}

#[test]
fn native_ci_renders_deterministically_and_reports_drift() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let config = config();
    let authored = format!("{CONFIG}{DECLARATION}");
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    fs::write(root.join("akros.toml"), &authored).unwrap();
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    assert_eq!(
        workflow::check_ci(root, &config).unwrap(),
        Some(workflow::Drift::Missing)
    );
    assert!(has_workflow_drift(root));
    assert!(workflow::render_ci(root, &config).unwrap());
    let ci = root.join(CI);
    let rendered = fs::read_to_string(&ci).unwrap();
    assert_eq!(rendered, Workflow::Ci.template(&config).unwrap());
    assert!(!workflow::render_ci(root, &config).unwrap());
    assert_eq!(workflow::check_ci(root, &config).unwrap(), None);
    assert!(!has_workflow_drift(root));

    fs::write(&ci, rendered.replace('\n', "\r\n")).unwrap();
    assert_eq!(
        workflow::check_ci(root, &config).unwrap(),
        Some(workflow::Drift::Edited)
    );
    assert!(has_workflow_drift(root));

    let changed = rendered.replace("macos-15-intel", "macos-15");
    fs::write(&ci, &changed).unwrap();
    assert_eq!(
        workflow::check_ci(root, &config).unwrap(),
        Some(workflow::Drift::Edited)
    );
    assert!(has_workflow_drift(root));
    assert_eq!(fs::read_to_string(&ci).unwrap(), changed);
    assert!(workflow::render_ci(root, &config).unwrap());
    assert_eq!(fs::read_to_string(&ci).unwrap(), rendered);
    assert_eq!(
        fs::read_to_string(root.join("akros.toml")).unwrap(),
        authored
    );
}

#[test]
fn native_ci_refuses_a_different_recipe_or_a_nonregular_destination() {
    for declaration in [DECLARATION, SIX_PLATFORM, SIX_PLATFORM_MACOS_15] {
        for base in [
            "version = 1\nstack = 'rust-cli'\n".to_owned(),
            CONFIG.replace("rust-cli", "rust-package"),
        ] {
            let error = Config::parse(&format!("{base}{declaration}")).unwrap_err();
            assert!(error.to_string().contains("workflows.ci"));
            assert!(error.to_string().contains("version 2 rust-cli recipe"));
        }
    }
    let fixture = tempfile::tempdir().unwrap();
    let ci = fixture.path().join(CI);
    fs::create_dir_all(&ci).unwrap();
    assert!(workflow::check_ci(fixture.path(), &config()).is_err());
    assert!(workflow::render_ci(fixture.path(), &config()).is_err());
    assert!(ci.is_dir());
}
