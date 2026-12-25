use akros_config::{Config, Rule, proof::CI, read_yaml};
use akros_init::workflow::{Drift, Workflow, check_ci, render};
use serde_json::json;
use std::fs;
use std::process::Command;

const ROOT_RECIPE: &str = "version = 2\n[[recipes]]\nname = 'github-actions'\npath = '.'\n";
const DECLARATION: &str = "[workflows.ci]\nkind = 'website-check'\n";
const INLINE_DECLARATION: &str = "[workflows.ci]\nkind = 'website-check-inline'\n";

#[test]
fn website_ci_renders_and_checks_the_typed_profiles() {
    for (recipe, context, check_name, artifact) in [
        (
            "github-actions",
            "test",
            "Test",
            "artifact = 'tested-site'\n",
        ),
        ("typescript-website", "test", "Test", ""),
        ("typescript-website", "ci", "ci", ""),
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let config = format!(
            "{}{DECLARATION}context = '{context}'\n{artifact}",
            ROOT_RECIPE.replace("github-actions", recipe)
        );
        fs::write(root.join("akros.toml"), &config).unwrap();
        fs::write(
            root.join("package.json"),
            r#"{"name":"lantern","private":true}"#,
        )
        .unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );

        let declaration = Config::load(root).unwrap();
        assert_eq!(check_ci(root, &declaration).unwrap(), Some(Drift::Missing));
        assert_eq!(render(root, &declaration).unwrap(), [CI]);
        let bytes = fs::read(root.join(CI)).unwrap();
        let template = Workflow::Ci.template(&declaration).unwrap();
        assert_eq!(template.as_bytes(), bytes);
        assert_eq!(check_ci(root, &declaration).unwrap(), None);
        assert!(render(root, &declaration).unwrap().is_empty());
        assert_eq!(fs::read_to_string(root.join("akros.toml")).unwrap(), config);

        let ci = read_yaml(root, CI).unwrap();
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
        assert_eq!(inputs["source"]["required"], false);
        for input in ["source", "pr", "head"] {
            assert_eq!(inputs[input]["type"], "string");
        }
        assert_eq!(ci["jobs"].as_object().unwrap().len(), 1);
        let job = &ci["jobs"]["test"];
        let name = format!(
            "${{{{ github.event.pull_request.draft == true && 'Draft - {check_name}' || inputs.head != '' && 'Validate dependency merge' || '{check_name}' }}}}"
        );
        assert_eq!(job["name"], name);
        assert_eq!(job["if"], "github.event.pull_request.draft != true");
        assert_eq!(job["runs-on"], "ubuntu-24.04");
        assert_eq!(job["timeout-minutes"], 40);
        assert_eq!(job["permissions"], json!({"contents": "read"}));
        let steps = job["steps"].as_array().unwrap();
        assert_eq!(
            steps[1]["run"],
            "test \"$GITHUB_SHA\" = \"$AKROS_EXPECTED_SOURCE\""
        );
        assert_eq!(steps[2]["uses"], "./.akros");
        assert_eq!(steps[2]["with"]["task"], "prepare-merge");
        assert_eq!(steps[4]["run"], "mise run setup");
        assert_eq!(steps[5]["run"], "mise run check");
        if artifact.is_empty() {
            assert_eq!(steps.len(), 7);
        } else {
            assert_eq!(steps.len(), 8);
            assert_eq!(
                steps[6],
                json!({
                    "uses": "actions/upload-artifact@v7",
                    "with": {
                        "name": "tested-site-${{ github.sha }}",
                        "path": ".artifacts/dist/",
                        "include-hidden-files": true,
                        "if-no-files-found": "error",
                        "retention-days": 7
                    }
                })
            );
        }
        let proof = steps.last().unwrap();
        assert_eq!(proof["if"], "inputs.head != ''");
        assert_eq!(
            proof["env"]["AKROS_TREE"],
            "${{ steps.merge.outputs.tree }}"
        );

        let has_drift = || {
            akros_check::check(root)
                .unwrap()
                .iter()
                .any(|finding| finding.rule == Rule::WorkflowDrift && finding.path == CI)
        };
        assert!(!has_drift());
        let mut edited = bytes;
        edited.extend_from_slice(b"# edited\n");
        fs::write(root.join(CI), &edited).unwrap();
        assert_eq!(check_ci(root, &declaration).unwrap(), Some(Drift::Edited));
        assert!(has_drift());
        assert_eq!(fs::read(root.join(CI)).unwrap(), edited);
    }
}

#[test]
fn inline_website_ci_renders_and_reports_drift() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let config = Config::parse(&format!("{ROOT_RECIPE}{INLINE_DECLARATION}")).unwrap();
    assert_eq!(check_ci(root, &config).unwrap(), Some(Drift::Missing));
    assert_eq!(render(root, &config).unwrap(), [CI]);
    let path = root.join(CI);
    let source = fs::read_to_string(&path).unwrap();
    assert!(source.contains("test \"$GITHUB_ACTOR\" = 'github-actions[bot]'"));
    assert!(source.contains("      - run: mise run setup\n      - run: mise run check\n"));
    assert_eq!(check_ci(root, &config).unwrap(), None);
    assert!(render(root, &config).unwrap().is_empty());
    fs::write(
        &path,
        source.replace("    timeout-minutes: 40", "    timeout-minutes: 41"),
    )
    .unwrap();
    assert_eq!(check_ci(root, &config).unwrap(), Some(Drift::Edited));
}

#[test]
fn website_ci_rejects_unsupported_recipes_and_options() {
    for config in [
        format!("version = 1\nstack = 'github-actions'\n{DECLARATION}context = 'test'\n"),
        format!(
            "{}{DECLARATION}context = 'test'\n",
            ROOT_RECIPE.replace("path = '.'", "path = 'site'")
        ),
        format!(
            "{}{DECLARATION}context = 'test'\n",
            ROOT_RECIPE.replace("github-actions", "rust-cli")
        ),
        format!("{ROOT_RECIPE}{DECLARATION}"),
        format!("{ROOT_RECIPE}{DECLARATION}context = 'Test'\n"),
        format!("{ROOT_RECIPE}{DECLARATION}context = 'test'\nartifact = 'arbitrary'\n"),
        format!("{ROOT_RECIPE}{DECLARATION}context = 'test'\npath = 'docs'\n"),
        format!("{ROOT_RECIPE}[workflows]\nci = 'website-check'\n"),
        format!("{ROOT_RECIPE}{INLINE_DECLARATION}context = 'ci'\n"),
        format!("{ROOT_RECIPE}{INLINE_DECLARATION}artifact = 'tested-site'\n"),
    ] {
        let error = Config::parse(&config).unwrap_err();
        assert!(error.to_string().contains("workflows.ci"), "{error}");
    }
}
