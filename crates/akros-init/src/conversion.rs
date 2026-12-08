mod addon;
mod native;
mod render;
mod rust_cli;

use crate::Result;
use akros_config::{Pin, Stack, read_toml, read_yaml};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use toml::{Table, Value};

const OLD_SOURCE: &str = "cookbook.toml";
const OLD_POLICY: &str = ".github/dependency-policy.toml";
const DEPENDABOT: &str = ".github/dependabot.yml";

pub fn apply_conversion(root: &Path, pin: &Pin) -> Result<Vec<PathBuf>> {
    let plan = inspect_conversion(root)?;
    let source = read_toml(root, OLD_SOURCE)?;
    let source = source
        .as_table()
        .ok_or("Expected a Cookbook manifest table")?;
    let generated = plan["generated_workflows"]
        .as_array()
        .ok_or("Missing generated workflow inventory")?;
    let replacement = match plan["stack"].as_str() {
        Some("godot-addon") => addon::render(root, source, &plan, pin)?,
        Some("rust-cli") => rust_cli::render(root, source, &plan, pin)?,
        Some("react-native") => native::render(root, &plan, pin, Stack::ReactNative)?,
        Some("godot-game") => native::render(root, &plan, pin, Stack::GodotGame)?,
        _ => return Err("The inspected recipe has no Akros conversion".into()),
    };
    for path in generated {
        let path = path.as_str().ok_or("Expected a generated workflow path")?;
        if !matches!(
            path,
            ".github/workflows/build-and-test.yml" | ".github/workflows/dependency-policy.yml"
        ) && !replacement.contains_key(path)
        {
            return Err(format!("Conversion has no mapping for {path}").into());
        }
    }
    let mut changes = Vec::new();
    for (path, contents) in replacement {
        let previous = crate::read_existing(root, path)?;
        let generated_workflow = generated.iter().any(|value| value == path);
        if previous.is_some() && !matches!(path, "mise.toml" | DEPENDABOT) && !generated_workflow {
            return Err(
                format!("Conversion would overwrite the repository-owned file {path}").into(),
            );
        }
        changes.push(crate::Change {
            path: root.join(path),
            previous,
            contents: Some(contents),
        });
    }
    for path in [
        OLD_SOURCE,
        OLD_POLICY,
        ".github/workflows/build-and-test.yml",
        ".github/workflows/dependency-policy.yml",
    ] {
        if path.ends_with(".yml") && !generated.iter().any(|workflow| workflow == path) {
            continue;
        }
        changes.push(crate::Change {
            path: root.join(path),
            previous: crate::read_existing(root, path)?,
            contents: None,
        });
    }
    let previous = crate::read_existing(root, ".gitattributes")?;
    let original = previous
        .as_ref()
        .map(|file| std::str::from_utf8(&file.contents))
        .transpose()?
        .unwrap_or_default();
    let mut attributes = remove_generated(original, "SOURCE ATTRIBUTES")?;
    let windows = plan["stack"] == "rust-cli"
        && source
            .get("package")
            .and_then(|package| package.get("native_targets"))
            .and_then(Value::as_array)
            .is_some_and(|targets| {
                targets
                    .iter()
                    .any(|target| target.get("platform").and_then(Value::as_str) == Some("Windows"))
            });
    if windows {
        attributes.insert_str(0, "*.sh text eol=lf\n/README.md text eol=lf\n");
    }
    if attributes != original {
        changes.push(crate::Change {
            path: root.join(".gitattributes"),
            contents: (!attributes.trim().is_empty()).then_some(attributes),
            previous,
        });
    }
    crate::apply(changes)
}

fn remove_generated(source: &str, name: &str) -> Result<String> {
    let begin = format!("# BEGIN GENERATED COOKBOOK {name} v1");
    let end = format!("# END GENERATED COOKBOOK {name} v1");
    let mut inside = false;
    let mut found = false;
    let mut kept = String::new();
    for line in source.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == begin {
            if found {
                return Err(format!("Repeated generated Cookbook {name} block").into());
            }
            inside = true;
            found = true;
        } else if line.trim_end_matches(['\r', '\n']) == end {
            if !inside {
                return Err(format!("Unexpected end of generated Cookbook {name} block").into());
            }
            inside = false;
        } else if !inside {
            kept.push_str(line);
        }
    }
    if inside {
        return Err(format!("Unclosed generated Cookbook {name} block").into());
    }
    Ok(kept)
}

pub fn inspect_conversion(root: &Path) -> Result<Json> {
    let source = read_toml(root, OLD_SOURCE)?;
    if source.get("version").and_then(Value::as_integer) != Some(1) {
        return Err("cookbook.toml.version must be 1".into());
    }
    let stack = match source.get("recipe").and_then(Value::as_str) {
        Some(name @ ("rust-cli" | "react-native" | "godot-game" | "godot-addon")) => name,
        _ => return Err("cookbook.toml.recipe has no Akros stack mapping".into()),
    };
    let policy = read_toml(root, OLD_POLICY)?;
    let policy = policy
        .as_table()
        .ok_or("dependency-policy.toml must contain a table")?;
    let dependency = read_yaml(root, DEPENDABOT)?;
    let updates = dependency["updates"]
        .as_array()
        .ok_or("dependabot.yml.updates must be an array")?;
    let mut generated = Vec::new();
    let mut owned = Vec::new();
    for path in fs::read_dir(root.join(".github/workflows"))? {
        let entry = path?;
        let filename = entry
            .file_name()
            .into_string()
            .map_err(|_| "Workflow file name must use UTF-8")?;
        if !filename.ends_with(".yml") && !filename.ends_with(".yaml") {
            continue;
        }
        if !entry.file_type()?.is_file() {
            return Err(format!("Workflow {filename} must be a regular file").into());
        }
        let relative = format!(".github/workflows/{filename}");
        read_yaml(root, &relative)?;
        let mut header = Vec::new();
        File::open(entry.path())?
            .take(64)
            .read_to_end(&mut header)?;
        if header.starts_with(b"# Generated cookbook caller.") {
            generated.push(relative);
        } else {
            owned.push(relative);
        }
    }
    generated.sort();
    owned.sort();

    let rust = source
        .get("components")
        .and_then(|component| component.get("rust"));
    let has_application_cargo_tests = stack == "react-native"
        && source
            .get("components")
            .and_then(|component| component.get("rust_tests"))
            .is_some();
    let mut cargo = BTreeMap::new();
    let mut cargo_steps = Vec::new();
    if let Some(rust) = rust {
        for (index, item) in rust
            .as_array()
            .ok_or("components.rust must be an array")?
            .iter()
            .enumerate()
        {
            let location = format!("components.rust[{index}]");
            let item = item
                .as_table()
                .ok_or_else(|| format!("{location} must be a table"))?;
            if matches!(stack, "react-native" | "godot-game") {
                for step in native::cargo_steps(root, item)
                    .map_err(|error| format!("{location}: {error}"))?
                {
                    if has_application_cargo_tests && step["operation"] == "unit" {
                        continue;
                    }
                    if step["cwd"] == "."
                        && step["environment"].is_null()
                        && step["toolchain_environment"].is_null()
                        && step["timeout_seconds"].is_null()
                        && step["output"].is_null()
                    {
                        let operation = step["operation"]
                            .as_str()
                            .ok_or("Missing Cargo operation")?;
                        let argv: Vec<String> = serde_json::from_value(step["argv"].clone())?;
                        cargo
                            .entry(operation.to_owned())
                            .or_insert_with(Vec::new)
                            .push(argv);
                    }
                    cargo_steps.push(step);
                }
                continue;
            }
            for operation in ["fetch", "fmt", "fmt-check", "lint", "unit", "build"] {
                if let Some(command) = cargo_command(root, item, operation)
                    .map_err(|error| format!("{location}: {error}"))?
                {
                    cargo
                        .entry(operation.to_owned())
                        .or_insert_with(Vec::new)
                        .push(command);
                }
            }
        }
    }
    let ecosystems = updates.iter().map(|entry| {
        let ecosystem = entry["package-ecosystem"].as_str().ok_or("Dependabot update has no ecosystem")?;
        Ok(json!({"ecosystem": ecosystem, "directory": entry.get("directory"), "directories": entry.get("directories")}))
    }).collect::<Result<Vec<_>>>()?;
    let mode = match policy.get("mode").and_then(Value::as_str) {
        Some("merge-on-green") => "auto",
        Some("review") => "review",
        _ => return Err("dependency-policy.toml.mode has no Akros mapping".into()),
    };
    let checks = strings(policy, "required_checks")?;
    let required: Vec<_> = checks
        .into_iter()
        .filter(|name| {
            !["validate /", "complete /", "Full validation"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
        .collect();
    let node = source
        .get("node")
        .and_then(|component| component.get("packages"));
    let node_commands = if let Some(node) = node {
        node.as_array()
            .ok_or("node.packages must be an array")?
            .iter()
            .enumerate()
            .map(|(index, package)| {
                let package = package.as_table().ok_or("Expected a Node package table")?;
                node_package_commands(root, package)
                    .map_err(|error| format!("node.packages[{index}]: {error}").into())
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let test_commands = native::test_commands(root, source.get("tests"))?;
    let named_cargo_tests = if has_application_cargo_tests {
        native::react_native_cargo_tests(
            root,
            source.get("components").ok_or("Missing Cargo components")?,
        )?
    } else {
        named_cargo_tests(root, source.get("components"))?
    };
    let application = source.get("components").and_then(|value| value.get("app"));
    Ok(json!({
        "stack": stack, "generated_workflows": generated, "app_workflows": owned,
        "dependabot": ecosystems, "cargo_argv": cargo, "cargo_steps": cargo_steps, "node_commands": node_commands,
        "test_commands": test_commands, "named_cargo_tests": named_cargo_tests,
        "application": application,
        "merge": {
            "mode": mode, "required_checks": required,
            "max_group_size": policy.get("max_group_size").and_then(Value::as_integer).unwrap_or(10),
            "sensitive": strings(policy, "sensitive_dependencies")?,
            "managed": strings(policy, "managed_dependencies")?,
        },
    }))
}

fn named_cargo_tests(root: &Path, components: Option<&Value>) -> Result<Vec<Json>> {
    let Some(components) = components else {
        return Ok(Vec::new());
    };
    let Some(tests) = components.get("rust_tests") else {
        return Ok(Vec::new());
    };
    let tests = tests
        .as_array()
        .filter(|tests| tests.len() <= 128)
        .ok_or("components.rust_tests must be an array of up to 128 checks")?;
    let cargo = components
        .get("rust")
        .and_then(Value::as_array)
        .ok_or("Named tests require Cargo components")?;
    let mut names = std::collections::BTreeSet::new();
    let mut output = Vec::new();
    for test in tests {
        let test = test.as_table().ok_or("Expected a named Cargo test table")?;
        if let Some(key) = test.keys().find(|key| {
            !matches!(
                key.as_str(),
                "name"
                    | "component"
                    | "manifest"
                    | "selectors"
                    | "roles"
                    | "platforms"
                    | "suite"
                    | "dependency_context"
                    | "reuse_native_build"
            )
        }) {
            return Err(format!("Unsupported named Cargo test key {key}").into());
        }
        let name = text(test, "name")?.ok_or("Expected a named Cargo test label")?;
        if name.len() > 64
            || !name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            || !name
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
            || !names.insert(name)
        {
            return Err("Named Cargo check labels must be unique, lowercase names".into());
        }
        let suite = text(test, "suite")?.unwrap_or("unit");
        let context = text(test, "dependency_context")?.unwrap_or("role");
        let reuse_native_build = boolean(test, "reuse_native_build")?.unwrap_or(false);
        if !matches!(suite, "unit" | "build")
            || !matches!(context, "none" | "role")
            || (reuse_native_build && suite != "build")
        {
            return Err(format!("Unsupported coverage or dependency context for {name}").into());
        }
        let selected = text(test, "component")?;
        let manifest = text(test, "manifest")?.unwrap_or("Cargo.toml");
        let mut candidates = cargo
            .iter()
            .filter_map(Value::as_table)
            .filter(|candidate| match selected {
                Some(selected) => candidate.get("name").and_then(Value::as_str) == Some(selected),
                None => {
                    candidate
                        .get("manifest")
                        .and_then(Value::as_str)
                        .unwrap_or("Cargo.toml")
                        == manifest
                }
            });
        let candidate = candidates
            .next()
            .filter(|_| candidates.next().is_none())
            .ok_or_else(|| format!("Named test {name} must select one Cargo component"))?;
        let mut selectors = candidate
            .get("test")
            .and_then(Value::as_table)
            .cloned()
            .unwrap_or_default();
        if let Some(declared) = test.get("selectors") {
            selectors.extend(
                declared
                    .as_table()
                    .ok_or("Cargo test selectors must be a table")?
                    .clone(),
            );
        }
        let mut component = candidate.clone();
        component.insert("test".into(), Value::Table(selectors));
        let argv = cargo_command(root, &component, "unit")?
            .ok_or_else(|| format!("Named Cargo check {name} is disabled"))?;
        output.push(json!({
            "name": name, "suite": suite, "argv": argv, "roles": strings(test, "roles")?,
            "platforms": strings(test, "platforms")?, "dependency_context": context,
            "reuse_native_build": reuse_native_build,
        }));
    }
    Ok(output)
}

fn node_package_commands(root: &Path, package: &Table) -> Result<Json> {
    const SCRIPTS: &[(&str, &str)] = &[
        ("build", "build"),
        ("typecheck", "lint"),
        ("lint", "lint"),
        ("format_check", "lint"),
        ("test", "unit"),
        ("format", "fmt"),
    ];
    if let Some(key) = package.keys().find(|key| {
        !matches!(
            key.as_str(),
            "directory"
                | "manager"
                | "ignore_scripts"
                | "test_arguments"
                | "test_paths"
                | "expo"
                | "format_paths"
        ) && !SCRIPTS.iter().any(|(field, _)| key == field)
    }) {
        return Err(format!("unsupported Node package key {key}").into());
    }
    let manager = text(package, "manager")?.unwrap_or("npm");
    let (mut install, audit) = match manager {
        "npm" => (
            vec!["npm", "ci", "--no-audit", "--no-fund"],
            vec!["npm", "audit", "--audit-level=high"],
        ),
        "bun" => (
            vec!["bun", "install", "--frozen-lockfile"],
            vec!["bun", "audit", "--json"],
        ),
        _ => return Err("manager needs a mapping for its install and audit operations".into()),
    };
    let directory = text(package, "directory")?.ok_or("Expected a package directory")?;
    if directory != "." && !relative(directory) {
        return Err("Node package directory must stay inside the checkout".into());
    }
    let source = root.join(directory).canonicalize()?;
    if !source.starts_with(root.canonicalize()?) {
        return Err("Node package directory must stay inside the checkout".into());
    }
    let mut manifest = String::new();
    File::open(source.join("package.json"))?
        .take(1024 * 1024 + 1)
        .read_to_string(&mut manifest)?;
    if manifest.len() > 1024 * 1024 {
        return Err("Node package.json exceeds 1 MiB".into());
    }
    let manifest: Json = serde_json::from_str(&manifest)?;
    let expo = if boolean(package, "expo")?.unwrap_or(false) {
        if manager != "bun"
            || manifest["dependencies"]["expo"]
                .as_str()
                .is_none_or(str::is_empty)
            || !(source.join("bun.lock").is_file() || source.join("bun.lockb").is_file())
        {
            return Err("The native Expo export requires a locked Bun package with Expo".into());
        }
        Some([
            "bun",
            "x",
            "--no-install",
            "expo",
            "export",
            "--platform",
            "web",
            "--clear",
            "--output-dir",
            "dist",
        ])
    } else {
        None
    };
    if boolean(package, "ignore_scripts")?.unwrap_or(false) {
        install.push("--ignore-scripts");
    }
    let test_arguments = strings(package, "test_arguments")?;
    let test_paths = strings(package, "test_paths")?;
    if test_arguments
        .iter()
        .any(|argument| argument.contains('\0'))
        || (!test_arguments.is_empty() && !package.contains_key("test") && test_paths.is_empty())
    {
        return Err("test_arguments must be literal values for a declared test".into());
    }
    let mut commands = BTreeMap::from([("setup", vec![install]), ("security", vec![audit])]);
    let local_path = |path: &&str| {
        relative(path)
            && source
                .join(path)
                .canonicalize()
                .is_ok_and(|path| path.starts_with(&source))
    };
    let native_test_paths: Vec<_> = test_paths.iter().map(|path| format!("./{path}")).collect();
    if !test_paths.is_empty() {
        if manager != "bun" || package.contains_key("test") || !test_paths.iter().all(local_path) {
            return Err("test_paths require Bun and existing paths inside the package".into());
        }
        let mut test = vec!["bun", "test"];
        test.extend(&test_arguments);
        test.extend(native_test_paths.iter().map(String::as_str));
        commands.entry("unit").or_default().push(test);
    }
    let paths = strings(package, "format_paths")?;
    if !paths.is_empty() {
        if !paths.iter().all(local_path) {
            return Err("Node formatter paths must remain inside the package".into());
        }
        let mut format = vec!["prettier", "--write", "--"];
        format.extend(paths);
        commands.entry("fmt").or_default().push(format);
    }
    for (field, task) in SCRIPTS {
        let Some(script) = text(package, field)? else {
            continue;
        };
        if !literal(script)
            || script.contains(['+', '/'])
            || manifest["scripts"][script]
                .as_str()
                .is_none_or(|value| value.trim().is_empty())
        {
            return Err(format!("{field} must select an existing package script").into());
        }
        let mut argv = vec![manager, "run", script];
        if *field == "test" && !test_arguments.is_empty() {
            if manager == "npm" {
                argv.push("--");
            }
            argv.extend(&test_arguments);
        }
        commands.entry(task).or_default().push(argv);
    }
    let mut plan = json!({"cwd": directory, "commands": commands});
    if let Some(argv) = expo {
        plan["expo_export"] = json!(argv);
    }
    Ok(plan)
}

fn cargo_command(root: &Path, component: &Table, operation: &str) -> Result<Option<Vec<String>>> {
    const BASE_FIELDS: &[&str] = &[
        "name",
        "manifest",
        "binaries",
        "packages",
        "features",
        "all_features",
        "no_default_features",
        "workspace",
        "all_targets",
        "release",
        "targets",
        "target",
        "target_directory",
        "profile",
        "test",
        "build",
        "lint",
        "environment",
        "toolchain_environment",
        "build_std",
        "cwd",
        "timeout",
    ];
    const OVERRIDES: &[&str] = &[
        "binaries",
        "packages",
        "features",
        "all_features",
        "no_default_features",
        "workspace",
        "all_targets",
        "release",
        "profile",
        "lib",
        "tests",
        "enabled",
        "test_targets",
        "test_filter",
        "test_arguments",
        "native_host",
    ];
    if let Some(key) = component
        .keys()
        .find(|key| !BASE_FIELDS.contains(&key.as_str()))
    {
        return Err(format!("unsupported Cargo component key {key}").into());
    }
    let selector = match operation {
        "unit" => "test",
        "fmt-check" => "lint",
        operation => operation,
    };
    let overrides = component
        .get(selector)
        .map(|value| {
            value
                .as_table()
                .ok_or_else(|| format!("{selector} must be a table"))
        })
        .transpose()?;
    if let Some(overrides) = overrides {
        if let Some(key) = overrides
            .keys()
            .find(|key| !OVERRIDES.contains(&key.as_str()))
        {
            return Err(format!("unsupported Cargo selector {selector}.{key}").into());
        }
        if boolean(overrides, "enabled")? == Some(false) {
            return Ok(None);
        }
    }
    for key in [
        "cwd",
        "environment",
        "timeout",
        "toolchain_environment",
        "build_std",
    ] {
        if component.contains_key(key) {
            return Err(format!("{key} requires explicit operation mapping").into());
        }
    }
    let mut values = component.clone();
    if let Some(overrides) = overrides {
        values.extend(overrides.clone());
    }
    if matches!(operation, "unit" | "lint")
        && overrides.is_none_or(|table| !table.contains_key("binaries"))
    {
        values.remove("binaries");
    }
    let flag = |name| -> Result<bool> { Ok(boolean(&values, name)?.unwrap_or(false)) };
    let command = match operation {
        "fmt" | "fmt-check" => "fmt",
        "lint" => "clippy",
        "unit" => "test",
        operation => operation,
    };
    let manifest = text(component, "manifest")?.unwrap_or("Cargo.toml");
    if !relative(manifest)
        || Path::new(manifest)
            .file_name()
            .is_none_or(|name| name != "Cargo.toml")
        || !root.join(manifest).is_file()
    {
        return Err("manifest must name a Cargo.toml inside the checkout".into());
    }
    let mut argv = vec!["cargo".to_owned(), command.to_owned()];
    if command != "fmt" {
        argv.push("--locked".to_owned());
        if operation != "fetch" {
            argv.push("--offline".to_owned());
        }
    }
    argv.extend(["--manifest-path".to_owned(), manifest.to_owned()]);
    if command == "fmt" {
        if flag("workspace")? {
            argv.push("--all".to_owned());
        }
        push_repeated(&mut argv, "--package", identifiers(&values, "packages")?);
        if operation == "fmt-check" {
            argv.extend(["--".to_owned(), "--check".to_owned()]);
        }
        return Ok(Some(argv));
    }
    if let Some(target) = text(component, "target")?
        && !(matches!(operation, "lint" | "unit") && flag("native_host")?)
    {
        if !literal(target) || !target.contains('-') {
            return Err("target must be a native Rust target name".into());
        }
        argv.extend(["--target".to_owned(), target.to_owned()]);
    }
    if operation == "fetch" {
        return Ok(Some(argv));
    }
    if let Some(directory) = text(component, "target_directory")? {
        if !relative(directory) {
            return Err("target_directory must stay inside the checkout".into());
        }
        argv.extend(["--target-dir".to_owned(), directory.to_owned()]);
    }
    if flag("workspace")? {
        argv.push("--workspace".to_owned());
    }
    if boolean(&values, "all_targets")?.unwrap_or(operation == "lint") {
        argv.push("--all-targets".to_owned());
    }
    push_repeated(&mut argv, "--package", identifiers(&values, "packages")?);
    push_repeated(&mut argv, "--bin", identifiers(&values, "binaries")?);
    let features = identifiers(&values, "features")?;
    if flag("all_features")? {
        if !features.is_empty() {
            return Err("all_features conflicts with explicit features".into());
        }
        argv.push("--all-features".to_owned());
    } else if !features.is_empty() {
        argv.extend(["--features".to_owned(), features.join(",")]);
    }
    if flag("no_default_features")? {
        argv.push("--no-default-features".to_owned());
    }
    let empty = Table::new();
    let settings = if operation == "build" {
        &values
    } else {
        overrides.unwrap_or(&empty)
    };
    match text(settings, "profile")? {
        Some("release") => argv.push("--release".to_owned()),
        Some("dev" | "debug") => {}
        Some(_) => return Err("unsupported Cargo profile".into()),
        None if boolean(settings, "release")?.unwrap_or(operation == "build") => {
            argv.push("--release".to_owned())
        }
        None => {}
    }
    if matches!(operation, "unit" | "lint") && flag("lib")? {
        argv.push("--lib".to_owned());
    }
    if operation == "unit" {
        if flag("tests")? {
            argv.push("--tests".to_owned());
        }
        push_repeated(&mut argv, "--test", identifiers(&values, "test_targets")?);
        if let Some(filter) = text(&values, "test_filter")? {
            if !literal(filter) {
                return Err("test_filter must be a literal native test name".into());
            }
            argv.push(filter.to_owned());
        }
        let arguments = strings(&values, "test_arguments")?;
        if !arguments.is_empty() {
            argv.push("--".to_owned());
            argv.extend(arguments.into_iter().map(str::to_owned));
        }
    }
    if operation == "lint" {
        argv.extend(["--".to_owned(), "-D".to_owned(), "warnings".to_owned()]);
    }
    Ok(Some(argv))
}

fn relative(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn literal(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.+/-:".contains(&byte))
}

fn boolean(table: &Table, key: &str) -> Result<Option<bool>> {
    table
        .get(key)
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| format!("{key} must be a boolean").into())
        })
        .transpose()
}

fn text<'a>(table: &'a Table, key: &str) -> Result<Option<&'a str>> {
    table
        .get(key)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| format!("{key} must be a string").into())
        })
        .transpose()
}

fn strings<'a>(table: &'a Table, key: &str) -> Result<Vec<&'a str>> {
    let Some(value) = table.get(key) else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .ok_or_else(|| format!("{key} must be an array"))?
        .iter()
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| format!("{key} items must be strings").into())
        })
        .collect()
}

fn identifiers<'a>(table: &'a Table, key: &str) -> Result<Vec<&'a str>> {
    let values = strings(table, key)?;
    if values.iter().any(|value| !literal(value)) {
        return Err(format!("{key} requires literal Cargo identifiers").into());
    }
    Ok(values)
}

fn push_repeated(argv: &mut Vec<String>, flag: &str, values: Vec<&str>) {
    for value in values {
        argv.extend([flag.to_owned(), value.to_owned()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_conversion_preserves_owned_delivery_and_task_sources() {
        let pin = Pin::from_release(
            "0123456789abcdef0123456789abcdef01234567",
            akros_config::ReleaseTag::parse("v0.0.1").unwrap(),
        )
        .unwrap();
        for stack in [Stack::GodotGame, Stack::ReactNative] {
            let fixture = tempfile::tempdir().unwrap();
            let root = fixture.path();
            fs::create_dir_all(root.join(".github/workflows")).unwrap();
            fs::write(
                root.join(OLD_SOURCE),
                format!("version = 1\nrecipe = {:?}\n", stack.as_str()),
            )
            .unwrap();
            fs::write(root.join(OLD_POLICY), "mode = 'merge-on-green'\n").unwrap();
            fs::write(root.join(DEPENDABOT), "version: 2\nupdates:\n  - package-ecosystem: github-actions\n    directory: /\n    schedule:\n      interval: daily\n").unwrap();
            fs::write(
                root.join("mise.toml"),
                crate::template(stack, "mise.toml", &pin).unwrap(),
            )
            .unwrap();
            let source = "# Generated cookbook caller.\nname: Previous\n";
            let legacy = root.join(".github/workflows/build-and-test.yml");
            fs::write(&legacy, source).unwrap();
            let deploy = ".github/workflows/deploy.yml";
            let ops = ".github/workflows/ops.yml";
            assert!(
                apply_conversion(root, &pin)
                    .unwrap_err()
                    .to_string()
                    .contains(deploy)
            );
            assert_eq!(fs::read_to_string(&legacy).unwrap(), source);
            for path in [deploy, ops] {
                let workflow = crate::template(stack, path, &pin).unwrap();
                fs::write(root.join(path), workflow).unwrap();
            }
            apply_conversion(root, &pin).unwrap();
            assert_eq!(Pin::load(root).unwrap(), pin);
            assert!(root.join(".github/workflows/ci.yml").is_file());
            assert!(!legacy.exists());
            assert_eq!(
                fs::read_to_string(root.join(deploy)).unwrap(),
                crate::template(stack, deploy, &pin).unwrap()
            );
            assert!(!root.join(OLD_SOURCE).exists());
        }
    }

    #[test]
    fn r_stack_rust_conversion_keeps_npm_working_directory_and_arguments() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        fs::create_dir(root.join("app")).unwrap();
        fs::write(
            root.join("app/package.json"),
            br#"{"scripts":{"build":"node build.mjs","test:unit":"node --test"}}"#,
        )
        .unwrap();
        let package: Table = toml::from_str(
            r#"
            directory = "app"
            ignore_scripts = true
            build = "build"
            test = "test:unit"
            test_arguments = ["--test-name-pattern=sample"]
        "#,
        )
        .unwrap();
        assert_eq!(
            node_package_commands(root, &package).unwrap(),
            json!({
                "cwd": "app",
                "commands": {
                    "setup": [["npm", "ci", "--no-audit", "--no-fund", "--ignore-scripts"]],
                    "build": [["npm", "run", "build"]],
                    "unit": [["npm", "run", "test:unit", "--", "--test-name-pattern=sample"]],
                    "security": [["npm", "audit", "--audit-level=high"]],
                },
            })
        );
    }

    #[test]
    fn r_app_conversion_preserves_declared_bun_test_paths() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        fs::create_dir_all(root.join("app/src")).unwrap();
        fs::create_dir(root.join("other")).unwrap();
        fs::write(
            root.join("app/package.json"),
            br#"{"scripts":{"test":"bun test"}}"#,
        )
        .unwrap();
        let package: Table = toml::from_str(
            r#"
            directory = "app"
            manager = "bun"
            test_paths = ["src"]
            test_arguments = ["--timeout", "5000"]
            "#,
        )
        .unwrap();
        let plan = node_package_commands(root, &package).unwrap();
        assert_eq!(plan["cwd"], "app");
        assert_eq!(
            plan["commands"]["unit"],
            json!([["bun", "test", "--timeout", "5000", "./src"]]),
        );
        for (field, value) in [
            ("test_paths", Value::Array(vec![Value::from("../other")])),
            ("manager", Value::from("npm")),
            ("test", Value::from("test")),
        ] {
            let mut invalid = package.clone();
            invalid.insert(field.to_owned(), value);
            assert!(node_package_commands(root, &invalid).is_err());
        }
    }

    #[test]
    fn r_stack_rust_conversion_preserves_cargo_operations() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        fs::create_dir_all(root.join("components/service")).unwrap();
        fs::write(root.join("components/service/Cargo.toml"), "[workspace]\n").unwrap();
        let component: Table = toml::from_str(
            r#"
            manifest = "components/service/Cargo.toml"
            binaries = ["fixture"]
            target = "x86_64-unknown-linux-musl"
            profile = "release"
            [test]
            native_host = true
            features = ["test-mode"]
            [lint]
            enabled = false
        "#,
        )
        .unwrap();
        assert_eq!(
            cargo_command(root, &component, "build").unwrap().unwrap(),
            [
                "cargo",
                "build",
                "--locked",
                "--offline",
                "--manifest-path",
                "components/service/Cargo.toml",
                "--target",
                "x86_64-unknown-linux-musl",
                "--bin",
                "fixture",
                "--release",
            ]
        );
        assert_eq!(
            cargo_command(root, &component, "unit").unwrap().unwrap(),
            [
                "cargo",
                "test",
                "--locked",
                "--offline",
                "--manifest-path",
                "components/service/Cargo.toml",
                "--features",
                "test-mode",
            ]
        );
        assert!(cargo_command(root, &component, "lint").unwrap().is_none());
    }
}
