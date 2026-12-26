mod convergence;
mod edits;
mod evidence;
mod graph;
mod operations;
mod rollout;
mod scope;
mod verification;
mod workflows;

use crate::{regular_file, runtime};
use akros_config::sha256;
use clap::{Arg, Command};
use evidence::Evidence;
use scope::{Inventory, checkout};
use serde_json::{Value, json};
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
        "path":key,"source":head,"config_sha256":sha256::digest(config.as_bytes()),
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

pub(super) fn cli() -> Command {
    let mut cmd = Command::new("akros fleet")
        .about("Inspect checkouts, compare dependencies, verify receipts or run reviewed rollouts.")
        .arg(Arg::new("operation").required(true).value_parser([
            "inspect",
            "verify",
            "dependencies",
            "workflows",
            "rollout",
            "status",
            "drift",
            "upgrade",
            "graph",
            "dependents",
            "impact",
        ]))
        .arg(
            Arg::new("step")
                .help("plan/apply for upgrade, plan/apply/resume for rollout, checkout for impact or dependents"),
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
        ("driver", "Explicit trusted stage executable for rollout"),
        ("policy", "Required verification stages for fleet verify"),
        ("plan", "Reviewed plan for apply, resume or status"),
        (
            "state-dir",
            "Private operation directory for apply, resume or status",
        ),
    ] {
        cmd = cmd.arg(
            Arg::new(name)
                .long(name)
                .help(help)
                .value_parser(clap::value_parser!(PathBuf)),
        );
    }
    cmd.arg(
        Arg::new("jobs")
            .long("jobs")
            .help("Maximum concurrent rollout projects")
            .value_parser(clap::value_parser!(u16).range(1..=32)),
    )
}

fn reject_git_overrides() -> Result<(), String> {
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
    Ok(())
}

fn execute(args: &clap::ArgMatches) -> Result<(Value, bool), String> {
    let option = |name: &str| args.get_one::<PathBuf>(name).map(PathBuf::as_path);
    let command = match (
        args.get_one::<String>("operation").unwrap().as_str(),
        args.get_one::<String>("step"),
    ) {
        ("rollout", Some(step)) if matches!(step.as_str(), "plan" | "apply" | "resume") => {
            "rollout"
        }
        ("rollout", _) => return Err("Use fleet rollout plan, apply or resume".into()),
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
    reject_git_overrides()?;
    if matches!(command, "rollout" | "status") {
        return rollout::execute(args);
    }
    if option("driver").is_some() || args.contains_id("jobs") {
        return Err("Only rollout accepts --driver or --jobs".into());
    }
    if (command == "apply") != option("plan").is_some() {
        return Err("Only apply requires --plan FILE".into());
    }
    if (command == "apply") != option("state-dir").is_some() {
        return Err("Only upgrade apply requires --state-dir DIR".into());
    }
    let root = option("root")
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|e| format!("Cannot open workspace: {e}"))?;
    if matches!(command, "verify" | "dependencies" | "workflows") && option("inventory").is_none() {
        return Err("Supply --inventory FILE for the reviewed scope".into());
    }
    let selection = Inventory::load(option("inventory"), &root)?;
    let members = selection.members;
    if (command == "verify") != option("policy").is_some() {
        return Err("Only fleet verify requires --policy FILE".into());
    }
    if matches!(command, "verify" | "dependencies" | "workflows") {
        let report = if command == "verify" {
            verification::report(
                &root,
                &members,
                option("evidence").ok_or("Supply --evidence FILE")?,
                option("policy").unwrap(),
            )?
        } else {
            if option("evidence").is_some() {
                return Err("Use fleet verify to check evidence".into());
            }
            if command == "workflows" {
                workflows::report(&root, &members)?
            } else {
                convergence::report(&root, &members)?
            }
        };
        let ok = report["ok"] == true;
        return Ok((report, ok));
    }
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
    let args = match cli().try_get_matches_from(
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

pub(super) fn operations_options() -> Command {
    Command::new("akros operations")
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
        )
}

pub(super) fn operations_cli(arguments: &[OsString]) -> ExitCode {
    let args = match operations_options().try_get_matches_from(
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

pub(super) fn changed_paths(root: &Path, since: &str) -> Result<Vec<String>, String> {
    reject_git_overrides()?;
    let git = |args: &[&str]| -> Result<Vec<u8>, String> {
        let out = std::process::Command::new("git")
            .current_dir(root)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .args(args)
            .output()
            .map_err(|_| "Cannot read Git revisions")?;
        if !out.status.success() {
            return Err(
                "Cannot resolve change scope. Supply a local commit or run full validation".into(),
            );
        }
        Ok(out.stdout)
    };
    let head = revision(root)?;
    let base = git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{since}^{{commit}}"),
    ])?;
    let base = std::str::from_utf8(&base)
        .map_err(|_| "Invalid commit")?
        .trim();
    let committed = git(&[
        "diff-tree",
        "--no-commit-id",
        "--no-ext-diff",
        "--no-textconv",
        "--name-only",
        "--no-renames",
        "-r",
        "-z",
        base,
        &head,
        "--",
    ])?;
    let status = verification::status_bytes(root)?;
    let mut paths = BTreeSet::new();
    for (raw, skip) in [(&committed, 0), (&status, 3)] {
        for record in raw.split(|&b| b == 0).filter(|s| !s.is_empty()) {
            let file = record.get(skip..).ok_or("Invalid Git path record")?;
            paths.insert(
                std::str::from_utf8(file)
                    .map_err(|_| "Non-UTF8 path. Use full validation")?
                    .to_owned(),
            );
        }
    }
    if revision(root)? != head {
        return Err("HEAD moved. Recompute change scope".into());
    }
    Ok(paths.into_iter().collect())
}
