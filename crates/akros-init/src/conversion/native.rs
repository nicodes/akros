use super::{Result, relative, strings, text};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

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
            "runner" | "path" | "cwd" | "timeout" | "args" | "sentinel" | "policy"
        )
    }) {
        return Err(format!("Unsupported native test key {key}").into());
    }
    let runner = text(entry, "runner")?.ok_or("Expected a native test runner")?;
    let path = text(entry, "path")?.ok_or("Expected a native test source")?;
    let cwd = text(entry, "cwd")?.unwrap_or(".");
    if !relative(path) || (cwd != "." && !relative(cwd)) {
        return Err("Test source and working directory must be repository-relative".into());
    }
    let program = root.join(path).canonicalize()?;
    let directory = root.join(cwd).canonicalize()?;
    if !program.starts_with(root)
        || !program.is_file()
        || !directory.starts_with(root)
        || !directory.is_dir()
    {
        return Err("Expected a test program and directory inside the checkout".into());
    }
    let path = path_from(&directory, &program);
    let path = path.to_str().ok_or("Expected a UTF-8 test program path")?;
    let timeout = match entry.get("timeout") {
        Some(value) => value
            .as_integer()
            .filter(|value| (1..=3600).contains(value))
            .ok_or("Test timeout must be a whole number between 1 and 3600 seconds")?,
        None if runner == "godot" => 30,
        None => 300,
    };
    let arguments = strings(entry, "args")?;
    if arguments.iter().any(|argument| argument.contains('\0')) {
        return Err("Native test arguments cannot contain NUL bytes".into());
    }
    let mut argv = match runner {
        "node-test" if !entry.contains_key("sentinel") && !entry.contains_key("policy") => {
            vec!["node".to_owned(), "--test".to_owned(), path.to_owned()]
        }
        "godot" => {
            if !program.starts_with(directory) {
                return Err("Godot scripts must stay inside their project directory".into());
            }
            let sentinel = text(entry, "sentinel")?
                .filter(|value| !value.is_empty() && !value.contains(['\n', '\r']))
                .ok_or("Expected an exact Godot test sentinel")?;
            let mut argv = vec![
                "akros",
                "godot",
                "test",
                "--project",
                ".",
                "--script",
                path,
                "--sentinel",
                sentinel,
            ];
            if let Some(policy) = entry.get("policy") {
                let policy = policy
                    .as_table()
                    .ok_or("Expected a Godot test policy table")?;
                if policy.keys().any(|key| key != "assertions_regex") {
                    return Err("Unsupported Godot assertion policy".into());
                }
                if let Some(pattern) = text(policy, "assertions_regex")? {
                    if pattern.len() > 1024 || !pattern.starts_with('^') || !pattern.ends_with('$')
                    {
                        return Err("Expected a bounded anchored Godot assertion expression".into());
                    }
                    argv.extend(["--assertions-regex", pattern]);
                }
            }
            argv.into_iter().map(str::to_owned).collect::<Vec<_>>()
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
    if runner == "godot" {
        argv.extend(["--timeout".to_owned(), timeout.to_string()]);
        if !arguments.is_empty() {
            argv.push("--".to_owned());
        }
    }
    argv.extend(arguments.into_iter().map(str::to_owned));
    Ok(json!({"argv": argv, "cwd": cwd, "timeout_seconds": timeout}))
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
    fn r_stack_native_conversion_preserves_case_order_and_test_deadlines() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        for path in ["first.py", "second.py", "assertions.gd"] {
            std::fs::write(root.join(path), "").unwrap();
        }
        std::fs::create_dir(root.join("app")).unwrap();
        std::fs::write(root.join("app/browser.mjs"), "").unwrap();
        let tests: Value = toml::from_str(
            r#"
            [[integration]]
            runner = "python"
            cases = [{ path = "first.py" }, { path = "second.py", args = ["{binary}"] }]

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
        "#,
        )
        .unwrap();
        let commands = test_commands(root, Some(&tests)).unwrap();
        assert_eq!(
            commands["integration"],
            [
                json!({"argv": ["python3", "first.py"], "cwd": ".", "timeout_seconds": 300}),
                json!({"argv": ["python3", "second.py", "{binary}"], "cwd": ".", "timeout_seconds": 300}),
            ]
        );
        assert_eq!(
            commands["unit"],
            [json!({
                "argv": ["akros", "godot", "test", "--project", ".", "--script", "assertions.gd",
                    "--sentinel", "TEST_FAILURES:0", "--assertions-regex", "^TEST_ASSERTIONS_REACHED:([1-9][0-9]*)$", "--timeout", "60"],
                "cwd": ".", "timeout_seconds": 60,
            })]
        );
        assert_eq!(
            commands["e2e"],
            [
                json!({"argv": ["node", "--test", "browser.mjs"], "cwd": "app", "timeout_seconds": 120})
            ]
        );
    }
}
