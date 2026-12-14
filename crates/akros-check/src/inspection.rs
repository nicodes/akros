use crate::{Finding, Severity, check_loaded, stack, tasks};
use akros_config::{CONFIG_PATH, Config, Pin};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::Path;

/// Describe the repository with the running Akros version, without bootstrapping any tools.
pub fn inspect(root: Option<&Path>, evaluator_version: &str, evaluator_commit: &str) -> Value {
    let mut report = describe(root, evaluator_version, evaluator_commit);
    let mut capabilities: Vec<_> = report["commands"]
        .as_object()
        .into_iter()
        .flat_map(|commands| commands.keys())
        .cloned()
        .collect();
    capabilities.sort();
    report["capabilities"] = json!(capabilities);
    let mut actions = Vec::new();
    if let Some(error) = report.get("error") {
        actions.push(error.clone());
    }
    for finding in report["findings"].as_array().into_iter().flatten() {
        actions.push(json!({"code":finding["rule"], "severity":finding["severity"], "path":finding["path"], "line":finding["line"], "fix":finding["fix"]}));
    }
    report["configuration_health"] = json!(if report["ok"] != true {
        "invalid"
    } else if actions.is_empty() {
        "valid"
    } else {
        "warnings"
    });
    report["recommended_actions"] = Value::Array(actions);
    report
}

fn describe(root: Option<&Path>, evaluator_version: &str, evaluator_commit: &str) -> Value {
    let mut report = json!({
        "project":null,
        "version": 1,
        "ok": false,
        "evaluator": {
            "version": evaluator_version,
            "commit": Some(evaluator_commit).filter(|commit| !commit.is_empty()),
            "matches_action_pin": null
        },
        "action_pin": null,
        "stack": null,
        "commands": {},
        "tests": null,
        "tools": {},
        "findings": []
    });
    let Some(root) = root else {
        report["error"] = diagnostic(
            CONFIG_PATH,
            "No akros.toml found in this directory or its parents",
            "Run this command from an Akros app checkout",
        );
        return report;
    };
    if let Ok(pin) = Pin::load(root) {
        report["action_pin"] = json!({"tag": pin.tag().as_str(), "commit": pin.sha()});
        if !evaluator_commit.is_empty() {
            report["evaluator"]["matches_action_pin"] =
                json!(evaluator_commit == pin.sha() && evaluator_version == pin.tag().as_str());
        }
    }
    let inputs = tasks::Inputs::load(root);
    if let Some(tasks) = inputs
        .mise
        .as_ref()
        .ok()
        .and_then(|mise| mise.get("tasks"))
        .and_then(toml::Value::as_table)
    {
        report["commands"] = Value::Object(
            tasks
                .keys()
                .filter(|name| {
                    // Mise owns the command body. Only expose literal, safely selectable task names.
                    !name.is_empty()
                        && !name.starts_with('-')
                        && name.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric()
                                || matches!(byte, b':' | b'-' | b'_' | b'.')
                        })
                })
                .map(|name| (name.clone(), json!(["mise", "run", name])))
                .collect(),
        );
    }
    let config = Config::load(root);
    report["tools"] = Value::Object(tools(config.as_ref().ok(), &inputs));
    let config = match config {
        Ok(config) => config,
        Err(error) => {
            report["error"] = diagnostic(
                CONFIG_PATH,
                &error.to_string(),
                "Correct the reported setting in akros.toml",
            );
            return report;
        }
    };
    if let Some(project) = &config.project {
        report["project"] = project.json();
    }
    report["config_version"] = json!(config.version);
    report["delivery"] = json!(config.delivery.map(|_| "komizo"));
    report["managed_tests"] = json!(config.stack_version.is_some());
    report["recipes"] = config.recipe_report();
    if config.version == 1 {
        report["stack"] = json!({
            "name": config.stack.as_str(),
            "version": config.stack_version,
            "delivery": config.delivery.map(|_| "komizo")
        });
    }
    match check_loaded(root, &config, &inputs) {
        Ok(result) => {
            report["findings"] = json!(
                result
                    .findings
                    .iter()
                    .map(Finding::json)
                    .collect::<Vec<_>>()
            );
            report["ok"] = json!(
                result
                    .findings
                    .iter()
                    .all(|finding| finding.severity != Severity::Error)
            );
            report["tests"] = json!(result.test_plan);
        }
        Err(error) => {
            report["error"] = diagnostic(
                ".",
                &error.to_string(),
                "Make the Git checkout readable and try again",
            );
        }
    }
    report
}

fn diagnostic(path: &str, message: &str, fix: &str) -> Value {
    json!({"code": if path == CONFIG_PATH {"CONFIG_INPUT"} else {"CHECKOUT_INPUT"}, "severity":"error","path": path, "message": message, "fix": fix})
}

fn tools(config: Option<&Config>, inputs: &tasks::Inputs) -> Map<String, Value> {
    let expected = config.map(stack::expected).unwrap_or_default();
    let selected = config.map_or(&[][..], |config| config.stack.sdk_tools());
    let mise = inputs.mise.as_ref().ok();
    let lock = inputs.lock.as_ref().ok();
    let mut output = Map::new();
    let managed_engine =
        config.is_some_and(|config| config.managed_sdk_tools().any(|sdk| sdk == stack::ENGINE));
    let names: BTreeSet<_> = ["github:nicodes/akros", "github:nicodes/komizo"]
        .into_iter()
        .chain(selected.iter().copied())
        .chain(
            config
                .into_iter()
                .flat_map(|c| c.recipes.iter().flat_map(|r| r.sdk_tools().iter().copied())),
        )
        .chain(expected.keys().map(String::as_str))
        .collect();
    for name in names {
        let declared = mise
            .and_then(|mise| mise.get("tools"))
            .and_then(|tools| tools.get(name));
        let locked = lock
            .and_then(|lock| lock.get("tools"))
            .and_then(|tools| tools.get(name));
        let mut pin = expected.get(name).map(String::as_str);
        if name == stack::ENGINE
            && (managed_engine || (pin.is_none() && declared.is_none()))
            && !expected.contains_key("godot")
            && let Some(version) = mise
                .and_then(|mise| mise.get("env"))
                .and_then(|env| env.get("GODOT_VERSION"))
                .and_then(toml::Value::as_str)
        {
            let env_pin = pin.map(|pin| pin.trim_end_matches("-stable"));
            output.insert(
                "godot".into(),
                json!({
                    "source": "mise.toml:env.GODOT_VERSION",
                    "declared": [version],
                    "locked": [],
                    "expected": env_pin.into_iter().collect::<Vec<_>>(),
                    "platforms": []
                }),
            );
            if declared.is_none() {
                pin = None;
            }
        }
        if declared.is_some() || locked.is_some() || pin.is_some() {
            let platforms = locked
                .and_then(toml::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(toml::Value::as_table)
                .flat_map(|entry| entry.keys())
                .filter_map(|key| key.strip_prefix("platforms."))
                .collect::<BTreeSet<_>>();
            output.insert(
                name.into(),
                json!({
                    "source": "mise.toml:tools",
                    "declared": declared.map(tasks::versions).unwrap_or_default(),
                    "locked": locked.map(tasks::versions).unwrap_or_default(),
                    "expected": pin.into_iter().collect::<Vec<_>>(),
                    "platforms": platforms
                }),
            );
        }
    }
    output
}
