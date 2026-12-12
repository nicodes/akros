use crate::{Finding, Severity, check_loaded, stack, tasks};
use akros_config::{CONFIG_PATH, Config, Pin};
use serde_json::{Map, Value, json};
use std::path::Path;

/// Describe the repository with the running Akros version, without bootstrapping any tools.
pub fn inspect(root: Option<&Path>, evaluator_version: &str, evaluator_commit: &str) -> Value {
    let mut report = json!({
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
    report["stack"] = json!({
        "name": config.stack.as_str(),
        "version": config.stack_version,
        "delivery": config.delivery.map(|_| "komizo")
    });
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
    json!({"path": path, "message": message, "fix": fix})
}

fn tools(config: Option<&Config>, inputs: &tasks::Inputs) -> Map<String, Value> {
    let selected = config.map_or(&[][..], |config| stack::expected(config.stack).1);
    let mise = inputs.mise.as_ref().ok();
    let lock = inputs.lock.as_ref().ok();
    let mut output = Map::new();
    for name in ["github:nicodes/akros", "github:nicodes/komizo"]
        .into_iter()
        .chain(selected.iter().copied())
    {
        let declared = mise
            .and_then(|mise| mise.get("tools"))
            .and_then(|tools| tools.get(name));
        let locked = lock
            .and_then(|lock| lock.get("tools"))
            .and_then(|tools| tools.get(name));
        if name == stack::ENGINE
            && declared.is_none()
            && let Some(version) = mise
                .and_then(|mise| mise.get("env"))
                .and_then(|env| env.get("GODOT_VERSION"))
                .and_then(toml::Value::as_str)
        {
            output.insert(
                "godot".into(),
                json!({
                    "source": "mise.toml:env.GODOT_VERSION", "declared": [version]
                }),
            );
        } else if declared.is_some() || locked.is_some() {
            let platforms = locked
                .and_then(toml::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(toml::Value::as_table)
                .flat_map(|entry| entry.keys())
                .filter_map(|key| key.strip_prefix("platforms."))
                .collect::<std::collections::BTreeSet<_>>();
            output.insert(
                name.into(),
                json!({
                    "source": "mise.toml:tools",
                    "declared": declared.map(tasks::versions).unwrap_or_default(),
                    "locked": locked.map(tasks::versions).unwrap_or_default(),
                    "platforms": platforms
                }),
            );
        }
    }
    output
}
