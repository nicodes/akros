use akros_check::delivery_refs;
use std::env;
use std::ffi::OsString;
use std::process::ExitCode;

const USAGE: &str = "Usage: akros fix delivery-refs [--check] [--format json]

Set each komizo-ref input and each checkout ref of the Komizo repository in
.github/workflows to the commit its workflow pins in uses. Only those values
change. Exits 0 when aligned, 1 when --check finds drift, 65 when a workflow
is ambiguous and nothing was written, 64 on usage errors.";

const REFUSED: u8 = 65;

pub(super) fn run(arguments: &[OsString]) -> ExitCode {
    let mut check = false;
    let mut json = false;
    let mut subject = None;
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        match argument.to_str() {
            Some("--help" | "-h") => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            Some("--check") if !check => check = true,
            Some("--format=json") if !json => json = true,
            Some("--format") if !json && rest.next().is_some_and(|value| value == "json") => {
                json = true;
            }
            Some("delivery-refs") if subject.is_none() => subject = Some(()),
            _ => return usage(),
        }
    }
    if subject.is_none() {
        return usage();
    }
    let root = match env::current_dir() {
        Ok(current) => match akros_check::find_root(&current) {
            Some(root) => root.to_owned(),
            None => {
                return failure(
                    json,
                    78,
                    "No akros.toml found in this directory or its parents",
                );
            }
        },
        Err(error) => return failure(json, 78, &error.to_string()),
    };
    let plan = match delivery_refs::plan(&root) {
        Ok(plan) => plan,
        Err(error) => return failure(json, 74, &error.to_string()),
    };
    let write = !check && plan.refusals.is_empty() && !plan.changes.is_empty();
    if write && let Err(error) = plan.apply(&root) {
        return failure(json, 74, &error.to_string());
    }
    if json {
        println!("{}", plan.json(check, write));
    } else {
        display(&plan, check, write);
    }
    if !plan.refusals.is_empty() {
        ExitCode::from(REFUSED)
    } else {
        ExitCode::from(u8::from(check && !plan.changes.is_empty()))
    }
}

fn display(plan: &delivery_refs::Plan, check: bool, written: bool) {
    let verb = if written { "updated" } else { "would update" };
    for change in &plan.changes {
        println!(
            "{verb} {}:{}: {} {} -> {}",
            change.path, change.line, change.key, change.from, change.to
        );
    }
    for refusal in &plan.refusals {
        println!(
            "refused {}:{}: {}",
            refusal.path, refusal.line, refusal.message
        );
    }
    if !plan.refusals.is_empty() {
        println!(
            "No workflow was changed. Resolve the refusals and run akros fix delivery-refs again."
        );
    } else if plan.changes.is_empty() {
        println!("Delivery references already match their pinned Komizo workflows.");
    } else if check {
        println!("Run akros fix delivery-refs to apply these changes.");
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(64)
}

fn failure(json: bool, code: u8, error: &str) -> ExitCode {
    if json {
        println!(
            "{}",
            serde_json::json!({"version": 1, "ok": false, "error": error, "changes": [], "refusals": []})
        );
    } else {
        eprintln!("error: {error}");
    }
    ExitCode::from(code)
}
