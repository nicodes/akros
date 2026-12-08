use super::render::{
    insert, json_strings, paths, render_config, render_dependabot, section, set_task, shell,
    supported, timeout, token,
};
use super::{
    DEPENDABOT, Pin, Result, Stack, boolean, read_yaml, relative, remove_generated, strings, text,
};
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use toml::Table;
use toml_edit::{Array, DocumentMut, InlineTable, Item, value};

const RELEASE: &str =
    include_str!("../../../../templates/godot-addon/.github/workflows/release.yml");
const REGISTRY_RETRY: &str = include_str!("../../../../templates/godot-addon/retry.yml.in");
const REGISTRY_RETRY_SHA: &str = "8ba1115d581b1cd154aa1c7ad8c8e22cd3b2910e";
const RETRY_INPUTS: &str = "      retry-tag:\n        description: Existing release tag for a registry retry\n        type: string\n        default: ''\n      retry-sha256:\n        description: Exact SHA-256 of the existing release ZIP\n        type: string\n        default: ''\n";

pub(super) fn render(
    root: &Path,
    manifest: &Table,
    plan: &Json,
    pin: &Pin,
) -> Result<BTreeMap<&'static str, String>> {
    supported(
        manifest,
        &[
            "version",
            "recipe",
            "ci",
            "package",
            "lint",
            "format",
            "clean",
            "tests",
            "components",
            "artifacts",
            "publication",
        ],
        "manifest",
    )?;
    let package = section(manifest, "package")?;
    supported(
        package,
        &["archive", "script_uids", "embedded_manifest"],
        "package",
    )?;
    if boolean(package, "embedded_manifest")? == Some(true) {
        return Err(
            "The flat add-on converter requires a package without embedded provenance".into(),
        );
    }
    let archive = text(package, "archive")?.ok_or("Expected the add-on ZIP path")?;
    let name = archive
        .strip_prefix("dist/")
        .and_then(|path| path.strip_suffix(".zip"))
        .ok_or("Expected an add-on archive at dist/@owner_package.zip")?;
    let (owner, package_name) = name
        .strip_prefix('@')
        .and_then(|name| name.split_once('_'))
        .ok_or("Expected an add-on archive at dist/@owner_package.zip")?;
    if name.len() > 120 || !token(owner) || !token(package_name) {
        return Err("Invalid add-on archive name".into());
    }
    let publication = section(manifest, "publication")?;
    supported(
        publication,
        &[
            "tag_prefix",
            "initial",
            "validation_timeout",
            "publish_timeout",
            "mode",
            "registry_auth",
            "retry",
            "resume",
            "environment",
            "assets",
            "evidence_assets",
        ],
        "publication",
    )?;
    let initial_version = match text(publication, "initial")?.unwrap_or("first") {
        "first" => "--first 0.0.1",
        "bump" => "--baseline 0.0.0",
        _ => return Err("Invalid initial add-on version policy".into()),
    };
    let mode = text(publication, "mode")?.unwrap_or("bump");
    let (version_inputs, bump_env, plan_mode) = match mode {
        "bump" => (
            "      bump:\n        description: Version increment matching the add-on plugin version\n        type: choice\n        default: patch\n        options: [patch, minor, major]\n",
            "        env:\n          BUMP: ${{ inputs.bump }}\n",
            format!("{initial_version} --bump \"$BUMP\""),
        ),
        "plugin" => ("", "", "--mode plugin".to_owned()),
        _ => return Err("Unsupported add-on release mode".into()),
    };
    if text(publication, "registry_auth")?.unwrap_or("api-key") != "api-key" {
        return Err("Add-on conversion requires a registry API key".into());
    }
    let resume = publication.get("resume").map_or(Ok(false), |value| {
        value.as_bool().ok_or("Add-on resume must be boolean")
    })?;
    let prefix = text(publication, "tag_prefix")?.unwrap_or("v");
    if !token(prefix) || !prefix.ends_with('v') {
        return Err("Invalid add-on tag prefix".into());
    }
    let validation_timeout = timeout(publication, "validation_timeout", 20)?;
    let publish_timeout = timeout(publication, "publish_timeout", 10)?;
    check_registry_workflow(root)?;
    let environment = text(publication, "environment")?.unwrap_or_default();
    let environment = if environment.is_empty() {
        String::new()
    } else if environment.len() <= 64 && token(environment) {
        format!("    environment: '{}'", environment)
    } else {
        return Err("Expected a literal release environment name".into());
    };
    let assets = if publication.contains_key("assets") {
        strings(publication, "assets")?
    } else {
        vec!["archive", "checksum"]
    };
    if !assets.contains(&"archive")
        || assets
            .iter()
            .any(|name| !matches!(*name, "archive" | "checksum"))
        || assets
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != assets.len()
    {
        return Err("Flat add-on release assets must select the ZIP and optional checksum".into());
    }
    let evidence = strings(publication, "evidence_assets")?;
    if manifest.contains_key("artifacts") {
        let artifacts = section(manifest, "artifacts")?;
        supported(artifacts, &["evidence_paths"], "artifacts")?;
        if strings(artifacts, "evidence_paths")?
            .iter()
            .any(|name| !evidence.contains(name))
        {
            return Err(
                "The converter requires a release role for each declared evidence file".into(),
            );
        }
    }
    let mut names = Vec::new();
    for path in &evidence {
        let name = path
            .strip_prefix("dist/")
            .ok_or("Release evidence must be in dist")?;
        if !token(name) || name == "checksums.txt" || names.contains(&name) {
            return Err("Release evidence must have distinct safe basenames".into());
        }
        names.push(name);
    }
    if names.len() > 32 {
        return Err("An add-on release can have at most 32 evidence files".into());
    }
    let mut publish_args = String::new();
    let mut files = evidence;
    let mut checksum_step = String::new();
    let checksum = format!("{archive}.sha256");
    if assets.contains(&"checksum") {
        checksum_step = format!("      - run: cp -- dist/checksums.txt {}", shell(&checksum));
        publish_args.push_str(" --addon-checksum true");
        files.push(&checksum);
    }
    if !names.is_empty() {
        publish_args.push_str(&format!(" --evidence-assets {}", shell(&names.join(","))));
    }
    let release_files = files
        .iter()
        .map(|name| format!("            {name}"))
        .collect::<Vec<_>>()
        .join("\n");

    let ci = section(manifest, "ci")?;
    supported(ci, &["single_job", "timeout_minutes"], "ci")?;
    if boolean(ci, "single_job")? != Some(true) {
        return Err("The flat add-on converter requires a single CI job".into());
    }
    let ci_timeout = timeout(ci, "timeout_minutes", 45)?;
    let legacy_ci = read_yaml(root, ".github/workflows/build-and-test.yml")?;
    let mut ci = crate::template(Stack::RustCli, ".github/workflows/ci.yml", pin)?
        .replace(
            "timeout-minutes: 45",
            &format!("timeout-minutes: {ci_timeout}"),
        )
        .replace("'Draft - Test'", "'Draft - Build and test'")
        .replace("|| 'Test'", "|| 'Build and test'")
        .replace(
            "      - uses: ./.akros\n        with:\n          cache: cargo\n",
            "      - uses: ./.akros\n",
        );
    if legacy_ci["on"]["merge_group"].is_object() {
        ci = ci.replace(
            "  push:\n",
            "  merge_group:\n    types: [checks_requested]\n  push:\n",
        );
    }
    let retry = boolean(publication, "retry")?.unwrap_or(false);
    let retry_inputs = if retry { RETRY_INPUTS } else { "" };
    let release_inputs = if version_inputs.is_empty() && retry_inputs.is_empty() {
        String::new()
    } else {
        format!("    inputs:\n{version_inputs}{retry_inputs}")
    };
    let release = RELEASE
        .replace("@RELEASE_INPUTS@", release_inputs.trim_end_matches('\n'))
        .replace(
            "@RETRY_GUARD@",
            if retry {
                " && inputs['retry-tag'] == '' && inputs['retry-sha256'] == ''"
            } else {
                ""
            },
        )
        .replace("@RETRY_JOB@", if retry { REGISTRY_RETRY } else { "" })
        .replace("@REGISTRY_RETRY_SHA@", REGISTRY_RETRY_SHA)
        .replace("@PUBLICATION_ENV@", &environment)
        .replace("@ADDON_COMPANION_STEP@", &checksum_step)
        .replace("@ADDON_RELEASE_FILES@", &release_files)
        .replace("@ADDON_PUBLISH_ARGS@", &publish_args)
        .replace("@TAG_PREFIX@", prefix)
        .replace("@BUMP_ENV@", bump_env)
        .replace("@PLAN_MODE@", &plan_mode)
        .replace("@ADDON_RESUME@", if resume { " --resume true" } else { "" })
        .replace(
            "@PUBLISH_FETCH@",
            if resume {
                "          fetch-depth: 0\n"
            } else {
                ""
            },
        )
        .replace("@VALIDATION_TIMEOUT@", &validation_timeout.to_string())
        .replace("@PUBLISH_TIMEOUT@", &publish_timeout.to_string())
        .replace("@ADDON_ARCHIVE@", archive)
        .replace("@ADDON_NAME@", name);
    let release = format!("{}\n", release.trim_end());
    let mise = render_mise(
        root,
        manifest,
        plan,
        pin,
        archive,
        name,
        boolean(package, "script_uids")?.unwrap_or(false),
    )?;
    Ok(BTreeMap::from([
        ("akros.toml", render_config(plan, Stack::GodotAddon)?),
        ("mise.toml", mise),
        (
            ".akros/action.yml",
            crate::template(Stack::RustCli, ".akros/action.yml", pin)?,
        ),
        (
            DEPENDABOT,
            render_dependabot(root, pin, Stack::GodotAddon, plan)?,
        ),
        (".github/workflows/ci.yml", ci),
        (
            ".github/workflows/merge.yml",
            crate::template(Stack::RustCli, ".github/workflows/merge.yml", pin)?,
        ),
        (".github/workflows/release.yml", release),
    ]))
}

fn check_registry_workflow(root: &Path) -> Result<()> {
    let workflow = read_yaml(root, ".github/workflows/release.yml")?;
    let job = &workflow["jobs"]["release"];
    if !job["uses"].as_str().is_some_and(|action| {
        action.starts_with("nicodes/cookbook/.github/workflows/release-addon-api-key.yml@")
    }) || job["secrets"]["gdam-key"] != "${{ secrets.GDAM_API_KEY }}"
        || job["secrets"]
            .as_object()
            .is_none_or(|secrets| secrets.len() != 1)
    {
        return Err("Could not preserve the add-on's registry publication authority".into());
    }
    Ok(())
}

fn render_mise(
    root: &Path,
    manifest: &Table,
    plan: &Json,
    pin: &Pin,
    archive: &str,
    name: &str,
    uids: bool,
) -> Result<String> {
    let original = fs::read_to_string(root.join("mise.toml"))?;
    let keep = remove_generated(&original, "TASKS")?;
    if original == keep {
        return Err("Expected the existing generated Cookbook Mise task block".into());
    }
    let mut mise: DocumentMut = keep.parse()?;
    let version = mise["env"]["GODOT_VERSION"]
        .as_str()
        .ok_or("Missing pinned Godot version")?
        .to_owned();
    if version.split('.').count() != 3
        || !version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Err("Expected a pinned numeric Godot version".into());
    }
    let mut godot = InlineTable::new();
    godot.insert("version", format!("{version}-stable").into());
    godot.insert(
        "asset_pattern",
        format!("Godot_v{version}-stable_linux.x86_64.zip").into(),
    );
    godot.insert("rename_exe", "godot".into());
    for (tool, item) in [
        ("github:godotengine/godot", value(godot)),
        (
            "github:nicodes/akros",
            value(pin.tag().as_str().trim_start_matches('v')),
        ),
        ("gh", value("2.83.0")),
        ("gitleaks", value("8.30.1")),
        ("shellcheck", value("0.11.0")),
    ] {
        insert(&mut mise["tools"], tool, item)?;
    }
    if mise["tools"].get("uv").is_none() {
        insert(&mut mise["tools"], "uv", value("0.12.10"))?;
    }
    mise["env"]["GODOT_SILENCE_ROOT_WARNING"] = value("1");
    if !mise.contains_key("settings") {
        let mut settings = toml_edit::Table::new();
        settings["task"] = Item::Table(toml_edit::Table::new());
        mise["settings"] = Item::Table(settings);
    }
    mise["settings"]["task"]["run_auto_install"] = value(false);
    if !mise.contains_key("tasks") {
        mise["tasks"] = Item::Table(toml_edit::Table::new());
    }
    let tasks = &mut mise["tasks"];
    let exports = web_exports(manifest, archive, uids)?;
    set_task(tasks, "help", "List implemented commands", vec!["printf '%s\\n' 'mise run setup' 'mise run fmt' 'mise run build' 'mise run test' 'mise run clean'".to_owned()])?;
    let mut setup = vec![
        "mkdir -p .artifacts/godot-data .artifacts/tmp".to_owned(),
        "touch .artifacts/.gdignore".to_owned(),
        "mise install --locked uv".to_owned(),
        "MISE_AUTO_INSTALL=false MISE_EXEC_AUTO_INSTALL=false mise exec -- mise install --locked"
            .to_owned(),
        "mise exec -- akros --fetch".to_owned(),
        "test \"$(mise exec -- godot --version)\" = \"$GODOT_EXPECTED_VERSION\"".to_owned(),
    ];
    if !exports.is_empty() {
        setup.push("mise exec -- akros godot web-templates --version \"$GODOT_VERSION\" --sha256 \"$GODOT_TEMPLATES_CHECKSUM\"".to_owned());
    }
    set_task(tasks, "setup", "Prepare pinned tools", setup)?;
    let format = section(manifest, "format")?;
    supported(format, &["paths"], "format")?;
    set_task(
        tasks,
        "fmt",
        "Format GDScript",
        vec![format!("gdformat {}", paths(format, "paths")?)],
    )?;
    let clean = section(manifest, "clean")?;
    supported(clean, &["paths"], "clean")?;
    set_task(
        tasks,
        "clean",
        "Remove generated outputs",
        vec![format!("akros clean {}", paths(clean, "paths")?)],
    )?;
    let mut build = vec![
        format!(
            "akros package --tag build --addon {} --output dist --script-uids {uids}",
            shell(name)
        ),
        format!(
            "akros package --verify-addon {} --script-uids {uids}",
            shell(archive)
        ),
    ];
    build.extend(exports);
    set_task(tasks, "build", "Build and verify the add-on ZIP", build)?;
    let lint = section(manifest, "lint")?;
    supported(lint, &["required_paths"], "lint")?;
    let mut suites = BTreeMap::from([
        (
            "lint".to_owned(),
            vec![
                format!(
                    "for path in {}; do test -e \"$path\" || exit 1; done",
                    paths(lint, "required_paths")?
                ),
                "git ls-files -z -- '*.sh' | xargs -0 -r -n 1 bash -n".to_owned(),
                "actionlint".to_owned(),
                "akros check".to_owned(),
            ],
        ),
        (
            "security".to_owned(),
            vec!["gitleaks dir --redact --no-banner --max-target-megabytes=4 .".to_owned()],
        ),
    ]);
    for (suite, commands) in plan["test_commands"]
        .as_object()
        .ok_or("Missing native test commands")?
    {
        let target = suites.entry(suite.to_owned()).or_default();
        for command in commands
            .as_array()
            .ok_or("Expected a list of test commands")?
        {
            let argv = json_strings(&command["argv"])?;
            let root = command["cwd"]
                .as_str()
                .ok_or("Missing test working directory")?;
            let budget = command["timeout_seconds"]
                .as_u64()
                .ok_or("Missing test timeout")?;
            let prefix = if argv.first().is_some_and(|name| *name == "akros") {
                String::new()
            } else {
                format!("timeout {budget}s ")
            };
            let args = argv.into_iter().map(shell).collect::<Vec<_>>().join(" ");
            target.push(format!("cd {} && {prefix}{args}", shell(root)));
        }
    }
    if !suites.contains_key("unit") {
        return Err("Declare the add-on's unit checks before applying the conversion".into());
    }
    let mut test = toml_edit::Table::new();
    test["description"] = value("Run declared tests without rebuilding");
    test["depends"] = value(
        suites
            .keys()
            .map(|name| format!("test:{name}"))
            .collect::<Array>(),
    );
    insert(tasks, "test", Item::Table(test))?;
    for (suite, commands) in suites {
        set_task(
            tasks,
            &format!("test:{suite}"),
            &format!("Run {suite} checks"),
            commands,
        )?;
    }
    Ok(format!("{}\n", mise.to_string().trim_end()))
}

fn web_exports(manifest: &Table, archive: &str, uids: bool) -> Result<Vec<String>> {
    if !manifest.contains_key("components") {
        return Ok(Vec::new());
    }
    let components = section(manifest, "components")?;
    supported(components, &["fixture_exports"], "components")?;
    let Some(exports) = components.get("fixture_exports") else {
        return Ok(Vec::new());
    };
    let mut commands = Vec::new();
    for value in exports
        .as_array()
        .ok_or("Expected a list of Godot Web fixture exports")?
    {
        let export = value.as_table().ok_or("Expected a fixture export table")?;
        supported(
            export,
            &[
                "project",
                "preset",
                "output",
                "required_outputs",
                "timeout",
                "import_timeout",
                "install_archive",
            ],
            "fixture export",
        )?;
        let project = text(export, "project")?.ok_or("Expected a fixture project path")?;
        let preset = text(export, "preset")?.ok_or("Expected a Godot export preset")?;
        let output = text(export, "output")?.ok_or("Expected a fixture output path")?;
        let required_outputs = strings(export, "required_outputs")?;
        if (project != "." && !relative(project))
            || preset.is_empty()
            || preset.contains(['\n', '\r'])
            || !relative(output)
            || !output.starts_with("dist/")
            || !output.ends_with(".html")
            || required_outputs.is_empty()
            || required_outputs
                .iter()
                .any(|name| !relative(name) || name.contains(','))
        {
            return Err("Fixture export paths or selected outputs are invalid".into());
        }
        let seconds = |key| -> Result<i64> {
            export
                .get(key)
                .and_then(toml::Value::as_integer)
                .filter(|value| (1..=3600).contains(value))
                .ok_or_else(|| format!("Fixture {key} must be between 1 and 3600 seconds").into())
        };
        let mut command = format!(
            "akros godot export-web --project {} --preset {} --output {} --required {} --timeout {}",
            shell(project),
            shell(preset),
            shell(output),
            shell(&required_outputs.join(",")),
            seconds("timeout")?,
        );
        if export.contains_key("import_timeout") {
            command.push_str(&format!(" --import-timeout {}", seconds("import_timeout")?));
        }
        if let Some(install) = text(export, "install_archive")? {
            if !relative(install)
                || !install.starts_with("addons/")
                || install.split('/').count() != 2
                || !project.starts_with("tests/")
            {
                return Err(
                    "Installed exports require a tests fixture and an addons/<name> directory"
                        .into(),
                );
            }
            command.push_str(&format!(
                " --archive {} --install {} --script-uids {uids}",
                shell(archive),
                shell(install),
            ));
        }
        commands.push(command);
    }
    Ok(commands)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r_stack_addon_converter_preserves_owned_files_and_refuses_collisions() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        for path in [".github/workflows", "addon", "tests"] {
            fs::create_dir_all(root.join(path)).unwrap();
        }
        fs::write(
            root.join("addon/plugin.cfg"),
            "[plugin]\nversion=\"0.0.1\"\n",
        )
        .unwrap();
        fs::write(root.join("tests/unit.sh"), "test -s addon/plugin.cfg\n").unwrap();
        fs::write(
            root.join("cookbook.toml"),
            r#"
version = 1
recipe = 'godot-addon'
[ci]
single_job = true
[package]
archive = 'dist/@owner_fixture.zip'
[format]
paths = ['addon']
[lint]
required_paths = ['addon/plugin.cfg']
[clean]
paths = ['dist']
[[tests.unit]]
runner = 'bash'
path = 'tests/unit.sh'
[publication]
initial = "bump"
validation_timeout = 22
"#,
        )
        .unwrap();
        fs::write(
            root.join("mise.toml"),
            r#"
[tools]
python = '3.13.11'
actionlint = '1.7.12'
'pipx:gdtoolkit' = '4.5.0'
[env]
GODOT_VERSION = '4.7.2'
GODOT_EXPECTED_VERSION = '4.7.2.stable.official.ed1daf0bf'
# BEGIN GENERATED COOKBOOK TASKS v1
[tasks.legacy]
run = 'false'
# END GENERATED COOKBOOK TASKS v1
"#,
        )
        .unwrap();
        fs::write(
            root.join(".github/dependency-policy.toml"),
            "mode = 'merge-on-green'\nrequired_checks = ['Build and test']\n",
        )
        .unwrap();
        fs::write(root.join(".github/dependabot.yml"), "version: 2\nupdates:\n  - package-ecosystem: github-actions\n    directory: /\n    groups:\n      regular:\n        patterns: ['*']\n").unwrap();
        for workflow in ["build-and-test", "dependency-policy"] {
            fs::write(root.join(format!(".github/workflows/{workflow}.yml")), "# Generated cookbook caller.\nname: Previous\non:\n  merge_group:\n    types: [checks_requested]\n").unwrap();
        }
        fs::write(root.join(".github/workflows/release.yml"), r#"# Generated cookbook caller.
name: Previous release
jobs:
  release:
    uses: nicodes/cookbook/.github/workflows/release-addon-api-key.yml@1111111111111111111111111111111111111111
    secrets:
      gdam-key: ${{ secrets.GDAM_API_KEY }}
"#).unwrap();
        fs::write(root.join(".gitattributes"), "*.gd text\n# BEGIN GENERATED COOKBOOK SOURCE ATTRIBUTES v1\n/mise.toml -text\n# END GENERATED COOKBOOK SOURCE ATTRIBUTES v1\n").unwrap();
        let pin = Pin::from_release(
            &"a".repeat(40),
            akros_config::ReleaseTag::parse("v0.0.4").unwrap(),
        )
        .unwrap();
        let conflicting = root.join(".github/workflows/ci.yml");
        fs::write(&conflicting, "name: Owned\n").unwrap();
        assert!(super::super::apply_conversion(root, &pin).is_err());
        assert!(root.join("cookbook.toml").is_file());
        assert!(!root.join("akros.toml").exists());
        fs::remove_file(conflicting).unwrap();
        super::super::apply_conversion(root, &pin).unwrap();
        assert!(!root.join("cookbook.toml").exists());
        assert!(!root.join(".github/workflows/build-and-test.yml").exists());
        let release = fs::read_to_string(root.join(".github/workflows/release.yml")).unwrap();
        assert!(release.contains("--baseline 0.0.0 --bump"));
        assert_eq!(
            fs::read_to_string(root.join(".gitattributes")).unwrap(),
            "*.gd text\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("tests/unit.sh")).unwrap(),
            "test -s addon/plugin.cfg\n"
        );
        assert!(
            fs::read_to_string(root.join("mise.toml"))
                .unwrap()
                .contains("[tasks.help]")
        );
        assert!(
            std::process::Command::new("git")
                .args(["add", "."])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        let findings = akros_check::check(root).unwrap();
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].path, "mise.lock");
    }
}
