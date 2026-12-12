use akros_config::{Config, MergeMode, Pin, ReleaseTag, Rule, Stack};
use std::path::Path;

const MINIMAL: &str = "version = 1\nstack = \"rust-cli\"\n";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn r_check_config_defaults_and_optional_policy() {
    let config = Config::parse(MINIMAL).unwrap();
    assert_eq!(config.stack, Stack::RustCli);
    assert_eq!(config.stack.as_str(), "rust-cli");
    assert_eq!(config.merge.mode, MergeMode::Auto);
    assert_eq!(config.merge.max_group_size, 10);
    assert!(config.merge.sensitive.is_empty());
    assert!(!config.check.blacksmith);

    let actions = Config::parse("version = 1\nstack = 'github-actions'").unwrap();
    assert_eq!(actions.stack, Stack::GithubActions);
    assert_eq!(actions.stack.as_str(), "github-actions");
    assert_eq!(
        actions.stack.required_workflows(actions.delivery),
        ["ci.yml", "release.yml", "merge.yml"]
    );

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/configured");
    let config = Config::load(&fixture).unwrap();
    assert_eq!(config.stack, Stack::GodotAddon);
    assert_eq!(config.merge.mode, MergeMode::Review);
    assert_eq!(config.merge.max_group_size, 20);
    assert_eq!(config.merge.required_checks, ["Format"]);
    assert!(config.check.blacksmith);
    assert_eq!(config.check.allow[0].rule, Rule::Runners);
}

#[test]
fn r_check_config_refuses_invalid_schema_and_policy() {
    let cases = [
        (
            "version = 1\nstack = 'rust-cli'\ndelivery = 'komizo'",
            "delivery",
        ),
        (
            "version = 1\nstack = 'godot-game'\ndelivery = 'unknown'",
            "delivery",
        ),
        ("stack = 'rust-cli'", "version"),
        ("version = 2\nstack = 'rust-cli'", "version"),
        ("version = 1\nstack = 'desktop'", "stack"),
        ("version = 1\nversion = 1\nstack = 'rust-cli'", "duplicate"),
        ("version = 1\nstack = 'rust-cli'\nextra = true", "extra"),
        (
            "version = 1\nstack = 'rust-cli'\n[merge]\nmax_group_szie = 5",
            "max_group_szie",
        ),
        (
            "version = 1\nstack = 'rust-cli'\n[merge]\nmode = 'other'",
            "merge.mode",
        ),
        (
            "version = 1\nstack = 'rust-cli'\n[merge]\nmax_group_size = 21",
            "merge.max_group_size",
        ),
        (
            "version = 1\nstack = 'rust-cli'\n[merge]\nrequired_checks = ['CI', 'CI']",
            "merge.required_checks[1]",
        ),
    ];
    for (input, message) in cases {
        let error = Config::parse(input).unwrap_err().to_string();
        assert!(error.contains(message), "expected {message:?} in {error:?}");
    }
}

#[test]
fn sdk_components_compose_and_refuse_conflicting_tool_versions() {
    let config = Config::parse(&format!(
        "{MINIMAL}stack_version = 1\ncomponents = ['node', 'bun', 'godot']\n\
         [tool_versions]\n'ubi:example/tool' = '2.4.6'\n"
    ))
    .unwrap();
    assert_eq!(
        config.managed_sdk_tools().collect::<Vec<_>>(),
        ["rust", "node", "bun", "github:godotengine/godot"]
    );
    assert_eq!(config.tool_versions["ubi:example/tool"], "2.4.6");
    for (declarations, field) in [
        ("components = ['node', 'node']", "components[1]"),
        ("components = ['unknown']", "components"),
        (
            "components = ['bun']\n[tool_versions]\nbun = '2.0'",
            "tool_versions.bun",
        ),
        (
            "stack_version = 1\n[tool_versions]\nrust = '2.0'",
            "tool_versions.rust",
        ),
        ("[tool_versions]\ncustom = 2", "tool_versions.custom"),
        ("[tool_versions]\ncustom = ' '", "tool_versions.custom"),
    ] {
        let error = Config::parse(&format!("{MINIMAL}{declarations}")).unwrap_err();
        assert!(error.to_string().contains(field), "{error}");
    }
}

#[test]
fn r_check_config_exemptions_require_known_rule_path_and_reason() {
    let cases = [
        ("C-UNKNOWN", "akros.toml", "use a fixture", "rule"),
        ("C-PRT", "akros.toml", "use a fixture", "cannot be exempted"),
        (
            "C-RUNNERS",
            "/etc/passwd",
            "use a fixture",
            "repository-relative",
        ),
        (
            "C-RUNNERS",
            "../other",
            "use a fixture",
            "repository-relative",
        ),
        ("C-RUNNERS", "akros.toml", " ", "written reason"),
    ];
    for (rule, path, reason, message) in cases {
        let input = format!(
            "{MINIMAL}[[check.allow]]\nrule = '{rule}'\npath = '{path}'\nreason = '{reason}'\n"
        );
        let error = Config::parse(&input).unwrap_err().to_string();
        assert!(error.contains(message), "expected {message:?} in {error:?}");
    }
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/missing-exemption");
    let error = Config::load(&fixture).unwrap_err().to_string();
    assert!(error.contains("check.allow[0].path"));
}

#[test]
fn r_check_pin_accepts_one_exact_action_with_a_release_tag() {
    let line = format!("    - uses: nicodes/akros/actions/app@{COMMIT}  # v0.0.2");
    let valid = format!("name: example\r\nruns:\r\n  steps:\r\n{line}\r\n");
    let pin = Pin::parse(&valid).unwrap();
    assert_eq!(pin.sha(), COMMIT);
    assert_eq!(pin.tag().as_str(), "v0.0.2");

    for invalid in [
        String::from("name: example"),
        format!("{line}\n{line}"),
        line.replace(COMMIT, "1234567"),
        line.replace(" # v0.0.2", ""),
        line.replace("/actions/app", "/actions/other"),
        line.replace("v0.0.2", "v0.01.2"),
        format!("description: |\n{line}\nruns:\n  steps: []"),
    ] {
        assert!(Pin::parse(&invalid).is_err(), "accepted {invalid:?}");
    }
}

#[test]
fn r_check_struct_workflow_yaml_keeps_on_and_refuses_duplicate_keys() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/configured");
    let workflow = akros_config::read_yaml(&root, "workflow.yml").unwrap();
    assert!(workflow["on"]["pull_request"].is_object());
    let error = akros_config::read_yaml(&root, "duplicate.yml").unwrap_err();
    assert!(error.to_string().contains("duplicate.yml"));
    assert!(
        akros_config::read_toml(&root, "akros.toml")
            .unwrap()
            .get("merge")
            .is_some()
    );
    assert!(akros_config::read_yaml(&root, "../configured/workflow.yml").is_err());
}

#[test]
fn r_setup_verify_release_tags_accept_only_supported_versions() {
    for tag in ["v0.0.1", "v0.10.0", "v0.12.34", "v1.0.0"] {
        assert_eq!(ReleaseTag::parse(tag).unwrap().as_str(), tag);
    }
    for tag in [
        "v0.1",
        "v0.1.",
        "v0.00.1",
        "v0.1.2.0",
        "0.1.2",
        "v0.1.2-rc.1",
        "v0.1.2+other",
    ] {
        assert!(ReleaseTag::parse(tag).is_err(), "accepted {tag:?}");
    }
}
