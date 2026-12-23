use crate::{Check, Rule, Scope};
use akros_config::{Error, PIN_PATH, Pin, read_toml};
use std::collections::BTreeSet;
use std::path::Path;
use toml::{Table, Value};

pub(super) const MISE_PATH: &str = "mise.toml";
const LOCK_PATH: &str = "mise.lock";
const AKROS: &str = "github:nicodes/akros";
const REQUIRED: &[&str] = &[
    "help",
    "setup",
    "build",
    "test",
    "test:lint",
    "test:security",
];

pub(super) struct Inputs {
    pub mise: Result<Value, Error>,
    pub lock: Result<Value, Error>,
}

impl Inputs {
    pub fn load(root: &Path) -> Self {
        Self {
            mise: read_toml(root, MISE_PATH),
            lock: read_toml(root, LOCK_PATH),
        }
    }
}

pub(super) fn check(
    check: &mut Check<'_>,
    paths: &BTreeSet<String>,
    inputs: &Inputs,
) -> Option<Vec<String>> {
    let mise = match &inputs.mise {
        Ok(mise) => mise,
        Err(error) => {
            check.report(Rule::Tasks, MISE_PATH, error.to_string());
            return None;
        }
    };
    if !check.root.join("tests").is_dir() {
        check.report(
            Rule::NoEmpty,
            "tests",
            "Add the product's implemented tests",
        );
    }
    if table_path(mise, &["settings", "task", "run_auto_install"]).and_then(Value::as_bool)
        != Some(false)
    {
        check.report_required(
            Rule::NoBuild,
            MISE_PATH,
            1,
            "Set settings.task.run_auto_install to false",
        );
    }
    if let Some(tasks) = mise.get("tasks").and_then(Value::as_table) {
        check_tasks(check, tasks);
    } else {
        check.report(
            Rule::Tasks,
            MISE_PATH,
            "Define a [tasks] table for the app commands",
        );
    }
    if check.config.delivery.is_some()
        && table_path(mise, &["tools", "github:nicodes/komizo"]).is_none()
    {
        check.report_required(
            Rule::Mise,
            MISE_PATH,
            1,
            "Pin github:nicodes/komizo in [tools] for Komizo delivery",
        );
    }
    check_tools(check, mise, &inputs.lock);
    let plan = managed_plan(check, inputs, mise);
    for path in paths {
        if ["mise-tasks/", ".mise/tasks/", ".config/mise/tasks/"]
            .iter()
            .any(|directory| path.starts_with(directory))
        {
            check.report(
                Rule::TaskShape,
                path,
                "File tasks require an inspectable task declaration",
            );
        }
    }
    plan
}

fn managed_plan(check: &mut Check<'_>, inputs: &Inputs, mise: &Value) -> Option<Vec<String>> {
    let mismatches = crate::stack::tool_mismatches(check.config, mise, inputs.lock.as_ref().ok());
    let tools_match = mismatches.is_empty();
    for mismatch in mismatches {
        check.report_required(Rule::Mise, MISE_PATH, 1, mismatch);
    }
    check.config.stack_version?;
    let validation = inputs
        .lock
        .as_ref()
        .map_err(ToString::to_string)
        .and_then(|_| crate::stack::plan(check.config, mise));
    match validation {
        Ok(plan) => tools_match.then_some(plan),
        Err(error) => {
            check.report_required(Rule::Mise, MISE_PATH, 1, error);
            None
        }
    }
}

fn check_tasks(check: &mut Check<'_>, tasks: &Table) {
    for &name in REQUIRED {
        if tasks
            .get(name)
            .and_then(|task| task.get("description"))
            .and_then(Value::as_str)
            .is_none_or(|description| description.trim().is_empty())
        {
            check.report(
                Rule::Tasks,
                MISE_PATH,
                format!("Define task {name} with a description"),
            );
        }
    }
    if let Some(help) = tasks.get("help") {
        let commands = strings(help.get("run"));
        if commands.len() != 1 || !static_help(commands[0]) {
            check.report(
                Rule::Help,
                MISE_PATH,
                "Give help a single literal printf or echo command",
            );
        }
    }
    let test_dependencies = task_dependencies(tasks, "test");
    for (name, task) in tasks {
        if task.get("file").is_some()
            || task.get("wait_for").is_some_and(|targets| {
                task_references(Some(targets), true)
                    .iter()
                    .any(|target| !tasks.contains_key(*target))
            })
        {
            check.report(
                Rule::TaskShape,
                MISE_PATH,
                format!("Use an inspectable file or wait_for task definition in {name}"),
            );
        }
        let commands = strings(task.get("run").or_else(|| task.as_str().map(|_| task)));
        let dependencies = task_dependencies(tasks, name);
        let no_command = commands
            .iter()
            .all(|command| matches!(command.trim(), "" | ":" | "true" | "exit 0"));
        if no_command && dependencies.is_empty() {
            check.report(
                Rule::NoEmpty,
                MISE_PATH,
                format!("Give {name} an implemented command or dependency"),
            );
        }
        if !(name == "test" || name.starts_with("test:")) {
            continue;
        }
        if check.config.stack_version.is_some() && dependencies.contains(&"test") {
            check.report_required(
                Rule::Tasks,
                MISE_PATH,
                1,
                format!("{name} must not invoke the managed test task"),
            );
        }
        if dependencies.iter().any(|dependency| {
            *dependency == "build" || dependency.starts_with("build:") || *dependency == "setup"
        }) || commands.iter().any(|command| is_build_or_install(command))
        {
            check.report_scoped(
                Rule::NoBuild,
                MISE_PATH,
                1,
                Some(Scope::Task(name)),
                format!("Move the build or install out of the {name} test task"),
            );
        }
        if name != "test"
            && check.config.stack_version.is_none()
            && !matches!(name.as_str(), "test:integration" | "test:e2e")
            && !test_dependencies.contains(&name.as_str())
        {
            check.report(
                Rule::Tasks,
                MISE_PATH,
                format!("Run {name} from the test task"),
            );
        }
    }
}

fn task_dependencies<'a>(tasks: &'a Table, name: &'a str) -> Vec<&'a str> {
    let mut pending = vec![name];
    let mut result = Vec::new();
    while let Some(name) = pending.pop() {
        let Some(task) = tasks.get(name) else {
            continue;
        };
        let dependencies = ["depends", "depends_post"]
            .into_iter()
            .flat_map(|key| task_references(task.get(key), true));
        let invoked = task_references(task.get("run"), false);
        for dependency in dependencies.chain(invoked) {
            if !result.contains(&dependency) {
                result.push(dependency);
                pending.push(dependency);
            }
        }
    }
    result
}

fn task_references(value: Option<&Value>, dependencies: bool) -> Vec<&str> {
    match value {
        Some(Value::Array(values)) => values
            .iter()
            .flat_map(|value| task_references(Some(value), dependencies))
            .collect(),
        Some(Value::Table(fields)) => fields
            .get("task")
            .and_then(Value::as_str)
            .into_iter()
            .collect(),
        Some(Value::String(command)) if dependencies => command
            .split_ascii_whitespace()
            .next()
            .into_iter()
            .collect(),
        Some(Value::String(command)) => mise_invocation(command).into_iter().collect(),
        _ => Vec::new(),
    }
}

fn mise_invocation(command: &str) -> Option<&str> {
    let mut parts = command.split_ascii_whitespace();
    if parts.next()? != "mise" || !matches!(parts.next()?, "run" | "r") {
        return None;
    }
    let name = parts.next()?.trim_matches(['\'', '"']);
    (!name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":_-".contains(&byte)))
    .then_some(name)
}

fn strings(value: Option<&Value>) -> Vec<&str> {
    match value {
        Some(Value::String(value)) => vec![value],
        Some(Value::Array(values)) => values.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn static_help(command: &str) -> bool {
    let command = command.trim_start();
    if !command.starts_with("printf ") && !command.starts_with("echo ") {
        return false;
    }
    let mut quote = None;
    for character in command.chars() {
        match (quote, character) {
            (None, '\'' | '"') => quote = Some(character),
            (Some(current), character) if current == character => quote = None,
            (None | Some('"'), '$' | '`') | (None, ';' | '&' | '|' | '<' | '>' | '\n') => {
                return false;
            }
            _ => {}
        }
    }
    quote.is_none()
}

fn is_build_or_install(command: &str) -> bool {
    let command = command
        .split_ascii_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    [
        "mise run build",
        "mise run setup",
        "mise install",
        "cargo build",
        "cargo install",
        "npm run build",
        "npm install",
        "npm ci",
        "akros package",
        " --export-release",
        " --export-debug",
    ]
    .iter()
    .any(|forbidden| command.contains(forbidden))
}

fn table_path<'a>(table: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(table, |value, key| value.get(key))
}

fn check_tools(check: &mut Check<'_>, mise: &Value, lock: &Result<Value, Error>) {
    let Some(tools) = mise.get("tools").and_then(Value::as_table) else {
        check.report(Rule::Mise, MISE_PATH, "Declare the app's pinned tools");
        return;
    };
    if !tools.contains_key("gh") {
        check.report(Rule::Mise, MISE_PATH, "Declare gh as a pinned tool");
    }
    if let Some(spec) = tools.get(AKROS) {
        check_second_akros(check, MISE_PATH, spec);
    }
    if let Some(spec) = lock
        .as_ref()
        .ok()
        .and_then(|lock| table_path(lock, &["tools", AKROS]))
    {
        check_second_akros(check, LOCK_PATH, spec);
    }
    match lock {
        Ok(lock) => {
            for (name, spec) in tools.iter().filter(|(name, _)| *name != AKROS) {
                if let Some(locked) = table_path(lock, &["tools", name]) {
                    for version in versions(spec) {
                        if version.starts_with("ref:") || version.starts_with("path:") {
                            continue;
                        }
                        if !versions(locked).iter().any(|locked| {
                            locked.trim_start_matches('v') == version.trim_start_matches('v')
                        }) {
                            check.report(
                                Rule::MiseVersion,
                                LOCK_PATH,
                                format!("Lock {name} to the declared version {version}"),
                            );
                        }
                    }
                } else {
                    check.report(
                        Rule::Mise,
                        LOCK_PATH,
                        format!("Run mise lock to lock {name}"),
                    );
                }
            }
        }
        Err(error) => check.report(Rule::Mise, LOCK_PATH, format!("Run mise lock ({error})")),
    }
}

/// Dependabot updates only the action, so a second version of Akros becomes a different one.
fn check_second_akros(check: &mut Check<'_>, path: &str, spec: &Value) {
    let second = versions(spec).join(", ");
    let pin = Pin::load(check.root)
        .map(|pin| format!(" {}", pin.tag().as_str().trim_start_matches('v')))
        .unwrap_or_default();
    check.report(
        Rule::MiseVersion,
        path,
        format!(
            "Delete the entry {AKROS} {second}. Only {PIN_PATH} selects the version of Akros, now{pin}"
        ),
    );
}

pub(super) fn versions(value: &Value) -> Vec<&str> {
    match value {
        Value::Array(values) => values.iter().flat_map(versions).collect(),
        Value::Table(table) => table.get("version").map_or_else(Vec::new, versions),
        Value::String(version) => vec![version],
        _ => Vec::new(),
    }
}
