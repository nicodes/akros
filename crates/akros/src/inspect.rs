use crate::runtime;
use serde_json::Value;
use std::env;
use std::ffi::OsString;
use std::process::ExitCode;

const USAGE: &str = "Usage: akros inspect [--format json]";

pub(super) fn run(arguments: &[OsString]) -> ExitCode {
    let json = match arguments {
        [] => false,
        [help] if help == "--help" || help == "-h" => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        [format, value] if format == "--format" && value == "json" => true,
        [format] if format == "--format=json" => true,
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(64);
        }
    };
    let report = akros_check::inspect(
        env::current_dir()
            .ok()
            .as_deref()
            .and_then(akros_check::find_root),
        runtime::VERSION,
        runtime::BUILD_SHA,
    );
    if json {
        println!("{report}");
    } else {
        display(&report);
    }
    ExitCode::from(u8::from(report["ok"] != true))
}

pub(super) fn display(report: &Value) {
    if let Some(project) = report.get("project").filter(|v| v.is_object()) {
        println!(
            "{} · {} · {}",
            field(&project["name"]),
            field(&project["kind"]),
            field(&project["component"])
        );
    }
    let evaluator = &report["evaluator"];
    let pin = &report["action_pin"];
    if let Some(tag) = pin["tag"].as_str() {
        println!("Akros {} (app pin {tag})", field(&evaluator["version"]));
        if evaluator["matches_action_pin"] != true {
            println!("Run akros check with the pinned version for an authoritative result.");
        }
    } else {
        println!("Akros {}", field(&evaluator["version"]));
    }
    let stack = &report["stack"];
    if let Some(name) = stack["name"].as_str() {
        println!(
            "{name} · {}",
            match stack["version"].as_u64() {
                Some(version) => format!("stack {version}"),
                None => "unmanaged tests".to_owned(),
            }
        );
    }
    for recipe in report["recipes"].as_array().into_iter().flatten() {
        println!(
            "{} · {} at {}",
            field(&recipe["id"]),
            field(&recipe["name"]),
            field(&recipe["path"])
        );
        for ingredient in recipe["ingredients"].as_array().into_iter().flatten() {
            println!(
                "  {} ({})",
                field(&ingredient["name"]),
                field(&ingredient["source"])
            );
        }
    }
    if let Some(delivery) = report["delivery"].as_str() {
        println!("Delivery via {delivery}");
    }
    if let Some(commands) = report["commands"].as_object().filter(|map| !map.is_empty()) {
        println!("Mise tasks");
        println!(
            "  {}",
            commands.keys().cloned().collect::<Vec<_>>().join(", ")
        );
    }
    if let Some(tests) = report["tests"].as_array() {
        println!("Managed test order");
        println!(
            "  {}",
            tests.iter().map(field).collect::<Vec<_>>().join(" → ")
        );
    }
    if let Some(findings) = report["findings"].as_array() {
        for finding in findings {
            println!(
                "{} {} {}:{} — {}",
                field(&finding["severity"]),
                field(&finding["rule"]),
                field(&finding["path"]),
                finding["line"],
                field(&finding["message"])
            );
            println!("  {}", field(&finding["fix"]));
        }
    }
    let error = &report["error"];
    if error.is_object() {
        println!("{}\n  {}", field(&error["message"]), field(&error["fix"]));
    }
}

fn field(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .escape_debug()
        .to_string()
}
