use crate::tasks::versions;
use akros_config::{Config, Sdk, read_toml};
use std::collections::BTreeMap;
use std::path::Path;
use toml::{Table, Value};

pub(super) const ENGINE: &str = Sdk::Godot.tool();
const TESTS: &[&str] = &[
    "test:lint",
    "test:unit",
    "test:godot",
    "test:security",
    "test:integration",
    "test:e2e",
];

pub(super) fn expected(config: &Config) -> BTreeMap<String, String> {
    let mut requirements = config.tool_versions.clone();
    for key in config.managed_sdk_tools() {
        let source = match key {
            ENGINE => include_str!("../../../templates/godot-game/mise.toml"),
            "rust" => include_str!("../../../templates/rust-cli/mise.toml"),
            "node" | "bun" => include_str!("../../../templates/react-native/mise.toml"),
            "actionlint" => include_str!("../../../templates/github-actions/mise.toml"),
            _ => unreachable!("unsupported managed SDK {key}"),
        };
        let template: Value = toml::from_str(source).expect("embedded Mise template is valid TOML");
        let pin = versions(&template["tools"][key])[0];
        requirements.insert(key.to_owned(), pin.to_owned());
    }
    requirements
}

fn exact(value: Option<&Value>, expected: &str) -> bool {
    value.is_some_and(|v| versions(v) == [expected])
}

pub(super) fn tool_mismatches(config: &Config, mise: &Value, lock: Option<&Value>) -> Vec<String> {
    let mut mismatches = Vec::new();
    for (key, pin) in expected(config) {
        let tool = mise.get("tools").and_then(|v| v.get(&key));
        if key == ENGINE && config.managed_sdk_tools().any(|sdk| sdk == ENGINE) {
            let version = pin.trim_end_matches("-stable");
            let env = mise.get("env").and_then(|v| v.get("GODOT_VERSION"));
            if (env.is_some() || tool.is_none()) && env.and_then(Value::as_str) != Some(version) {
                mismatches.push(format!(
                    "Set GODOT_VERSION to {version} or install {key} {pin}"
                ));
            }
            if tool.is_none() {
                continue;
            }
        }
        let locked = lock
            .and_then(|lock| lock.get("tools"))
            .and_then(|v| v.get(&key));
        if !exact(tool, &pin) || !exact(locked, &pin) {
            mismatches.push(format!("Pin {key} to {pin} in mise.toml and mise.lock"));
        }
    }
    mismatches
}

pub(super) fn plan(config: &Config, mise: &Value) -> Result<Vec<String>, String> {
    let tasks = mise
        .get("tasks")
        .and_then(Value::as_table)
        .ok_or("Missing tasks")?;
    let caller = tasks
        .get("test")
        .and_then(Value::as_table)
        .ok_or("Missing test task")?;
    if caller.get("run").and_then(Value::as_str) != Some(config.test_command())
        || caller
            .keys()
            .any(|name| !matches!(name.as_str(), "description" | "run"))
    {
        return Err(format!(
            "Use only a description and run = {:?} for tasks.test",
            config.test_command()
        ));
    }
    let groups = groups(tasks)?;
    let Some(order) = &config.test_order else {
        return Ok(groups);
    };
    let mut remaining = std::collections::BTreeSet::from_iter(groups.iter());
    for name in order.first.iter().chain(&order.last) {
        if !remaining.remove(name) {
            return Err(format!(
                "Unknown or repeated test group in test_order: {name}"
            ));
        }
    }
    Ok(order
        .first
        .iter()
        .chain(groups.iter().filter(|name| remaining.contains(*name)))
        .chain(&order.last)
        .cloned()
        .collect())
}

fn groups(tasks: &Table) -> Result<Vec<String>, String> {
    for name in ["test:lint", "test:security"] {
        if !tasks.contains_key(name) {
            return Err(format!("Missing {name}"));
        }
    }
    let mut names = Vec::new();
    for name in tasks.keys().filter(|key| key.starts_with("test:")) {
        if !name.split(':').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        }) {
            return Err(format!("Unsupported test task name {name}"));
        }
        names.push(name.clone());
    }
    names.sort_by_key(|name| TESTS.iter().position(|&t| t == name).unwrap_or(TESTS.len()));
    Ok(names)
}

pub fn test_plan(root: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let config = Config::load(root)?;
    if config.stack_version != Some(1) {
        return Err(if config.version == 2 {
            "Set managed_tests = true in akros.toml to use managed tests"
        } else {
            "Set stack_version = 1 in akros.toml to use managed tests"
        }
        .into());
    }
    let mise = read_toml(root, "mise.toml")?;
    let lock = read_toml(root, "mise.lock")?;
    let mismatches = tool_mismatches(&config, &mise, Some(&lock));
    if !mismatches.is_empty() {
        return Err(mismatches.join("\n").into());
    }
    Ok(plan(&config, &mise)?)
}
