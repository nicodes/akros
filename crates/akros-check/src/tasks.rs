use crate::{Check, Rule};
use akros_config::read_toml;
use toml::{Table, Value};

const MISE_PATH: &str = "mise.toml";
const LOCK_PATH: &str = "mise.lock";
const REQUIRED: &[&str] = &[
    "help",
    "setup",
    "build",
    "test",
    "test:lint",
    "test:security",
];

pub(super) fn check(check: &mut Check<'_>) {
    let mise = match read_toml(check.root, MISE_PATH) {
        Ok(mise) => mise,
        Err(error) => {
            check.report(Rule::Tasks, MISE_PATH, error.to_string());
            return;
        }
    };
    if !check.root.join("tests").is_dir() {
        check.report(
            Rule::NoEmpty,
            "tests",
            "Add the product's implemented tests",
        );
    }
    if table_path(&mise, &["settings", "task", "run_auto_install"]).and_then(Value::as_bool)
        != Some(false)
    {
        check.report(
            Rule::NoBuild,
            MISE_PATH,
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
    check_tools(check, &mise);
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
        if dependencies.iter().any(|dependency| {
            *dependency == "build" || dependency.starts_with("build:") || *dependency == "setup"
        }) || commands.iter().any(|command| is_build_or_install(command))
        {
            check.report(
                Rule::NoBuild,
                MISE_PATH,
                format!("Move the build or install out of the {name} test task"),
            );
        }
        if name != "test"
            && !matches!(name.as_str(), "test:integration" | "test:e2e")
            && !test_dependencies.contains(&name.as_str())
            && !tasks
                .get("test")
                .and_then(|task| task.get("run"))
                .is_some_and(|run| {
                    strings(Some(run))
                        .iter()
                        .any(|command| command.split_ascii_whitespace().any(|word| word == name))
                })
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
        for dependency in strings(tasks.get(name).and_then(|task| task.get("depends"))) {
            if !result.contains(&dependency) {
                result.push(dependency);
                pending.push(dependency);
            }
        }
    }
    result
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

fn check_tools(check: &mut Check<'_>, mise: &Value) {
    let Some(tools) = mise.get("tools").and_then(Value::as_table) else {
        check.report(Rule::Mise, MISE_PATH, "Declare the app's pinned tools");
        return;
    };
    for name in ["github:nicodes/akros", "gh"] {
        if !tools.contains_key(name) {
            check.report(
                Rule::Mise,
                MISE_PATH,
                format!("Declare {name} as a pinned tool"),
            );
        }
    }
    match read_toml(check.root, LOCK_PATH) {
        Ok(lock) => {
            for name in tools.keys() {
                if table_path(&lock, &["tools", name]).is_none() {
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
