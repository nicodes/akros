use akros_config::{Pin, ReleaseTag, Stack};
use std::fs;
use std::process::Command;
use tempfile::tempdir;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn pin() -> Pin {
    Pin::from_release(SHA, ReleaseTag::parse("v0.0.1").unwrap()).unwrap()
}

#[test]
fn r_stack_rust_cli_scaffold_matches_the_checker() {
    let fixture = tempdir().unwrap();
    let root = fixture.path();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    fs::create_dir(root.join("tests")).unwrap();
    fs::write(root.join("tests/smoke.txt"), "Example app test\n").unwrap();
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    let written = akros_init::initialize(root, Stack::RustCli, None, &pin(), false).unwrap();
    assert_eq!(written.len(), 8);
    fs::write(
        root.join("mise.lock"),
        r#"[[tools.gh]]
version = "2.83.0"
[[tools.rust]]
version = "1.94.0"
[[tools."aqua:rustsec/rustsec/cargo-audit"]]
version = "0.23.0"
[[tools.gitleaks]]
version = "8.30.1"
"#,
    )
    .unwrap();
    let findings = akros_check::check(root).unwrap();
    assert!(findings.is_empty(), "{findings:#?}");
    assert_eq!(Pin::load(root).unwrap(), pin());
    let merge_workflow: serde_json::Value = serde_saphyr::from_str(
        &fs::read_to_string(root.join(".github/workflows/merge.yml")).unwrap(),
    )
    .unwrap();
    let merge_condition = merge_workflow["jobs"]["merge"]["if"].as_str().unwrap();
    assert!(merge_condition.contains("github.event.workflow_run.conclusion != 'skipped' &&"));
    let command = Command::new("actionlint")
        .current_dir(root)
        .env("MISE_TRUSTED_CONFIG_PATHS", root)
        .status();
    if std::env::var_os("CI").is_some() {
        assert!(command.unwrap().success());
    } else if let Ok(status) = command {
        assert!(status.success());
    }
}

#[test]
fn validation_and_publication_have_separate_cache_access() {
    let ci: serde_json::Value = serde_saphyr::from_str(include_str!(
        "../../../templates/rust-cli/.github/workflows/ci.yml"
    ))
    .unwrap();
    let release: serde_json::Value = serde_saphyr::from_str(include_str!(
        "../../../templates/rust-cli/.github/workflows/release.yml"
    ))
    .unwrap();
    assert_eq!(ci["cache-mode"], "read");
    assert_eq!(release["cache-mode"], "none");
    let recipe: serde_json::Value =
        serde_saphyr::from_str(&include_str!("../src/recipe-ci.yml").replace("@CARGO_CACHE@", ""))
            .unwrap();
    for workflow in [&ci, &recipe] {
        assert_eq!(workflow["cache-mode"], "read");
        let jobs = workflow["jobs"].as_object().unwrap();
        let main = &jobs["test-main"];
        assert_eq!(main["cache-mode"], "write");
        let trusted = "github.ref == 'refs/heads/main' && (github.event_name == 'push' || \
                       github.event_name == 'workflow_dispatch' && inputs.head == '')";
        assert_eq!(main["if"], trusted);
        assert_eq!(main["name"], "Main - Test");
        let test = &jobs["test"];
        // Every event of a ready pull request runs the full test, and a label starts no run.
        assert_eq!(
            test["if"],
            format!("${{{{ !({trusted}) && github.event.pull_request.draft != true }}}}")
        );
        assert_eq!(
            workflow["on"]["pull_request"]["types"],
            serde_json::json!(["opened", "synchronize", "reopened", "ready_for_review"])
        );
        assert_eq!(jobs.len(), 2);
        for key in ["runs-on", "timeout-minutes", "steps"] {
            assert_eq!(main[key], test[key], "{key}");
        }
        assert!(
            main["steps"]
                .as_array()
                .is_some_and(|steps| steps.len() > 3)
        );
        for (name, job) in jobs {
            if name != "test-main" {
                assert!(job.get("cache-mode").is_none(), "{name}");
            }
        }
    }

    let composite: serde_json::Value =
        serde_saphyr::from_str(include_str!("../../../actions/app/action.yml")).unwrap();
    let steps = composite["runs"]["steps"].as_array().unwrap();
    let step = |id: &str| steps.iter().find(|step| step["id"] == id).unwrap();
    let access = step("cache");
    assert_eq!(access["if"], "inputs.task == 'setup'");
    assert_eq!(
        access["run"],
        "bash \"$GITHUB_ACTION_PATH/caches.sh\" access"
    );
    for (name, value) in [
        ("AKROS_CACHE", "${{ inputs.cache }}"),
        ("AKROS_EVENT", "${{ github.event_name }}"),
        ("AKROS_REF", "${{ github.ref }}"),
        ("AKROS_WORKFLOW_REF", "${{ github.workflow_ref }}"),
        ("AKROS_JOB_WORKFLOW_REF", "${{ job.workflow_ref }}"),
        ("AKROS_DISPATCH_HEAD", "${{ github.event.inputs.head }}"),
        ("AKROS_REPOSITORY", "${{ github.repository }}"),
        ("BASH_ENV", ""),
    ] {
        assert_eq!(access["env"][name], value);
    }
    let target = step("target");
    assert_eq!(
        target["if"],
        "steps.cache.outputs.cargo-target == 'true' && steps.cache.outputs.mode != 'none'"
    );
    assert_eq!(
        target["run"],
        "bash \"$GITHUB_ACTION_PATH/caches.sh\" target"
    );
    assert_eq!(target["env"]["BASH_ENV"], "");

    let tools = steps
        .iter()
        .find(|step| {
            step["uses"]
                .as_str()
                .is_some_and(|action| action.starts_with("jdx/mise-action@"))
        })
        .unwrap();
    assert_eq!(tools["if"], "inputs.task == 'setup'");
    assert_eq!(
        tools["with"]["cache"],
        "${{ steps.cache.outputs.tools == 'true' && steps.cache.outputs.mode != 'none' }}"
    );
    assert_eq!(
        tools["with"]["cache_save"],
        "${{ steps.cache.outputs.tools == 'true' && steps.cache.outputs.mode == 'write' }}"
    );
    assert_eq!(tools["with"]["cache_key_prefix"], "akros-ci-mise-v1");
    assert!(tools["with"]["cache_key"].is_null());
    assert!(tools["with"]["cache_save_post"].is_null());

    let cache_steps: Vec<_> = steps
        .iter()
        .filter(|step| {
            step["uses"]
                .as_str()
                .is_some_and(|action| action.starts_with("actions/cache"))
        })
        .collect();
    // A step that can save must restore only its exact key, or a trusted save could
    // re-publish an older entry under the new key.
    for step in &cache_steps {
        if step["uses"] != "actions/cache/restore@v6" {
            assert_eq!(step["uses"], "actions/cache@v6");
            assert!(step["with"]["restore-keys"].is_null(), "{step}");
        }
    }
    let [downloads, downloads_restore, outputs, outputs_restore] = cache_steps.as_slice() else {
        panic!("expected separate save and restore steps for each Cargo cache");
    };
    let lock = "${{ hashFiles('mise.lock', '**/Cargo.lock') }}";
    for (save, restore, selection, prefix) in [
        (
            downloads,
            downloads_restore,
            "cargo",
            "akros-ci-cargo-v2-${{ runner.os }}-${{ runner.arch }}-",
        ),
        (
            outputs,
            outputs_restore,
            "cargo-target",
            "akros-ci-cargo-target-v1-${{ runner.os }}-${{ runner.arch }}-\
             ${{ steps.target.outputs.image }}-${{ steps.target.outputs.toolchain }}-",
        ),
    ] {
        assert_eq!(save["uses"], "actions/cache@v6");
        assert_eq!(restore["uses"], "actions/cache/restore@v6");
        let selected = format!("steps.cache.outputs.{selection} == 'true' && ");
        assert_eq!(
            save["if"],
            format!("{selected}steps.cache.outputs.mode == 'write'")
        );
        assert_eq!(
            restore["if"],
            format!("{selected}steps.cache.outputs.mode == 'read'")
        );
        assert_eq!(save["with"]["key"], format!("{prefix}{lock}"));
        assert_eq!(restore["with"]["key"], save["with"]["key"]);
        assert_eq!(restore["with"]["restore-keys"], prefix);
        assert_eq!(restore["with"]["path"], save["with"]["path"]);
    }
    assert_eq!(outputs["with"]["path"], "${{ steps.target.outputs.path }}");
}

#[test]
fn native_rust_setup_is_opt_in() {
    let action: serde_json::Value =
        serde_saphyr::from_str(include_str!("../../../actions/app/action.yml")).unwrap();
    assert_eq!(action["inputs"]["native-rust-target"]["default"], "");
    assert_eq!(action["inputs"]["task"]["default"], "setup");
    let steps = action["runs"]["steps"].as_array().unwrap();
    let native = steps
        .iter()
        .find(|step| step["name"] == "Prepare native Rust toolchain")
        .unwrap();
    assert_eq!(
        native["if"],
        "inputs.task == 'setup' && inputs.native-rust-target != ''"
    );
    assert_eq!(native["shell"], "bash");
    assert_eq!(
        native["env"]["AKROS_RUST_TARGET"],
        "${{ inputs.native-rust-target }}"
    );
    assert_eq!(
        native["run"],
        "bash \"$GITHUB_ACTION_PATH/native-rust.sh\" \"$AKROS_RUST_TARGET\""
    );
}

#[test]
fn recipe_validation_prepares_dependency_merges_through_the_pinned_action() {
    let template = include_str!("../src/recipe-ci.yml").replace("@CARGO_CACHE@", "");
    let workflow: serde_json::Value = serde_saphyr::from_str(&template).unwrap();
    let wrapper: serde_json::Value = serde_saphyr::from_str(include_str!(
        "../../../templates/rust-cli/.akros/action.yml"
    ))
    .unwrap();
    let action: serde_json::Value =
        serde_saphyr::from_str(include_str!("../../../actions/app/action.yml")).unwrap();

    let steps = workflow["jobs"]["test"]["steps"].as_array().unwrap();
    let preparation = steps.iter().find(|step| step["id"] == "merge").unwrap();
    assert_eq!(preparation["uses"], "./.akros");
    assert_eq!(preparation["with"]["task"], "prepare-merge");
    assert_eq!(preparation["env"]["AKROS_BASE"], "${{ inputs.source }}");
    assert_eq!(preparation["env"]["AKROS_HEAD"], "${{ inputs.head }}");
    let checkout_verification = steps.last().unwrap();
    assert_eq!(
        checkout_verification["env"]["AKROS_TREE"],
        "${{ steps.merge.outputs.tree }}"
    );
    for (name, command) in [
        ("Check", "akros check"),
        ("Setup", "mise run setup"),
        ("Build", "mise run build"),
        ("Test", "mise run test"),
    ] {
        assert!(
            steps
                .iter()
                .any(|step| step["name"] == name && step["run"] == command)
        );
    }

    assert_eq!(wrapper["runs"]["steps"][0]["id"], "app");
    assert_eq!(
        wrapper["outputs"]["tree"]["value"],
        "${{ steps.app.outputs.tree }}"
    );
    assert_eq!(
        action["outputs"]["tree"]["value"],
        "${{ steps.merge.outputs.tree }}"
    );
    let action_steps = action["runs"]["steps"].as_array().unwrap();
    let merge = action_steps
        .iter()
        .find(|step| step["id"] == "merge")
        .unwrap();
    assert_eq!(merge["if"], "inputs.task == 'prepare-merge'");
    let bootstrap = action_steps
        .iter()
        .find(|step| step["name"] == "Install the pinned Akros binary")
        .unwrap();
    assert_eq!(bootstrap["if"], "inputs.task != 'prepare-merge'");
}

#[test]
fn rendered_scaffolds_cover_all_enrolled_stacks() {
    use akros_config::Delivery::Komizo;
    for (stack, delivery) in [
        (Stack::GodotGame, None),
        (Stack::GodotAddon, None),
        (Stack::ReactNative, None),
        (Stack::GithubActions, None),
        (Stack::GodotGame, Some(Komizo)),
        (Stack::ReactNative, Some(Komizo)),
    ] {
        let fixture = tempdir().unwrap();
        let root = fixture.path();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        fs::create_dir(root.join("tests")).unwrap();
        fs::write(root.join("tests/smoke.txt"), "Example test fixture\n").unwrap();
        if stack == Stack::ReactNative {
            fs::create_dir(root.join("app")).unwrap();
            fs::write(root.join("app/package.json"), "{}\n").unwrap();
            fs::write(root.join("app/bun.lock"), "{}\n").unwrap();
        }
        akros_init::initialize(root, stack, delivery, &pin(), false).unwrap();
        assert_eq!(akros_config::Config::load(root).unwrap().delivery, delivery);
        for name in ["deploy.yml", "ops.yml"] {
            let path = format!(".github/workflows/{name}");
            assert_eq!(root.join(&path).exists(), delivery.is_some());
            assert_eq!(
                akros_init::template(stack, delivery, &path, &pin()).is_ok(),
                delivery.is_some()
            );
        }
        assert_eq!(
            akros_config::Config::load(root).unwrap().stack_version,
            Some(1)
        );
        let mise = akros_config::read_toml(root, "mise.toml").unwrap();
        let komizo = mise["tools"].get("github:nicodes/komizo");
        if delivery.is_some() {
            assert!(akros_init::initialize(root, stack, None, &pin(), true).is_err());
            let tool = komizo.unwrap();
            assert_eq!(tool["version"].as_str(), Some("v0.8.0"));
            assert_eq!(tool["matching"].as_str(), Some("komizo_"));
            let deploy = fs::read_to_string(root.join(".github/workflows/deploy.yml")).unwrap();
            assert!(deploy.contains("komizo packet build deploy/packet.toml"));
        } else {
            assert!(komizo.is_none());
        }
        let mut locks = String::new();
        for (name, spec) in mise["tools"].as_table().unwrap() {
            let version = spec
                .as_str()
                .or_else(|| spec.get("version").and_then(toml::Value::as_str))
                .unwrap();
            locks.push_str(&format!("[[tools.{name:?}]]\nversion = {version:?}\n"));
        }
        fs::write(root.join("mise.lock"), locks).unwrap();
        let findings = akros_check::check(root).unwrap();
        assert!(findings.is_empty(), "{}: {findings:#?}", stack.as_str());
    }
}

#[test]
fn r_stack_rust_cli_init_preserves_existing_mise_and_refuses_collisions() {
    let fixture = tempdir().unwrap();
    let root = fixture.path();
    fs::write(
        root.join("mise.toml"),
        r#"# App-owned comment
[tools]
rust = "1.90.0"
[tasks.build]
description = "App-specific build"
run = "./build.sh"
[settings.task]
output = "prefix"
"#,
    )
    .unwrap();
    fs::create_dir(root.join(".github")).unwrap();
    let existing = root.join(".github/dependabot.yml");
    fs::write(&existing, "example: unchanged\n").unwrap();

    assert!(akros_init::initialize(root, Stack::RustCli, None, &pin(), false).is_err());
    assert!(!root.join("akros.toml").exists());
    assert_eq!(
        fs::read_to_string(&existing).unwrap(),
        "example: unchanged\n"
    );

    akros_init::initialize(root, Stack::RustCli, None, &pin(), true).unwrap();
    let mise = fs::read_to_string(root.join("mise.toml")).unwrap();
    for snippet in [
        "# App-owned comment",
        "rust = \"1.90.0\"",
        "./build.sh",
        "output = \"prefix\"",
        "run_auto_install = false",
    ] {
        assert!(mise.contains(snippet), "missing {snippet} in {mise}");
    }
    // Only .akros/action.yml has the version of Akros.
    assert!(!mise.contains("github:nicodes/akros\" ="), "{mise}");
}

#[test]
fn composed_recipes_share_workflows_and_tools_and_pass_repository_checks() {
    let fixture = tempdir().unwrap();
    let root = fixture.path();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    for path in [
        "backend",
        "frontend",
        "packages/ui",
        "games/demo/addons/sample",
        "tests",
    ] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    for (path, contents) in [
        (
            "backend/Cargo.toml",
            "[package]\nname = 'example'\nversion = '0.1.0'\n",
        ),
        ("backend/Cargo.lock", "version = 4\n"),
        ("frontend/package.json", "{}"),
        ("frontend/bun.lock", "{}"),
        ("packages/ui/package.json", "{}"),
        ("packages/ui/bun.lock", "{}"),
        ("games/demo/project.godot", "config_version = 5\n"),
        ("games/demo/addons/sample/plugin.cfg", "[plugin]\n"),
        ("tests/actions.sh", "bash -n tests/actions.sh\n"),
    ] {
        fs::write(root.join(path), contents).unwrap();
    }
    let recipes: Vec<_> = [
        "rust-backend:backend",
        "typescript-frontend:frontend",
        "typescript-package:packages/ui",
        "godot-addon:games/demo/addons/sample",
        "github-actions",
    ]
    .into_iter()
    .map(|spec| akros_init::parse_recipe_spec(spec).unwrap())
    .collect();
    let delivery = Some(akros_config::Delivery::Komizo);
    let pin = Pin::from_release(SHA, ReleaseTag::parse("v0.7.0").unwrap()).unwrap();
    let written = akros_init::initialize_recipes(root, &recipes, delivery, &pin, false).unwrap();
    assert_eq!(written.len(), 9);
    let config = akros_config::Config::load(root).unwrap();
    assert_eq!(config.version, 2);
    assert_eq!(config.recipes, recipes);
    assert_eq!(config.merge.required_checks, ["Test"]);
    assert_eq!(Pin::load(root).unwrap(), pin);

    let mise = akros_config::read_toml(root, "mise.toml").unwrap();
    let build = mise["tasks"]["build"]["run"].as_array().unwrap();
    assert_eq!(build.len(), recipes.len());
    assert_eq!(build[2]["task"].as_str(), Some("recipe:packages.ui:build"));
    let scoped = &mise["tasks"]["recipe:packages.ui:test"]["run"];
    assert_eq!(scoped.as_array().unwrap().len(), 2);
    assert_eq!(
        scoped[1]["task"].as_str(),
        Some("recipe:packages.ui:test:unit")
    );
    assert_eq!(
        mise["tasks"]["recipe:frontend:build"]["dir"].as_str(),
        Some("frontend")
    );
    assert_eq!(mise["tools"]["bun"].as_str(), Some("1.4.1"));
    assert_eq!(
        mise["tasks"]["test:security"]["run"].as_str(),
        Some(
            "akros recipe security --all-sizes --cargo 'backend' --bun 'frontend' --bun 'packages/ui'"
        )
    );
    let addon_build = mise["tasks"]["recipe:games.demo.addons.sample:build"]["run"]
        .as_str()
        .unwrap();
    assert!(addon_build.contains("test -f 'plugin.cfg'"));
    assert!(addon_build.contains("../../."));
    let mut locks = String::new();
    for (name, spec) in mise["tools"].as_table().unwrap() {
        let version = spec
            .as_str()
            .or_else(|| spec.get("version").and_then(toml::Value::as_str))
            .unwrap();
        locks.push_str(&format!("[[tools.{name:?}]]\nversion = {version:?}\n"));
    }
    fs::write(root.join("mise.lock"), locks).unwrap();
    let findings = akros_check::check(root).unwrap();
    assert!(findings.is_empty(), "{findings:#?}");
    let command = Command::new("actionlint")
        .current_dir(root)
        .env("MISE_TRUSTED_CONFIG_PATHS", root)
        .status();
    if std::env::var_os("CI").is_some() {
        assert!(command.unwrap().success());
    } else if let Ok(status) = command {
        assert!(status.success());
    }
}

#[test]
fn recipes_refuse_unsafe_paths_and_leave_authored_tasks_in_place() {
    for spec in [
        "unknown",
        "rust-cli:",
        "rust-cli:../outside",
        "rust-cli:src//tools",
    ] {
        assert!(akros_init::parse_recipe_spec(spec).is_err(), "{spec}");
    }
    let fixture = tempdir().unwrap();
    let root = fixture.path();
    let recipes = [akros_init::parse_recipe_spec("github-actions").unwrap()];
    let pin = Pin::from_release(SHA, ReleaseTag::parse("v0.7.0").unwrap()).unwrap();
    let source = r#"# Owned by the repository.
[tasks.build]
description = "Build the action distribution"
run = "./scripts/build-action"
[tasks.test]
description = "Run the existing test groups"
depends = ["test:lint", "test:unit", "test:security"]
"#;
    fs::write(root.join("mise.toml"), source).unwrap();
    akros_init::initialize_recipes(root, &recipes, None, &pin, false).unwrap();
    let config = akros_config::Config::load(root).unwrap();
    assert_eq!(config.stack_version, None);
    let mise = fs::read_to_string(root.join("mise.toml")).unwrap();
    assert!(mise.contains(source));
    assert!(mise.contains("recipe:github-actions:build"));
    assert!(akros_init::initialize_recipes(root, &recipes, None, &pin, false).is_err());
}

#[test]
fn every_recipe_generates_accepted_ci() {
    for name in [
        "rust-backend",
        "rust-cli",
        "rust-package",
        "typescript-frontend",
        "typescript-website",
        "typescript-package",
        "react-native-app",
        "react-native-package",
        "godot-app",
        "godot-addon",
        "github-actions",
    ] {
        let fixture = tempdir().unwrap();
        let root = fixture.path();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        let recipes = [akros_init::parse_recipe_spec(name).unwrap()];
        if let Some(manifest) = recipes[0].manifest() {
            let contents = if manifest == "package.json" { "{}" } else { "" };
            fs::write(root.join(manifest), contents).unwrap();
        }
        akros_init::initialize_recipes(root, &recipes, None, &pin(), false).unwrap();
        let findings: Vec<_> = akros_check::check(root)
            .unwrap()
            .into_iter()
            .filter(|finding| finding.path == ".github/workflows/ci.yml")
            .collect();
        assert!(findings.is_empty(), "{name}: {findings:#?}");
    }
}
