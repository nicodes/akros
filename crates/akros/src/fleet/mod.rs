mod edits;
mod evidence;
mod scope;

use crate::{regular_file, runtime};
use clap::{Arg, Command};
use evidence::Evidence;
use scope::{Inventory, checkout};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

type Pins = BTreeMap<String, String>;

fn read(path: &Path) -> Result<String, String> {
    let mut text = String::new();
    regular_file::open(path, 32 * 1024 * 1024)
        .and_then(|file| file.take(32 * 1024 * 1024).read_to_string(&mut text))
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    Ok(text)
}

// Match only the exact input bytes. Git filters and application tasks are never invoked.
fn committed_inputs(root: &Path, head: &str) -> Option<bool> {
    for file in [
        "akros.toml",
        "mise.toml",
        "mise.lock",
        akros_config::PIN_PATH,
    ] {
        if file == akros_config::PIN_PATH && !root.join(".akros").symlink_metadata().ok()?.is_dir()
        {
            return None;
        }
        let working = read(&root.join(file)).ok()?;
        let snapshot = std::process::Command::new("git")
            .current_dir(root)
            .args(["cat-file", "blob", &format!("{head}:{file}")])
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .output()
            .ok()?;
        if !snapshot.status.success() {
            return None;
        }
        if working.as_bytes() != snapshot.stdout {
            return Some(false);
        }
    }
    Some(true)
}

fn revision(root: &Path) -> Result<String, String> {
    let result = std::process::Command::new("git")
        .current_dir(root)
        .args([
            "-c",
            "core.fsmonitor=false",
            "rev-parse",
            "--verify",
            "HEAD",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .output()
        .map_err(|e| e.to_string())?;
    let sha = String::from_utf8_lossy(&result.stdout);
    let sha = sha.trim();
    if !result.status.success()
        || !matches!(sha.len(), 40 | 64)
        || !sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("Could not resolve the checkout revision".into());
    }
    Ok(sha.to_owned())
}

fn analyze(
    root: &Path,
    key: &str,
    mut targets: Pins,
    evidence: &Evidence,
    verbose: bool,
) -> Result<Value, String> {
    let path = checkout(root, key)?;
    let head = revision(&path)?;
    let config = read(&path.join("akros.toml"))?;
    let report = akros_check::inspect(Some(&path), runtime::VERSION, runtime::BUILD_SHA);
    if let Some(error) = report.get("error") {
        return Err(error["message"]
            .as_str()
            .unwrap_or("Inspection failed")
            .to_owned());
    }
    for (name, tool) in report["tools"].as_object().ok_or("No tool inventory")? {
        if let Some(pin) = tool["expected"].get(0).and_then(Value::as_str)
            && targets
                .insert(name.clone(), pin.to_owned())
                .is_some_and(|p| p != pin)
        {
            return Err(format!(
                "Profile conflicts with the checkout requirement for {name}"
            ));
        }
    }
    let edits = edits::preview(&path, &targets)?;
    let status = if edits["blocked"] != json!([]) {
        "blocked"
    } else if edits["changes"] != json!([]) || edits["next_argv"] != json!([]) {
        "drift"
    } else if report["ok"] != true {
        "invalid"
    } else if targets.is_empty() {
        "unmanaged"
    } else {
        "aligned"
    };
    let mut row = json!({
        "path":key,"source":head,"config_sha256":format!("{:x}",Sha256::digest(config.as_bytes())),
        "stack":report["stack"],"action_pin":report["action_pin"],
        "configuration_ok":report["ok"],"status":status,"targets":targets,"edits":edits,
        "verification":evidence.report(key,&head),
        "managed_inputs_match_head":committed_inputs(&path,&head)
    });
    if verbose {
        row["inspection"] = report;
    }
    Ok(row)
}

fn options() -> Command {
    let mut cmd = Command::new("akros fleet")
        .about("Review local checkouts with the running evaluator. Only apply writes files.")
        .arg(
            Arg::new("operation")
                .required(true)
                .value_parser(["inspect", "drift", "plan", "apply", "upgrade"]),
        )
        .arg(Arg::new("step").value_parser(["plan", "apply"]))
        .arg(
            Arg::new("format")
                .long("format")
                .default_value("json")
                .value_parser(["json"]),
        );
    for (name, help) in [
        ("root", "Workspace directory (default: current directory)"),
        ("inventory", "Explicit TOML selection and SDK profiles"),
        (
            "evidence",
            "Optional JSON observations keyed by checkout and commit",
        ),
        ("plan", "Reviewed plan JSON required for apply"),
    ] {
        cmd = cmd.arg(
            Arg::new(name)
                .long(name)
                .help(help)
                .value_parser(clap::value_parser!(PathBuf)),
        );
    }
    cmd
}

fn execute(args: &clap::ArgMatches) -> Result<(Value, bool), String> {
    let option = |name: &str| args.get_one::<PathBuf>(name).map(PathBuf::as_path);
    let command = match (
        args.get_one::<String>("operation").unwrap().as_str(),
        args.get_one::<String>("step"),
    ) {
        ("upgrade", Some(step)) => step.as_str(),
        ("upgrade", None) | (_, Some(_)) => {
            return Err("Use fleet upgrade plan or fleet upgrade apply".into());
        }
        (action, None) => action,
    };
    if (command == "apply") != option("plan").is_some() {
        return Err("Only apply requires --plan FILE".into());
    }
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        if std::env::var_os(name).is_some() {
            return Err(format!(
                "Unset {name} before inspecting multiple repositories"
            ));
        }
    }
    let root = option("root")
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|e| format!("Cannot open workspace: {e}"))?;
    let members = Inventory::load(option("inventory"), &root)?;
    let evidence = Evidence::load(option("evidence"))?;
    let mut projects = Vec::new();
    let mut identities = BTreeSet::new();
    for (key, pins) in members {
        let row =
            analyze(&root, &key, pins, &evidence, command == "inspect").unwrap_or_else(|error| {
                json!({
                    "path":key,"status":"blocked","error":error
                })
            });
        if row["status"] != "blocked"
            && !identities.insert(root.join(&key).canonicalize().map_err(|e| e.to_string())?)
        {
            return Err(format!("Duplicate checkout: {key}"));
        }
        projects.push(row);
    }
    let count = |s: &str| projects.iter().filter(|p| p["status"] == s).count();
    let blocked = count("blocked");
    let drift = count("drift");
    let success = blocked == 0 && (command != "drift" || (drift == 0 && count("invalid") == 0));
    let mut report = json!({
        "version":1,"operation":if command=="apply" {"plan"} else {command},
        "root":root,"ok":success,
        "evaluator":{"version":runtime::VERSION,"commit":runtime::BUILD_SHA},
        "summary":{"total":projects.len(),"blocked":blocked,"drift":drift,
            "aligned":count("aligned"),"invalid":count("invalid"),"unmanaged":count("unmanaged"),
            "configuration_errors":projects.iter().filter(|p|p["configuration_ok"]==false).count()},
        "projects":projects
    });
    if command == "apply" {
        let saved: Value = serde_json::from_str(&read(option("plan").unwrap())?)
            .map_err(|e| format!("Invalid plan: {e}"))?;
        if saved != report {
            return Err(
                "The reviewed plan no longer matches. Generate and review a new plan.".into(),
            );
        }
        if blocked > 0 {
            return Err("Resolve blocked projects before applying changes".into());
        }
        let mut written = Vec::new();
        for row in &projects {
            if row["edits"]["changes"] == json!([]) {
                continue;
            }
            let key = row["path"].as_str().unwrap();
            let targets: Pins =
                serde_json::from_value(row["targets"].clone()).map_err(|e| e.to_string())?;
            let result = checkout(&root, key).and_then(|path| {
                let current = read(&path.join("akros.toml"))?;
                if revision(&path)? != row["source"]
                    || format!("{:x}", Sha256::digest(current.as_bytes())) != row["config_sha256"]
                {
                    return Err("Checkout changed after preflight".into());
                }
                edits::apply(&path, &targets, &row["edits"])
            });
            if let Err(error) = result {
                return Ok((
                    json!({"version":1,"operation":"apply","ok":false,"written":written,"project":key,"error":error}),
                    false,
                ));
            }
            written.push(key);
        }
        report["operation"] = json!("apply");
        report["written"] = json!(written);
        report["summary_before"] = report.as_object_mut().unwrap().remove("summary").unwrap();
        report["projects_before"] = report.as_object_mut().unwrap().remove("projects").unwrap();
    }
    Ok((report, success))
}

pub(super) fn run(arguments: &[OsString]) -> ExitCode {
    let args = match options().try_get_matches_from(
        std::iter::once(OsString::from("akros fleet")).chain(arguments.iter().cloned()),
    ) {
        Ok(args) => args,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() {
                ExitCode::from(64)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    let (report, ok) =
        execute(&args).unwrap_or_else(|e| (json!({"version":1,"ok":false,"error":e}), false));
    println!("{report}");
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
