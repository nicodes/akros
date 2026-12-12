use crate::tasks::versions;
use akros_config::{Config, Stack, read_toml};
use std::path::Path;
use toml::{Table, Value};

pub(super) const ENGINE: &str = "github:godotengine/godot";
const TESTS: &[&str] = &[
    "test:lint",
    "test:unit",
    "test:godot",
    "test:security",
    "test:integration",
    "test:e2e",
];

pub(super) fn expected(stack: Stack) -> (&'static str, &'static [&'static str]) {
    match stack {
        Stack::GodotGame | Stack::GodotAddon => (
            include_str!("../../../templates/godot-game/mise.toml"),
            &[ENGINE],
        ),
        Stack::RustCli => (
            include_str!("../../../templates/rust-cli/mise.toml"),
            &["rust"],
        ),
        Stack::ReactNative => (
            include_str!("../../../templates/react-native/mise.toml"),
            &["node", "bun"],
        ),
        Stack::GithubActions => (
            include_str!("../../../templates/github-actions/mise.toml"),
            &["actionlint"],
        ),
    }
}

fn exact(value: Option<&Value>, expected: &str) -> bool {
    value.is_some_and(|v| versions(v) == [expected])
}

pub(super) fn validate(config: &Config, mise: &Value, lock: &Value) -> Result<Vec<String>, String> {
    let (source, keys) = expected(config.stack);
    let defaults: Value = toml::from_str(source).map_err(|e| e.to_string())?;
    for &key in keys {
        let pin = versions(&defaults["tools"][key])[0];
        let tool = mise.get("tools").and_then(|v| v.get(key));
        if key == ENGINE {
            let version = pin.trim_end_matches("-stable");
            let env = mise.get("env").and_then(|v| v.get("GODOT_VERSION"));
            if (env.is_some() || tool.is_none()) && env.and_then(Value::as_str) != Some(version) {
                return Err(format!(
                    "Set GODOT_VERSION to {version} or install {key} {pin}"
                ));
            }
            if tool.is_none() {
                continue;
            }
        }
        let locked = lock.get("tools").and_then(|v| v.get(key));
        if !exact(tool, pin) || !exact(locked, pin) {
            return Err(format!("Pin {key} to {pin} in mise.toml and mise.lock"));
        }
    }
    let tasks = mise
        .get("tasks")
        .and_then(Value::as_table)
        .ok_or("Missing tasks")?;
    let caller = tasks
        .get("test")
        .and_then(Value::as_table)
        .ok_or("Missing test task")?;
    if caller.get("run").and_then(Value::as_str) != Some("akros stack test")
        || caller
            .keys()
            .any(|name| !matches!(name.as_str(), "description" | "run"))
    {
        return Err("Use only a description and run = \"akros stack test\" for tasks.test".into());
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
        return Err("Set stack_version = 1 in akros.toml to use managed tests".into());
    }
    let mise = read_toml(root, "mise.toml")?;
    let lock = read_toml(root, "mise.lock")?;
    Ok(validate(&config, &mise, &lock)?)
}
