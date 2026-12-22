use akros_check::delivery_refs::{self, Failure, Outcome, Plan};
use serde_json::{Value, json};
use std::env;
use std::ffi::OsString;
use std::process::ExitCode;

const USAGE: &str = "Usage: akros fix delivery-refs [--check] [--format json]

Set the komizo-ref input of each job that delegates to a pinned Komizo workflow
to the commit that job's uses pin names, which is the commit the workflow runs.
A komizo-ref deliberately set to another commit is moved back to the pin. Only
the values akros check compares change, and every other byte of the file is
kept. A value is changed only when written as komizo-ref: <value> on its own
line in the job's block with: mapping, plain or quoted, with an optional
comment; any other form is refused with its line, to be set by hand. At most
32 values change in one file. Only ci.yml, release.yml, deploy.yml, ops.yml, merge.yml and
preview.yml are read, and only they can cause a refusal. Checkouts of the
Komizo repository are never edited; one at another commit is listed as a
notice, as is a temporary file left by an interrupted run. Each file is
replaced by renaming a new file over it, which breaks hard links to it.

Exit status:
  0   aligned, or every change written
  1   --check found values to change; nothing was written
  64  usage error
  65  refused: a workflow is ambiguous or unreadable; nothing was written
  74  a file could not be replaced, or the workflows directory could not be
      read; the report names the files replaced, the files not replaced and
      the file that failed
  78  no akros.toml in this directory or its parents, or no current directory
Under --check any non-zero status means not aligned or could not tell.";

const DRIFT: u8 = 1;
const USAGE_ERROR: u8 = 64;
const REFUSED: u8 = 65;
const IO_ERROR: u8 = 74;
const CONFIG: u8 = 78;

pub(super) fn run(arguments: &[OsString]) -> ExitCode {
    let json = arguments
        .windows(2)
        .any(|pair| pair[0] == "--format" && pair[1] == "json")
        || arguments.iter().any(|argument| argument == "--format=json");
    let mut check = false;
    let mut subject = false;
    let mut format = false;
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        match argument.to_str() {
            Some("--help" | "-h") => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            Some("--check") if !check => check = true,
            Some("--format=json") if !format => format = true,
            Some("--format") if !format && rest.next().is_some_and(|value| value == "json") => {
                format = true;
            }
            Some("delivery-refs") if !subject => subject = true,
            _ => return usage(json, check),
        }
    }
    if !subject {
        return usage(json, check);
    }
    let root = match env::current_dir() {
        Ok(current) => match akros_check::find_root(&current) {
            Some(root) => root.to_owned(),
            None => {
                return stop(
                    json,
                    check,
                    CONFIG,
                    Some("akros.toml"),
                    "No akros.toml found in this directory or its parents",
                );
            }
        },
        Err(error) => return stop(json, check, CONFIG, None, &error.to_string()),
    };
    let plan = match delivery_refs::plan(&root) {
        Ok(plan) => plan,
        Err(Failure { path, message }) => {
            return stop(json, check, IO_ERROR, Some(&path), &message);
        }
    };
    let outcome = (!check && plan.refusals.is_empty()).then(|| plan.apply(&root));
    let code = if !plan.refusals.is_empty() {
        REFUSED
    } else if outcome
        .as_ref()
        .is_some_and(|outcome| outcome.failure.is_some())
    {
        IO_ERROR
    } else if check && !plan.changes.is_empty() {
        DRIFT
    } else {
        0
    };
    if json {
        println!("{}", report(&plan, check, outcome.as_ref(), code));
    } else {
        display(&plan, check, outcome.as_ref());
    }
    ExitCode::from(code)
}

fn report(plan: &Plan, check: bool, outcome: Option<&Outcome>, code: u8) -> Value {
    let replaced = outcome.map_or_else(Vec::new, |outcome| outcome.replaced.clone());
    let not_replaced = outcome.map_or_else(
        || plan.paths().map(str::to_owned).collect(),
        |outcome| outcome.not_replaced.clone(),
    );
    let error = outcome.and_then(|outcome| outcome.failure.as_ref()).map_or(
        Value::Null,
        |failure| json!({"path": failure.path, "message": failure.message}),
    );
    json!({
        "version": 1,
        "ok": code == 0,
        "check": check,
        "applied": !replaced.is_empty() && not_replaced.is_empty(),
        "error": error,
        "changes": plan.changes.iter().map(|change| json!({
            "path": change.path, "line": change.line, "job": change.job, "key": change.key,
            "from": change.from, "to": change.to, "uses_line": change.uses_line,
        })).collect::<Vec<_>>(),
        "notices": plan.notices.iter().map(|notice| json!({
            "path": notice.path, "line": notice.line, "job": notice.job, "key": notice.key,
            "value": notice.value, "message": notice.message,
        })).collect::<Vec<_>>(),
        "refusals": plan.refusals.iter().map(|refusal| json!({
            "path": refusal.path, "line": refusal.line, "message": refusal.message,
        })).collect::<Vec<_>>(),
        "replaced": replaced,
        "not_replaced": not_replaced,
    })
}

fn display(plan: &Plan, check: bool, outcome: Option<&Outcome>) {
    for change in &plan.changes {
        let verb = match outcome {
            Some(outcome) if outcome.replaced.contains(&change.path) => "updated",
            Some(_) => "not updated",
            None => "would update",
        };
        println!(
            "{verb} {}:{}: komizo-ref in job {} {} -> {} (the commit pinned by uses at line {})",
            change.path, change.line, change.job, change.from, change.to, change.uses_line
        );
    }
    for notice in &plan.notices {
        println!("notice {}:{}: {}", notice.path, notice.line, notice.message);
    }
    for refusal in &plan.refusals {
        println!(
            "refused {}:{}: {}",
            refusal.path, refusal.line, refusal.message
        );
    }
    if let Some(failure) = outcome.and_then(|outcome| outcome.failure.as_ref()) {
        let outcome = outcome.expect("a failure comes from an outcome");
        println!(
            "error {}: could not replace the file: {}",
            failure.path, failure.message
        );
        for path in &outcome.replaced {
            println!("replaced {path}");
        }
        for path in &outcome.not_replaced {
            println!("not replaced {path}");
        }
    } else if !plan.refusals.is_empty() {
        println!(
            "No workflow was changed. Resolve the refusals and run akros fix delivery-refs again."
        );
    } else if plan.changes.is_empty() {
        println!("komizo-ref matches the pinned Komizo workflow commit in every workflow.");
    } else if check {
        println!("Run akros fix delivery-refs to apply these changes.");
    }
}

fn usage(json: bool, check: bool) -> ExitCode {
    if json {
        return stop(
            json,
            check,
            USAGE_ERROR,
            None,
            USAGE.lines().next().unwrap_or(USAGE),
        );
    }
    eprintln!("{USAGE}");
    ExitCode::from(USAGE_ERROR)
}

fn stop(json: bool, check: bool, code: u8, path: Option<&str>, message: &str) -> ExitCode {
    if json {
        println!(
            "{}",
            json!({
                "version": 1, "ok": false, "check": check, "applied": false,
                "error": {"path": path, "message": message},
                "changes": [], "notices": [], "refusals": [], "replaced": [], "not_replaced": [],
            })
        );
    } else {
        match path {
            Some(path) => eprintln!("error {path}: {message}"),
            None => eprintln!("error: {message}"),
        }
    }
    ExitCode::from(code)
}
