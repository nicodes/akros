mod edits;
mod evidence;
mod graph;
mod operations;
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
fn committed_inputs(root: &Path, head: &str, recipes: &Value) -> Option<bool> {
    if recipes.as_array().is_some_and(|items| !items.is_empty()) {
        // A manifest change can alter discovery even if all four pin files still match.
        // Check raw bytes, including newly added and removed manifests.
        let mut paths = BTreeSet::new();
        for recipe in recipes.as_array()? {
            let dir = recipe["path"].as_str()?;
            let dir = Path::new(if dir == "." { "" } else { dir });
            for name in ["package.json", "project.godot", "plugin.cfg"] {
                paths.insert(dir.join(name));
            }
            for input in recipe["workspace_inputs"].as_array()? {
                paths.insert(PathBuf::from(input.as_str()?));
            }
            for ancestor in dir.ancestors() {
                paths.insert(ancestor.join("Cargo.toml"));
            }
        }
        let tree = std::process::Command::new("git")
            .current_dir(root)
            .args(["ls-tree", "-rz", "--name-only", head])
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .output()
            .ok()?;
        if !tree.status.success() {
            return None;
        }
        let tracked: BTreeSet<_> = tree.stdout.split(|b| *b == 0).collect();
        for path in paths {
            let rel = path.to_str()?.replace('\\', "/");
            let exists = root.join(&path).try_exists().ok()?;
            if exists != tracked.contains(rel.as_bytes()) {
                return Some(false);
            }
            if exists && !matches_head(root, head, &rel)? {
                return Some(false);
            }
        }
    }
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
        if !matches_head(root, head, file)? {
            return Some(false);
        }
    }
    Some(true)
}

fn matches_head(root: &Path, head: &str, file: &str) -> Option<bool> {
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
    Some(working.as_bytes() == snapshot.stdout)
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
        let mut row = json!({
            "path": key,
            "status": "blocked",
            "error": error["message"].as_str().unwrap_or("Inspection failed"),
        });
        if verbose {
            row["inspection"] = report;
        }
        return Ok(row);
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
        "config_version":report["config_version"],"delivery":report["delivery"],
        "managed_tests":report["managed_tests"],"recipes": report["recipes"],
        "project":report["project"], "stack":report["stack"],"action_pin":report["action_pin"],
        "configuration_ok":report["ok"],"status":status,"targets":targets,"edits":edits,
        "verification":evidence.report(key,&head),
        "managed_inputs_match_head":committed_inputs(&path,&head,&report["recipes"])
    });
    if verbose {
        row["inspection"] = report;
    }
    Ok(row)
}

fn options() -> Command {
    let mut cmd = Command::new("akros fleet")
        .about("Review local checkouts with the running evaluator. Only apply writes files.")
        .arg(Arg::new("operation").required(true).value_parser([
            "inspect",
            "drift",
            "upgrade",
            "graph",
            "dependents",
            "impact",
        ]))
        .arg(
            Arg::new("step")
                .help("plan or apply for upgrade, checkout path for impact and dependents"),
        )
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
        (
            "state-dir",
            "Private operation directory required for apply",
        ),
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
        ("upgrade", Some(step)) if matches!(step.as_str(), "plan" | "apply") => step.as_str(),
        (action @ ("impact" | "dependents"), Some(_)) => action,
        ("impact" | "dependents", None) => {
            return Err("Supply the exact inventory path of a checkout".into());
        }
        ("upgrade", None) | (_, Some(_)) => {
            return Err("Use fleet upgrade plan or fleet upgrade apply".into());
        }
        (action, None) => action,
    };
    if (command == "apply") != option("plan").is_some() {
        return Err("Only apply requires --plan FILE".into());
    }
    if (command == "apply") != option("state-dir").is_some() {
        return Err("Only upgrade apply requires --state-dir DIR".into());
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
    let selection = Inventory::load(option("inventory"), &root)?;
    let members = selection.members;
    if matches!(command, "graph" | "impact" | "dependents") {
        if option("evidence").is_some() {
            return Err("Use fleet inspect to compare verification evidence".into());
        }
        let keys = members.keys().cloned().collect();
        let mut report = graph::run(
            &root,
            &keys,
            &selection.dependencies,
            command,
            args.get_one::<String>("step").map(String::as_str),
        )?;
        report["version"] = json!(1);
        report["operation"] = json!(command);
        let mut projects = BTreeMap::new();
        for key in &keys {
            let path = scope::repository(&root, key)?;
            let declared = if path
                .join("akros.toml")
                .try_exists()
                .map_err(|e| e.to_string())?
            {
                let path = checkout(&root, key)?;
                akros_config::Config::parse(&read(&path.join("akros.toml"))?)
                    .map_err(|e| format!("{key}: {e}"))?
                    .project
            } else {
                None
            };
            let explicit = selection.identities.get(key);
            if let (Some(a), Some(b)) = (&declared, explicit)
                && a != b
            {
                return Err(format!("Conflicting project identity for {key}"));
            }
            projects.insert(key,json!({"project":declared.as_ref().or(explicit).map(akros_config::Project::json),"source":revision(&path)?}));
        }
        report["inventory"] = json!(projects);
        let success = report["ok"] == true;
        return Ok((report, success));
    }
    let evidence = Evidence::load(option("evidence"))?;
    let mut projects = Vec::new();
    let mut identities = BTreeSet::new();
    for (key, pins) in members {
        let mut row =
            analyze(&root, &key, pins, &evidence, command == "inspect").unwrap_or_else(|error| {
                json!({
                    "path":key,"status":"blocked","error":error
                })
            });
        if let Some(identity) = selection.identities.get(&key) {
            if !row["project"].is_null() && row["project"] != identity.json() {
                return Err(format!("Conflicting project identity for {key}"));
            }
            row["project"] = identity.json();
        }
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
    let report = json!({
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
        return operations::apply(option("state-dir").unwrap(), report);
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

pub(super) fn operations_cli(arguments: &[OsString]) -> ExitCode {
    let cmd = Command::new("akros operations")
        .about("Inspect or resume local upgrades without re-running completed edits")
        .arg(
            Arg::new("action")
                .required(true)
                .value_parser(["list", "inspect", "resume"]),
        )
        .arg(Arg::new("id").help("Operation ID from an approved apply or operations list"))
        .arg(
            Arg::new("format")
                .long("format")
                .default_value("json")
                .value_parser(["json"]),
        )
        .arg(
            Arg::new("state-dir")
                .long("state-dir")
                .required(true)
                .value_parser(clap::value_parser!(PathBuf)),
        );
    let args = match cmd.try_get_matches_from(
        std::iter::once(OsString::from("akros operations")).chain(arguments.iter().cloned()),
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
    let dir = args.get_one::<PathBuf>("state-dir").unwrap();
    let result = match (
        args.get_one::<String>("action").unwrap().as_str(),
        args.get_one::<String>("id"),
    ) {
        ("list", None) => operations::list(dir).map(|v| (v, true)),
        ("inspect", Some(id)) => operations::inspect(dir, id).map(|v| (v, true)),
        ("resume", Some(id)) => operations::resume(dir, id),
        _ => Err("Expected an ID for inspect and resume only".into()),
    };
    let (report, ok) =
        result.unwrap_or_else(|e| (json!({"version":1,"ok":false,"error":e}), false));
    println!("{report}");
    ExitCode::from(u8::from(!ok))
}
