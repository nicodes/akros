use super::render::{render_config, render_dependabot};
use super::{DEPENDABOT, Pin, Result, Stack, relative, remove_generated, strings, text};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const PYTHON_UNITTEST: &str = "import sys, unittest
suite = unittest.defaultTestLoader.discover(sys.argv[1], pattern=sys.argv[2])
if not suite.countTestCases():
    sys.exit('Python unittest matched no tests')
sys.exit(not unittest.TextTestRunner().run(suite).wasSuccessful())";
use toml::{Table, Value};
use toml_edit::{DocumentMut, value};

pub(super) fn render(
    root: &Path,
    plan: &Json,
    pin: &Pin,
    stack: Stack,
) -> Result<BTreeMap<&'static str, String>> {
    let mise = crate::read_existing(root, "mise.toml")?
        .ok_or("Author native Mise tasks before applying this conversion")?;
    let source = remove_generated(std::str::from_utf8(&mise.contents)?, "TASKS")?;
    let mut mise: DocumentMut = source.parse()?;
    for task in ["help", "setup", "build", "test"] {
        if mise
            .get("tasks")
            .and_then(|tasks| tasks.get(task))
            .is_none()
        {
            return Err(format!("Author the native Mise {task} task before converting").into());
        }
    }
    if source.to_ascii_lowercase().contains("nicodes/cookbook") {
        return Err(
            "Replace remaining legacy Mise entries with native tasks before converting".into(),
        );
    }
    if mise
        .get("tools")
        .and_then(|tools| tools.get("github:nicodes/akros"))
        .is_none()
    {
        mise["tools"]["github:nicodes/akros"] = value(pin.tag().as_str().trim_start_matches('v'));
    }
    mise["settings"]["task"]["run_auto_install"] = value(false);
    let mut files = BTreeMap::from([
        ("mise.toml", mise.to_string()),
        ("akros.toml", render_config(plan, stack)?),
        (DEPENDABOT, render_dependabot(root, pin, stack, plan)?),
    ]);
    if crate::read_existing(root, ".akros/action.yml")?.is_some() && Pin::load(root)? != *pin {
        return Err("The existing Akros action pin differs from the requested release".into());
    }
    for path in [".akros/action.yml", ".github/actionlint.yaml"] {
        if crate::read_existing(root, path)?.is_none() {
            files.insert(path, crate::template(stack, path, pin)?);
        }
    }
    for (path, scaffold) in [
        (".github/workflows/ci.yml", true),
        (".github/workflows/merge.yml", true),
        (".github/workflows/deploy.yml", false),
        (".github/workflows/ops.yml", false),
    ] {
        match crate::read_existing(root, path)? {
            Some(workflow) => {
                let workflow = std::str::from_utf8(&workflow.contents)?.to_ascii_lowercase();
                if workflow.contains("nicodes/cookbook") || workflow.contains("nicodes/tools/") {
                    return Err(format!(
                        "Replace the legacy integration in {path} before converting"
                    )
                    .into());
                }
            }
            None if scaffold => {
                files.insert(path, crate::template(stack, path, pin)?);
            }
            None => {
                return Err(format!(
                    "Author {path} for the application's delivery policy before converting"
                )
                .into());
            }
        }
    }
    Ok(files)
}

pub(super) fn cargo_steps(root: &Path, component: &Table) -> Result<Vec<Json>> {
    let mut cargo = component.clone();
    let cwd = text(component, "cwd")?.unwrap_or(".");
    let directory = root.join(cwd).canonicalize()?;
    let root = root.canonicalize()?;
    if (cwd != "." && !relative(cwd)) || !directory.starts_with(&root) || !directory.is_dir() {
        return Err("Cargo working directory must stay inside the checkout".into());
    }
    let environment = component
        .get("environment")
        .map(|value| {
            let environment = value
                .as_table()
                .ok_or("Expected a Cargo environment table")?;
            for (name, value) in environment {
                if !environment_name(name)
                    || value
                        .as_str()
                        .is_none_or(|value| value.len() > 4096 || value.contains('\0'))
                {
                    return Err("Expected bounded literal Cargo environment values");
                }
            }
            Ok(environment)
        })
        .transpose()?;
    let toolchain = text(component, "toolchain_environment")?;
    if toolchain.is_some_and(|name| !environment_name(name)) {
        return Err("Expected a literal toolchain environment variable".into());
    }
    let build_std = super::boolean(component, "build_std")?.unwrap_or(false);
    let timeout = component
        .get("timeout")
        .map(|value| {
            value
                .as_integer()
                .filter(|value| (1..=3600).contains(value))
                .ok_or("Expected a Cargo timeout between 1 and 3600 seconds")
        })
        .transpose()?;
    let output_directory = text(component, "output_directory")?;
    if output_directory.is_some_and(|path| !relative(path)) {
        return Err("Cargo output directory must stay inside the checkout".into());
    }
    let output_names = component
        .get("output_names")
        .map(|value| {
            let names = value
                .as_table()
                .ok_or("Expected a Cargo output name table")?;
            for (original, output) in names {
                let valid = |name: &str| {
                    super::literal(name)
                        && !name.contains(['/', '+'])
                        && !matches!(name, "." | "..")
                };
                if !valid(original) || output.as_str().is_none_or(|value| !valid(value)) {
                    return Err("Cargo output names must be literal filenames");
                }
            }
            Ok(names)
        })
        .transpose()?;
    for key in [
        "cwd",
        "environment",
        "toolchain_environment",
        "build_std",
        "timeout",
        "output_directory",
        "output_names",
    ] {
        cargo.remove(key);
    }
    let mut actions = Vec::new();
    for operation in ["fetch", "fmt", "fmt-check", "lint", "unit", "build"] {
        let Some(mut argv) = super::cargo_command(&root, &cargo, operation)? else {
            continue;
        };
        for flag in ["--manifest-path", "--target-dir"] {
            if let Some(position) = argv.iter().position(|argument| argument == flag) {
                let path = path_from(&directory, &root.join(&argv[position + 1]));
                argv[position + 1] = path
                    .to_str()
                    .ok_or("Expected a UTF-8 Cargo path")?
                    .to_owned();
            }
        }
        if build_std && !matches!(operation, "fmt" | "fmt-check") {
            argv.insert(2, "-Zbuild-std".into());
        }
        let output = (operation == "build"
            && (output_directory.is_some() || output_names.is_some()))
        .then(|| json!({"directory": output_directory, "names": output_names}));
        actions.push(json!({"operation": operation, "argv": argv, "cwd": cwd,
                            "environment": environment, "toolchain_environment": toolchain,
                            "timeout_seconds": timeout, "output": output}));
    }
    Ok(actions)
}

fn environment_name(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|value| value.is_ascii_uppercase())
        && name
            .bytes()
            .all(|value| value.is_ascii_uppercase() || value.is_ascii_digit() || value == b'_')
}

pub(super) fn react_native_cargo_tests(root: &Path, components: &Value) -> Result<Vec<Json>> {
    let tests = components
        .get("rust_tests")
        .and_then(Value::as_array)
        .ok_or("Expected a list of application Cargo checks")?;
    let cargo = components
        .get("rust")
        .and_then(Value::as_array)
        .ok_or("Application Cargo checks require native Rust components")?;
    tests
        .iter()
        .map(|test| {
            let test = test
                .as_table()
                .ok_or("Expected an application Cargo check table")?;
            if test
                .keys()
                .any(|key| !matches!(key.as_str(), "manifest" | "selectors" | "suite"))
            {
                return Err("Unsupported application Cargo check key".into());
            }
            let manifest = text(test, "manifest")?.ok_or("Missing Cargo test manifest")?;
            let suite = text(test, "suite")?
                .filter(|suite| matches!(*suite, "unit" | "integration"))
                .ok_or("Expected a unit or integration Cargo check")?;
            let selectors = test
                .get("selectors")
                .and_then(Value::as_table)
                .ok_or("Expected explicit Cargo test selectors")?;
            // The application recipe uses the first variant of each manifest as its test base.
            let mut selected = cargo
                .iter()
                .filter_map(Value::as_table)
                .find(|component| {
                    component.get("manifest").and_then(Value::as_str) == Some(manifest)
                })
                .ok_or("Application Cargo test must select an existing manifest")?
                .clone();
            selected.insert("test".into(), Value::Table(selectors.clone()));
            let mut step = cargo_steps(root, &selected)?
                .into_iter()
                .find(|step| step["operation"] == "unit")
                .ok_or("Application Cargo test is disabled")?;
            step["suite"] = json!(suite);
            Ok(step)
        })
        .collect()
}

pub(super) fn test_commands(
    root: &Path,
    tests: Option<&Value>,
) -> Result<BTreeMap<String, Vec<Json>>> {
    let Some(tests) = tests else {
        return Ok(BTreeMap::new());
    };
    let tests = tests.as_table().ok_or("tests must be a table")?;
    let root = root.canonicalize()?;
    let mut suites = BTreeMap::new();
    for (suite, entries) in tests {
        if !matches!(
            suite.as_str(),
            "lint" | "unit" | "security" | "integration" | "e2e"
        ) {
            return Err(format!("Unsupported test suite {suite}").into());
        }
        let entries = entries
            .as_array()
            .filter(|entries| !entries.is_empty())
            .ok_or_else(|| format!("tests.{suite} must declare a nonempty array"))?;
        let mut commands = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let result = entry
                .as_table()
                .ok_or_else(|| format!("tests.{suite}[{index}] must declare a table"))?;
            expand(&root, result, &mut commands)
                .map_err(|error| format!("tests.{suite}[{index}]: {error}"))?;
        }
        suites.insert(suite.clone(), commands);
    }
    Ok(suites)
}

fn expand(root: &Path, entry: &Table, output: &mut Vec<Json>) -> Result<()> {
    let Some(cases) = entry.get("cases") else {
        output.push(command(root, entry)?);
        return Ok(());
    };
    let cases = cases
        .as_array()
        .filter(|cases| (1..=256).contains(&cases.len()))
        .ok_or("Expected between 1 and 256 literal cases")?;
    if let Some(key) = entry.keys().find(|key| {
        !matches!(
            key.as_str(),
            "cases" | "runner" | "cwd" | "timeout" | "sentinel" | "policy"
        )
    }) {
        return Err(format!("Unsupported shared test key {key}").into());
    }
    for case in cases {
        let case = case.as_table().ok_or("Expected a case table")?;
        if case.keys().any(|key| entry.contains_key(key)) {
            return Err("Test cases must preserve shared execution settings".into());
        }
        let mut merged = entry.clone();
        merged.remove("cases");
        merged.extend(case.clone());
        output.push(command(root, &merged)?);
    }
    Ok(())
}

fn command(root: &Path, entry: &Table) -> Result<Json> {
    if let Some(key) = entry.keys().find(|key| {
        !matches!(
            key.as_str(),
            "runner"
                | "name"
                | "path"
                | "cwd"
                | "timeout"
                | "args"
                | "sentinel"
                | "policy"
                | "pattern"
        )
    }) {
        return Err(format!("Unsupported native test key {key}").into());
    }
    let runner = text(entry, "runner")?.ok_or("Expected a native test runner")?;
    if let Some(name) = text(entry, "name")?
        && (name.is_empty() || name.len() > 128 || name.chars().any(char::is_control))
    {
        return Err("Expected a bounded native test name".into());
    }
    let source = text(entry, "path")?.ok_or("Expected a native test source")?;
    let inferred_project;
    let cwd = match text(entry, "cwd")? {
        Some(cwd) => cwd,
        None if runner == "playwright" => "app",
        None if runner == "godot-check" => {
            let source = root.join(source);
            inferred_project = source
                .ancestors()
                .take_while(|path| path.starts_with(root))
                .find(|path| path.join("project.godot").is_file())
                .ok_or("Godot check source must belong to a project")?
                .strip_prefix(root)?
                .to_str()
                .ok_or("Expected a UTF-8 Godot project path")?
                .to_owned();
            if inferred_project.is_empty() {
                "."
            } else {
                &inferred_project
            }
        }
        None => ".",
    };
    if !relative(source) || (cwd != "." && !relative(cwd)) {
        return Err("Test source and working directory must be repository-relative".into());
    }
    let program = root.join(source).canonicalize()?;
    let directory = root.join(cwd).canonicalize()?;
    if !program.starts_with(root)
        || !(program.is_file()
            || matches!(
                runner,
                "python-unittest" | "node-test" | "bun-test" | "godot-suite"
            ) && program.is_dir())
        || !directory.starts_with(root)
        || !directory.is_dir()
    {
        return Err("Expected a test program and directory inside the checkout".into());
    }
    let path = path_from(&directory, &program);
    let path = path.to_str().ok_or("Expected a UTF-8 test program path")?;
    let maximum_timeout = if matches!(runner, "godot" | "godot-suite" | "godot-check") {
        3600
    } else {
        10_800
    };
    let timeout = match entry.get("timeout") {
        Some(value) => value
            .as_integer()
            .filter(|value| (1..=maximum_timeout).contains(value))
            .ok_or_else(|| {
                format!(
                    "Test timeout must be a whole number between 1 and {maximum_timeout} seconds"
                )
            })?,
        None if matches!(runner, "godot" | "godot-suite") => 30,
        None if runner == "playwright" => 900,
        None => 300,
    };
    let arguments = strings(entry, "args")?;
    if arguments.iter().any(|argument| argument.contains('\0')) {
        return Err("Native test arguments cannot contain NUL bytes".into());
    }
    if !matches!(runner, "python-unittest" | "node-test") && entry.contains_key("pattern") {
        return Err("A discovery pattern requires Python unittest or Node test".into());
    }
    let mut argv = match runner {
        "python-unittest"
            if arguments.is_empty()
                && !entry.contains_key("sentinel")
                && !entry.contains_key("policy") =>
        {
            let (start, default_pattern) = if program.is_dir() {
                (if path.is_empty() { "." } else { path }, "test*.py")
            } else {
                let selected = Path::new(path);
                (
                    selected
                        .parent()
                        .and_then(Path::to_str)
                        .filter(|parent| !parent.is_empty())
                        .unwrap_or("."),
                    selected
                        .file_name()
                        .and_then(|name| name.to_str())
                        .ok_or("Expected a Python test filename")?,
                )
            };
            let pattern = text(entry, "pattern")?.unwrap_or(default_pattern);
            if pattern.len() > 256
                || !pattern.ends_with(".py")
                || pattern.contains(['/', '\\', '\0', '\n', '\r'])
            {
                return Err("Expected a bounded Python unittest filename pattern".into());
            }
            ["python3", "-c", PYTHON_UNITTEST, start, pattern]
                .into_iter()
                .map(str::to_owned)
                .collect()
        }
        "node-test" if !entry.contains_key("sentinel") && !entry.contains_key("policy") => {
            let mut command = vec!["node".to_owned(), "--test".to_owned()];
            command.extend(arguments.iter().map(|value| (*value).to_owned()));
            let target = match text(entry, "pattern")? {
                Some(pattern)
                    if program.is_dir()
                        && pattern.len() <= 256
                        && !pattern.is_empty()
                        && !pattern.contains(['/', '\\', '\0', '\n', '\r']) =>
                {
                    Path::new(path).join(pattern)
                }
                Some(_) => return Err("Expected a bounded Node test filename pattern".into()),
                None => PathBuf::from(if path.is_empty() { "." } else { path }),
            };
            command.push(
                target
                    .to_str()
                    .ok_or("Expected a UTF-8 test target")?
                    .to_owned(),
            );
            command
        }
        "godot-suite"
            if program.is_dir() && arguments.is_empty() && !entry.contains_key("policy") =>
        {
            if !program.starts_with(directory) {
                return Err("Godot suite must stay inside its project directory".into());
            }
            let prefix = text(entry, "sentinel")?
                .filter(|value| !value.is_empty() && !value.contains(['\n', '\r']))
                .ok_or("Expected a Godot suite's exact sentinel prefix")?;
            [
                "akros",
                "godot",
                "suite",
                "--project",
                ".",
                "--directory",
                path,
                "--sentinel-prefix",
                prefix,
            ]
            .into_iter()
            .map(str::to_owned)
            .collect()
        }
        "godot" => {
            if !program.starts_with(directory) {
                return Err("Godot scripts must stay inside their project directory".into());
            }
            godot_test(entry, path)?
        }
        "godot-check" => {
            if !program.starts_with(directory) {
                return Err("Godot checks must stay inside their project directory".into());
            }
            godot_check(entry, path)?
        }
        "bun-test" if !entry.contains_key("sentinel") && !entry.contains_key("policy") => {
            let target = if path.is_empty() { "." } else { path };
            vec!["bun".to_owned(), "test".to_owned(), target.to_owned()]
        }
        "playwright"
            if arguments.is_empty()
                && !entry.contains_key("sentinel")
                && !entry.contains_key("policy")
                && program.starts_with(&directory)
                && directory.join("package.json").is_file()
                && matches!(
                    program.extension().and_then(|ext| ext.to_str()),
                    Some("ts" | "js" | "mjs")
                ) =>
        {
            [
                "bun",
                "x",
                "--no-install",
                "playwright",
                "test",
                "--config",
                path,
            ]
            .into_iter()
            .map(str::to_owned)
            .collect()
        }
        "bash" | "python" | "node" | "bun"
            if !entry.contains_key("sentinel") && !entry.contains_key("policy") =>
        {
            let executable = if runner == "python" {
                "python3"
            } else {
                runner
            };
            vec![executable.to_owned(), path.to_owned()]
        }
        _ => return Err(format!("Unsupported native test runner or policy for {runner}").into()),
    };
    if matches!(runner, "godot" | "godot-suite" | "godot-check") {
        argv.extend(["--timeout".to_owned(), timeout.to_string()]);
        if !arguments.is_empty() {
            argv.push("--".to_owned());
        }
    }
    if runner != "node-test" {
        argv.extend(arguments.into_iter().map(str::to_owned));
    }
    Ok(json!({"argv": argv, "source": source, "cwd": cwd, "timeout_seconds": timeout}))
}

fn godot_check(entry: &Table, path: &str) -> Result<Vec<String>> {
    let mut args = vec![
        "akros",
        "godot",
        "check",
        "--project",
        ".",
        "--source",
        path,
    ];
    if let Some(sentinel) = text(entry, "sentinel")? {
        if sentinel.is_empty() || sentinel.len() > 1024 || sentinel.contains(['\n', '\r']) {
            return Err("Expected a bounded literal Godot check sentinel".into());
        }
        args.extend(["--sentinel", sentinel]);
    }
    if let Some(policy) = entry.get("policy") {
        let policy = policy
            .as_table()
            .ok_or("Expected a Godot check policy table")?;
        if policy.keys().any(|key| key != "deferred_autoloads") {
            return Err("Unsupported Godot check policy".into());
        }
        if super::boolean(policy, "deferred_autoloads")?.unwrap_or(false) {
            args.extend(["--deferred-autoloads", "true"]);
        }
    }
    Ok(args.into_iter().map(str::to_owned).collect())
}

fn godot_test(entry: &Table, path: &str) -> Result<Vec<String>> {
    let empty = Table::new();
    let policy = entry
        .get("policy")
        .map(|value| value.as_table().ok_or("Expected a Godot test policy table"))
        .transpose()?
        .unwrap_or(&empty);
    if policy.keys().any(|key| {
        !matches!(
            key.as_str(),
            "assertions_regex"
                | "sentinel_regex"
                | "editor"
                | "allow_errors"
                | "allow_error_version"
                | "audio_driver"
        )
    }) {
        return Err("Unsupported Godot assertion policy".into());
    }
    let mut args = vec!["akros", "godot", "test", "--project", ".", "--script", path];
    match (text(entry, "sentinel")?, text(policy, "sentinel_regex")?) {
        (Some(text), None) if !text.is_empty() && !text.contains(['\n', '\r']) => {
            args.extend(["--sentinel", text])
        }
        (None, Some(pattern)) => args.extend(["--sentinel-regex", godot_pattern(pattern)?]),
        _ => return Err("Expected one literal or positively counted Godot sentinel".into()),
    }
    if let Some(pattern) = text(policy, "assertions_regex")? {
        args.extend(["--assertions-regex", godot_pattern(pattern)?]);
    }
    let editor = super::boolean(policy, "editor")?.unwrap_or(false);
    if editor {
        args.extend(["--editor", "true"]);
    }
    if let Some(driver) = text(policy, "audio_driver")? {
        if driver.is_empty() || driver.len() > 64 || driver.chars().any(char::is_control) {
            return Err("Expected a single literal Godot audio driver".into());
        }
        args.extend(["--audio-driver", driver]);
    }
    let mut args: Vec<_> = args.into_iter().map(str::to_owned).collect();
    match (
        policy.get("allow_errors"),
        text(policy, "allow_error_version")?,
    ) {
        (Some(_), Some(version)) if editor => {
            let lines = strings(policy, "allow_errors")?;
            if !(1..=16).contains(&lines.len())
                || lines
                    .iter()
                    .any(|line| !line.starts_with("^ERROR: ") || godot_pattern(line).is_err())
            {
                return Err(
                    "Editor diagnostic policy requires anchored exact error patterns".into(),
                );
            }
            args.extend([
                "--allow-error-policy".to_owned(),
                json!({"version": version, "lines": lines}).to_string(),
            ]);
        }
        (None, None) => (),
        _ => return Err("Editor diagnostics require a reviewed version and error list".into()),
    }
    Ok(args)
}

fn godot_pattern(value: &str) -> Result<&str> {
    if value.len() > 1024
        || !value.starts_with('^')
        || !value.ends_with('$')
        || value.contains(['\n', '\r'])
    {
        return Err("Expected a bounded anchored Godot assertion expression".into());
    }
    Ok(value)
}

fn path_from(directory: &Path, program: &Path) -> PathBuf {
    let mut relative = PathBuf::new();
    for ancestor in directory.ancestors() {
        if let Ok(path) = program.strip_prefix(ancestor) {
            return relative.join(path);
        }
        relative.push("..");
    }
    program.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_cargo_tests_use_the_first_manifest_variant_and_declared_selectors() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        std::fs::create_dir(root.join("api")).unwrap();
        std::fs::write(root.join("api/Cargo.toml"), "").unwrap();
        let components: Value = toml::from_str(
            r#"
            [[rust]]
            manifest = "api/Cargo.toml"
            no_default_features = true
            environment = { SOURCE_REVISION = "{revision}" }

            [[rust]]
            manifest = "api/Cargo.toml"
            features = ["fixture"]

            [[rust_tests]]
            manifest = "api/Cargo.toml"
            suite = "integration"
            selectors = { features = ["integration"], no_default_features = false, lib = true }
        "#,
        )
        .unwrap();
        let plan = react_native_cargo_tests(root, &components).unwrap();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0]["suite"], "integration");
        assert_eq!(
            plan[0]["environment"],
            json!({"SOURCE_REVISION":"{revision}"})
        );
        assert_eq!(
            plan[0]["argv"],
            json!([
                "cargo",
                "test",
                "--locked",
                "--offline",
                "--manifest-path",
                Path::new("api/Cargo.toml"),
                "--features",
                "integration",
                "--lib"
            ])
        );
    }

    #[test]
    fn game_cargo_plan_preserves_nightly_and_staged_binary_context() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        std::fs::create_dir_all(root.join("app/rust")).unwrap();
        std::fs::write(root.join("app/rust/Cargo.toml"), "").unwrap();
        let declaration: Table = toml::from_str(
            r#"
            manifest = "app/rust/Cargo.toml"
            cwd = "app/rust"
            target = "wasm32-unknown-emscripten"
            target_directory = ".artifacts/rust-target"
            toolchain_environment = "RUST_NIGHTLY"
            build_std = true
            profile = "release"
            timeout = 900
            output_directory = "public/artifacts"
            output_names = { engine = "engine.wasm" }
            environment = { RUSTFLAGS = "-C target-feature=+crt-static" }
        "#,
        )
        .unwrap();
        let plan = cargo_steps(root, &declaration).unwrap();
        let build = plan
            .iter()
            .find(|step| step["operation"] == "build")
            .unwrap();
        assert_eq!(build["cwd"], "app/rust");
        assert_eq!(build["toolchain_environment"], "RUST_NIGHTLY");
        assert_eq!(
            build["environment"]["RUSTFLAGS"],
            "-C target-feature=+crt-static"
        );
        assert_eq!(build["timeout_seconds"], 900);
        assert_eq!(
            build["output"],
            json!({"directory":"public/artifacts", "names":{"engine":"engine.wasm"}})
        );
        assert_eq!(
            build["argv"],
            json!([
                "cargo",
                "build",
                "-Zbuild-std",
                "--locked",
                "--offline",
                "--manifest-path",
                "Cargo.toml",
                "--target",
                "wasm32-unknown-emscripten",
                "--target-dir",
                Path::new("../..").join(".artifacts/rust-target"),
                "--release"
            ])
        );
    }

    #[test]
    fn game_conversion_preserves_deferred_checks_and_node_discovery() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        std::fs::create_dir(root.join("app")).unwrap();
        std::fs::write(root.join("app/project.godot"), "").unwrap();
        std::fs::write(root.join("app/board.gd"), "").unwrap();
        let tests: Value = toml::from_str(
            r#"
            [[unit]]
            runner = "godot-check"
            timeout = 180
            policy = { deferred_autoloads = true }
            cases = [{ name = "test-board", path = "app/board.gd" }]

            [[unit]]
            runner = "node-test"
            path = "app"
            pattern = "test_*.mjs"
            args = ["--test-timeout=30000"]
        "#,
        )
        .unwrap();
        let commands = test_commands(root, Some(&tests)).unwrap();
        assert_eq!(
            commands["unit"][0]["argv"],
            json!([
                "akros",
                "godot",
                "check",
                "--project",
                ".",
                "--source",
                "board.gd",
                "--deferred-autoloads",
                "true",
                "--timeout",
                "180"
            ])
        );
        assert_eq!(
            commands["unit"][1]["argv"],
            json!([
                "node",
                "--test",
                "--test-timeout=30000",
                Path::new("app").join("test_*.mjs")
            ])
        );
    }

    #[test]
    fn r_stack_native_conversion_preserves_case_order_and_test_deadlines() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        for path in ["first.py", "second.py", "assertions.gd"] {
            std::fs::write(root.join(path), "").unwrap();
        }
        std::fs::create_dir(root.join("app")).unwrap();
        std::fs::create_dir(root.join("app/integration")).unwrap();
        for path in [
            "app/browser.mjs",
            "app/playwright.config.ts",
            "app/package.json",
        ] {
            std::fs::write(root.join(path), "").unwrap();
        }
        let tests: Value = toml::from_str(
            r#"
            [[integration]]
            runner = "python"
            cases = [{ path = "first.py" }, { path = "second.py", args = ["{binary}"] }]

            [[integration]]
            runner = "bun-test"
            path = "app/integration"

            [[unit]]
            runner = "godot"
            path = "assertions.gd"
            sentinel = "TEST_FAILURES:0"
            timeout = 60
            policy = { assertions_regex = '^TEST_ASSERTIONS_REACHED:([1-9][0-9]*)$' }

            [[e2e]]
            runner = "node-test"
            path = "app/browser.mjs"
            cwd = "app"
            timeout = 120

            [[e2e]]
            runner = "playwright"
            path = "app/playwright.config.ts"
            cwd = "app"

            [[e2e]]
            runner = "python"
            path = "first.py"
            timeout = 5400
        "#,
        )
        .unwrap();
        let commands = test_commands(root, Some(&tests)).unwrap();
        assert_eq!(
            commands["integration"],
            [
                json!({"argv": ["python3", "first.py"], "source": "first.py", "cwd": ".", "timeout_seconds": 300}),
                json!({"argv": ["python3", "second.py", "{binary}"], "source": "second.py", "cwd": ".", "timeout_seconds": 300}),
                json!({"argv": ["bun", "test", "app/integration"], "source": "app/integration", "cwd": ".", "timeout_seconds": 300}),
            ]
        );
        assert_eq!(
            commands["unit"],
            [json!({
                "argv": ["akros", "godot", "test", "--project", ".", "--script", "assertions.gd",
                    "--sentinel", "TEST_FAILURES:0", "--assertions-regex", "^TEST_ASSERTIONS_REACHED:([1-9][0-9]*)$", "--timeout", "60"],
                "source": "assertions.gd", "cwd": ".", "timeout_seconds": 60,
            })]
        );
        assert_eq!(
            commands["e2e"],
            [
                json!({"argv": ["node", "--test", "browser.mjs"], "source": "app/browser.mjs", "cwd": "app", "timeout_seconds": 120}),
                json!({"argv": ["bun", "x", "--no-install", "playwright", "test", "--config", "playwright.config.ts"], "source": "app/playwright.config.ts", "cwd": "app", "timeout_seconds": 900}),
                json!({"argv": ["python3", "first.py"], "source": "first.py", "cwd": ".", "timeout_seconds": 5400}),
            ]
        );
    }
}
