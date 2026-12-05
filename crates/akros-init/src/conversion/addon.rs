use super::{
    DEPENDABOT, Pin, Result, Stack, boolean, read_yaml, relative, remove_generated, strings, text,
};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use toml::{Table, Value};
use toml_edit::{Array, DocumentMut, InlineTable, Item, value};

const RELEASE: &str =
    include_str!("../../../../templates/godot-addon/.github/workflows/release.yml");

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
        ],
        "publication",
    )?;
    if text(publication, "initial")?.unwrap_or("first") != "first"
        || text(publication, "mode")?.unwrap_or("bump") != "bump"
        || text(publication, "registry_auth")?.unwrap_or("api-key") != "api-key"
    {
        return Err("Add-on conversion requires bump-based releases with a first version and registry API key".into());
    }
    let prefix = text(publication, "tag_prefix")?.unwrap_or("v");
    if !token(prefix) || !prefix.ends_with('v') {
        return Err("Invalid add-on tag prefix".into());
    }
    let validation_timeout = timeout(publication, "validation_timeout", 20)?;
    let publish_timeout = timeout(publication, "publish_timeout", 10)?;
    check_registry_workflow(root)?;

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
    let release = RELEASE
        .replace("@TAG_PREFIX@", prefix)
        .replace("@VALIDATION_TIMEOUT@", &validation_timeout.to_string())
        .replace("@PUBLISH_TIMEOUT@", &publish_timeout.to_string())
        .replace("@ADDON_ARCHIVE@", archive)
        .replace("@ADDON_NAME@", name);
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
        ("akros.toml", render_config(plan)?),
        ("mise.toml", mise),
        (
            ".akros/action.yml",
            crate::template(Stack::RustCli, ".akros/action.yml", pin)?,
        ),
        (DEPENDABOT, render_dependabot(root, pin)?),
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

fn render_config(plan: &Json) -> Result<String> {
    let mut config: DocumentMut = "version = 1\nstack = \"godot-addon\"\n".parse()?;
    config["merge"] = Item::Table(toml_edit::Table::new());
    let merge = &plan["merge"];
    config["merge"]["mode"] = value(merge["mode"].as_str().ok_or("Missing merge mode")?);
    config["merge"]["max_group_size"] = value(
        merge["max_group_size"]
            .as_i64()
            .ok_or("Missing group size")?,
    );
    config["merge"]["validate_stale"] = value(true);
    for key in ["required_checks", "sensitive", "managed"] {
        let values = json_strings(&merge[key])?;
        let values: Array = values
            .into_iter()
            .filter(|value| match key {
                "required_checks" => {
                    *value != "Build and test" && !value.starts_with("Build and test (")
                }
                "managed" => !legacy_glob(value),
                _ => true,
            })
            .collect();
        config["merge"][key] = value(values);
    }
    let config = config.to_string();
    akros_config::Config::parse(&config)?;
    Ok(config)
}

fn render_dependabot(root: &Path, pin: &Pin) -> Result<String> {
    let mut dependabot = read_yaml(root, DEPENDABOT)?;
    let updates = dependabot["updates"]
        .as_array_mut()
        .ok_or("Missing Dependabot updates")?;
    let replacement = crate::template(Stack::RustCli, DEPENDABOT, pin)?;
    let replacement: Json = serde_saphyr::from_str(&replacement)?;
    let mut action_updates = updates
        .iter_mut()
        .filter(|entry| entry["package-ecosystem"] == "github-actions");
    let current = action_updates
        .next()
        .ok_or("Declare one GitHub Actions Dependabot entry before converting")?;
    if action_updates.next().is_some() {
        return Err("Expected one existing GitHub Actions Dependabot entry".into());
    }
    for field in ["directories", "schedule", "cooldown"] {
        current[field] = replacement["updates"][0][field].clone();
    }
    current
        .as_object_mut()
        .ok_or("Expected a Dependabot update object")?
        .remove("directory");
    let groups = current["groups"]
        .as_object_mut()
        .ok_or("Expected named Dependabot groups")?;
    for settings in groups.values_mut() {
        if let Some(patterns) = settings["patterns"].as_array_mut() {
            patterns.retain(|pattern| !pattern.as_str().is_some_and(legacy_glob));
        }
        if let Some(patterns) = settings["exclude-patterns"].as_array_mut() {
            patterns.retain(|pattern| !pattern.as_str().is_some_and(legacy_glob));
            patterns.push(json!("nicodes/akros*"));
        } else {
            settings["exclude-patterns"] = json!(["nicodes/akros*"]);
        }
    }
    groups.retain(|_, group| {
        group["patterns"]
            .as_array()
            .is_none_or(|patterns| !patterns.is_empty())
    });
    groups.insert(
        "akros".to_owned(),
        replacement["updates"][0]["groups"]["akros"].clone(),
    );
    Ok(serde_saphyr::to_string(&dependabot)?)
}

fn legacy_glob(value: &str) -> bool {
    ["nicodes/tools/", "nicodes/cookbook/"]
        .iter()
        .any(|prefix| value.starts_with(prefix))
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
    ] {
        insert(&mut mise["tools"], tool, item)?;
    }
    if mise["tools"].get("uv").is_none() {
        insert(&mut mise["tools"], "uv", value("0.12.10"))?;
    }
    mise["env"]["XDG_DATA_HOME"] = value("{{ config_root ~ '/.artifacts/godot-data' }}");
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
    set_task(tasks, "help", "List implemented commands", vec!["printf '%s\\n' 'mise run setup' 'mise run fmt' 'mise run build' 'mise run test' 'mise run clean'".to_owned()])?;
    set_task(
        tasks,
        "setup",
        "Prepare pinned tools",
        vec![
            "mkdir -p .artifacts/godot-data .artifacts/tmp".to_owned(),
            "touch .artifacts/.gdignore".to_owned(),
            "mise install --locked uv".to_owned(),
            "MISE_AUTO_INSTALL=false MISE_EXEC_AUTO_INSTALL=false mise exec -- mise install --locked".to_owned(),
            "mise exec -- akros --fetch".to_owned(),
            "test \"$(mise exec -- godot --version)\" = \"$GODOT_EXPECTED_VERSION\"".to_owned(),
        ],
    )?;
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
    set_task(
        tasks,
        "build",
        "Build and verify the add-on ZIP",
        vec![
            format!(
                "akros package --tag build --addon {} --output dist --script-uids {uids}",
                shell(name)
            ),
            format!(
                "akros package --verify-addon {} --script-uids {uids}",
                shell(archive)
            ),
        ],
    )?;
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

fn insert(table: &mut Item, key: &str, item: Item) -> Result<()> {
    if table.get(key).is_some() {
        return Err(format!(
            "Mise already declares {key}; preserve the repository-owned configuration"
        )
        .into());
    }
    table[key] = item;
    Ok(())
}

fn set_task(tasks: &mut Item, name: &str, description: &str, commands: Vec<String>) -> Result<()> {
    let mut task = toml_edit::Table::new();
    task["description"] = value(description);
    task["run"] = value(commands.into_iter().collect::<Array>());
    insert(tasks, name, Item::Table(task))
}

fn section<'a>(table: &'a Table, key: &str) -> Result<&'a Table> {
    table
        .get(key)
        .and_then(Value::as_table)
        .ok_or_else(|| format!("Expected a {key} table").into())
}

fn supported(table: &Table, keys: &[&str], location: &str) -> Result<()> {
    if let Some(key) = table.keys().find(|key| !keys.contains(&key.as_str())) {
        return Err(format!("Unsupported add-on {location} setting {key}").into());
    }
    Ok(())
}

fn timeout(table: &Table, key: &str, default: i64) -> Result<i64> {
    match table.get(key) {
        Some(value) => value
            .as_integer()
            .filter(|value| (1..=180).contains(value))
            .ok_or_else(|| format!("{key} must be between 1 and 180 minutes").into()),
        None => Ok(default),
    }
}

fn token(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn paths(table: &Table, key: &str) -> Result<String> {
    let values = strings(table, key)?;
    if values.is_empty()
        || values
            .iter()
            .any(|value| !relative(value) || value.starts_with('-'))
    {
        return Err(format!("Expected relative source or output paths for {key}").into());
    }
    Ok(values.into_iter().map(shell).collect::<Vec<_>>().join(" "))
}

fn shell(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn json_strings(values: &Json) -> Result<Vec<&str>> {
    values
        .as_array()
        .ok_or("Expected a command list")?
        .iter()
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| "Expected a literal command argument".into())
        })
        .collect()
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
