use crate::runtime;
use clap::{Arg, ArgAction, Command};
use serde_json::{Value, json};
use std::env;
use std::ffi::OsString;
use std::path::Path;
use std::process::{ExitCode, Stdio};

const PHASES: [&str; 4] = ["setup", "build", "test", "dev"];
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn cli(command: &str) -> Command {
    let mut cli = Command::new("akros")
        .bin_name(format!("akros {command}"))
        .arg(Arg::new("format").long("format").value_parser(["json"]));
    if command == "plan" {
        cli = cli.arg(Arg::new("phase").value_parser(PHASES));
    }
    if command != "doctor" {
        cli = cli
            .arg(
                Arg::new("recipe")
                    .long("recipe")
                    .value_name("ID")
                    .help("Prefer this recipe's scoped task when available"),
            )
            .arg(
                Arg::new("since").long("since").value_name("REV").conflicts_with_all(["recipe","changed"])
                    .help("Include committed, working tree and untracked changes since a local revision"),
            )
            .arg(
                Arg::new("changed")
                    .long("changed")
                    .action(ArgAction::Append)
                    .value_name("PATH")
                    .conflicts_with("recipe")
                    .help(
                        "Select a local task for changes within one recipe. Repeat for each path",
                    ),
            );
    }
    cli
}

pub(super) fn run(command: &str, arguments: &[OsString]) -> ExitCode {
    let json = arguments.iter().any(|a| a == "--format=json")
        || arguments
            .windows(2)
            .any(|w| w[0] == "--format" && w[1] == "json");
    let args = match cli(command).try_get_matches_from(
        std::iter::once(OsString::from("akros")).chain(arguments.iter().cloned()),
    ) {
        Ok(args) => args,
        Err(e) if !e.use_stderr() => {
            let _ = e.print();
            return ExitCode::SUCCESS;
        }
        Err(e) => return failure(json, e.to_string(), 64),
    };
    match evaluate(command, &args, json) {
        Ok(report) => {
            if json {
                println!("{report}");
            } else if command == "doctor" {
                crate::inspect::display(&report);
                println!("Mise on PATH · {}", report["mise_available"]);
            } else if command == "plan" {
                println!("{}", report["reason"].as_str().unwrap_or_default());
                for step in report["steps"].as_array().into_iter().flatten() {
                    println!("mise run {}", step["task"].as_str().unwrap_or_default());
                }
            }
            if report["ok"] != true {
                if !json {
                    eprintln!(
                        "error: {}",
                        report["error"]
                            .as_str()
                            .or_else(|| report["error"]["message"].as_str())
                            .unwrap_or("Review akros inspect before proceeding")
                    );
                }
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => failure(json, e.to_string(), 1),
    }
}

fn failure(json: bool, error: String, code: u8) -> ExitCode {
    if json {
        println!("{}", json!({"version":1,"ok":false,"error":error}));
    } else {
        eprintln!("error: {error}");
    }
    ExitCode::from(code)
}

fn evaluate(command: &str, args: &clap::ArgMatches, structured: bool) -> Result<Value> {
    let cwd = env::current_dir()?;
    let root = akros_check::find_root(&cwd)
        .ok_or("No akros.toml found in this directory or its parents")?;
    let mut info = akros_check::inspect(Some(root), runtime::VERSION, runtime::BUILD_SHA);
    if command == "doctor" {
        let mise = env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .any(|dir| executable(&dir.join(format!("mise{}", env::consts::EXE_SUFFIX))));
        info["mise_available"] = mise.into();
        info["ok"] = json!(info["ok"] == true && mise);
        if !mise {
            info["recommended_actions"]
                .as_array_mut()
                .unwrap()
                .push(json!({"code":"MISE_MISSING","fix":"Install Mise and put it on PATH"}));
        }
        return Ok(info);
    }
    if let Some(error) = info["error"]["message"].as_str() {
        return Err(error.to_owned().into());
    }
    let phase = if command == "plan" {
        args.get_one::<String>("phase").map(String::as_str)
    } else {
        Some(command)
    };
    let diff = args
        .get_one::<String>("since")
        .map(|r| crate::fleet::changed_paths(root, r))
        .transpose()?;
    let changed = args
        .get_many::<String>("changed")
        .into_iter()
        .flatten()
        .chain(diff.iter().flatten())
        .map(String::as_str)
        .collect::<Vec<_>>();
    let mut plan = build_plan(
        &info,
        phase,
        args.get_one::<String>("recipe").map(String::as_str),
        &changed,
    )?;
    if !changed.is_empty() || diff.is_some() {
        plan["changed_paths"] = json!(changed);
    }
    if command == "plan" {
        return Ok(plan);
    }
    if env::var_os("AKROS_RUNNING_PHASE").is_some() || env::var_os("AKROS_RUNNING_TESTS").is_some()
    {
        return Err("Recursive Akros lifecycle invocation".into());
    }
    let task = plan["steps"][0]["task"]
        .as_str()
        .ok_or("Missing task")?
        .to_owned();
    let mut child = std::process::Command::new("mise");
    child
        .current_dir(root)
        .args(["run", &task])
        .env_remove("AKROS_DELEGATED")
        .env("AKROS_RUNNING_PHASE", command);
    if structured {
        child.stdout(Stdio::from(std::io::stderr()));
    }
    let status = child
        .status()
        .map_err(|e| format!("Could not run mise for {task}: {e}"))?;
    plan["ok"] = status.success().into();
    plan["exit_code"] = status.code().into();
    if !status.success() {
        plan["error"] = format!("{task} failed with {status}").into();
    }
    Ok(plan)
}

fn executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    meta.is_file()
}

fn build_plan(
    info: &Value,
    phase: Option<&str>,
    id: Option<&str>,
    changes: &[&str],
) -> Result<Value> {
    let recipes = info["recipes"]
        .as_array()
        .ok_or("Missing recipe inventory")?;
    let commands = info["commands"]
        .as_object()
        .ok_or("Missing task inventory")?;
    let mut selected = id;
    if let Some(id) = id
        && !recipes.iter().any(|r| r["id"] == id)
    {
        return Err(format!("Unknown recipe {id:?}. Run akros inspect to list recipe IDs").into());
    }
    let mut reason = "Run the repository tasks";
    if !changes.is_empty() {
        let mut affected = std::collections::BTreeSet::new();
        let mut shared = false;
        for path in changes {
            if !akros_config::is_relative_path(path)
                || path.contains('\\')
                || path.contains(':')
                || path.chars().any(char::is_control)
            {
                return Err(format!("Invalid repository-relative path {path:?}").into());
            }
            let mut matched = false;
            for recipe in recipes {
                let dir = recipe["path"].as_str().ok_or("Missing recipe directory")?;
                if dir != "."
                    && (*path == dir || path.strip_prefix(dir).is_some_and(|p| p.starts_with('/')))
                {
                    matched = true;
                    affected.insert(recipe["id"].as_str().ok_or("Missing recipe ID")?);
                }
            }
            shared |= !matched;
        }
        if !shared && affected.len() == 1 && !recipes.iter().any(|r| r["path"] == ".") {
            selected = affected.first().copied();
        } else {
            reason = "Shared, overlapping or unowned paths require repository tasks";
        }
    }
    let mut steps = Vec::new();
    let phases = phase.as_slice();
    let mut scoped = false;
    for &task in if phases.is_empty() {
        &PHASES[..3]
    } else {
        phases
    } {
        let mut name = task.to_owned();
        let mut scope = None;
        if let Some(id) = selected {
            let candidate = format!("recipe:{id}:{task}");
            if task != "setup" && commands.contains_key(&candidate) {
                name = candidate;
                scope = Some(id);
                scoped = true;
            }
        }
        let argv = commands
            .get(&name)
            .ok_or_else(|| format!("No {name} task declared in mise.toml"))?;
        steps.push(json!({"task":name,"recipe":scope,"argv":argv}));
    }
    if scoped {
        reason =
            "Use declared recipe tasks for local feedback and shared tasks for remaining steps";
    } else if selected.is_some() {
        reason = "No separate task for this selection. Use the repository task";
    }
    Ok(
        json!({"version":1,"ok":true,"configuration_ok":info["ok"],"evaluator":info["evaluator"],
        "recipes":recipes,"delivery":info["delivery"],"selected":selected,"reason":reason,
        "scope":if scoped {"component"}else{"repository"},"full_validation_required":true,
        "steps":steps,"next_command":steps[0]["argv"],"repository_tests":info["tests"],
        "recommended_actions":info["recommended_actions"]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Value {
        json!({"ok":true,"recipes":[{"id":"app","path":"app"},{"id":"api","path":"api"}],
        "commands":{"setup":["mise","run","setup"],"build":["mise","run","build"],"test":["mise","run","test"],
        "recipe:api:build":["mise","run","recipe:api:build"],"recipe:app:test":["mise","run","recipe:app:test"]}})
    }

    #[test]
    fn changes_cannot_skip_shared_or_ambiguous_checks() {
        let mut info = example();
        let scoped = build_plan(&info, Some("test"), None, &["app/a", "app/b"]).unwrap();
        assert_eq!(
            scoped["next_command"],
            json!(["mise", "run", "recipe:app:test"])
        );
        for shared in [
            vec!["app/a", "api/b"],
            vec!["apps/a"],
            vec!["app/a", "mise.lock"],
            vec!["api/a"],
            vec![],
        ] {
            let plan = build_plan(&info, Some("test"), None, &shared).unwrap();
            assert_eq!(plan["steps"][0]["task"], "test");
        }
        info["recipes"][1]["path"] = ".".into();
        assert_eq!(
            build_plan(&info, Some("test"), None, &["app/a"]).unwrap()["steps"][0]["task"],
            "test"
        );
    }

    #[test]
    fn plan_requires_declared_tasks_and_known_ids() {
        let info = example();
        let plan = build_plan(&info, None, Some("api"), &[]).unwrap();
        assert_eq!(plan["steps"].as_array().unwrap().len(), 3);
        assert_eq!(plan["steps"][0]["task"], "setup");
        assert_eq!(plan["steps"][1]["task"], "recipe:api:build");
        assert_eq!(plan["steps"][2]["task"], "test");
        assert!(build_plan(&info, Some("dev"), None, &[]).is_err());
        assert!(build_plan(&info, None, Some("other"), &[]).is_err());
        for invalid in ["../api", "/app/a", "app//b", "app/../api", "a\\b"] {
            assert!(build_plan(&info, None, None, &[invalid]).is_err());
        }
    }
}
