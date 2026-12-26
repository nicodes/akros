use crate::{
    audit::{self, DENY, LEVELS, Policy, Tool},
    source_scan,
};
use clap::{Arg, ArgAction, Command};
use serde::Deserialize;
use serde_json::json;
use std::{
    error::Error,
    ffi::OsString,
    path::Path,
    process::{ExitCode, Stdio},
};

fn scanner(config: bool, unlimited: bool) -> Vec<String> {
    let mut scan = vec!["gitleaks", "dir", "--redact", "--no-banner"];
    if !unlimited {
        scan.push("--max-target-megabytes=4");
    }
    if config {
        scan.extend(["--config", ".gitleaks.toml"]);
    }
    scan.push(".");
    scan.into_iter().map(str::to_owned).collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Finding {
    #[serde(rename = "RuleID")]
    rule: String,
    file: String,
    #[serde(rename = "StartLine")]
    line: u64,
}

fn scan(root: &Path, step: &[String], structured: bool) -> Result<bool, Box<dyn Error>> {
    let folder = source_scan::copy(root)?;
    let report = folder.path().join("report.json");
    let mut scan = std::process::Command::new(source_scan::program(root, &step[0])?);
    scan.current_dir(folder.path().join(source_scan::FILES))
        .args(&step[1..])
        .arg("--report-format=json")
        .arg("--report-path")
        .arg(&report);
    if structured {
        scan.stdout(Stdio::from(std::io::stderr()));
    }
    if scan.status()?.success() {
        return Ok(true);
    }
    // The scanner can also print findings, but with parts of other secrets from the same line.
    if let Ok(report) = std::fs::read(report) {
        for finding in serde_json::from_slice::<Vec<Finding>>(&report)? {
            let Finding { rule, file, line } = finding;
            eprintln!("error: {rule} in {}:{line}", file.escape_debug());
        }
    }
    Ok(false)
}

pub(super) fn cli() -> Command {
    let mut command = Command::new("akros recipe security")
        .about("Run the pinned source scanner and selected dependency audits")
        .after_help(
            "The source scan reads each file that Git tracks and each new file that Git does not \
             ignore, also in submodules. It starts the scanner in a temporary folder that has only \
             these files, with the same paths, so .gitleaks.toml needs no list of build folders. It \
             does not follow symbolic links. It fails if Git cannot list the files.\n\n\
             An audit fails only for a finding that the base does not have, and shows the others as \
             warnings. The base is the first parent of HEAD in GitHub Actions, and the merge base \
             with origin/main elsewhere. A finding is new if its advisory is new for the package, or \
             if the package has more vulnerable versions than in the base.\n\n\
             GitHub Actions compares only for the events pull_request and merge_group, and in \
             ci.yml. Every finding fails in each other workflow, such as a release or a deployment. \
             Every finding also fails with --strict, on the schedule event, for a lockfile that the \
             base does not have, and if the base cannot be read or audited. An audit that cannot \
             run always fails.",
        )
        .arg(Arg::new("format").long("format").value_parser(["json"]));
    for (key, help) in [
        ("config", "Require the root .gitleaks.toml"),
        ("all-sizes", "Scan files without the default 4 MB limit"),
        (
            "strict",
            "Fail for every finding, also one that the base has",
        ),
        ("plan", "Show commands without executing them"),
    ] {
        command = command.arg(
            Arg::new(key)
                .long(key)
                .action(ArgAction::SetTrue)
                .help(help),
        );
    }
    for (tool, help) in Tool::ALL.into_iter().zip([
        "Audit the Cargo.lock at PATH, or the nearest one above it (defaults to the root)",
        "Audit the package-lock.json at PATH, or the nearest one above it",
        "Audit the bun.lock at PATH, or the nearest one above it",
    ]) {
        command = command.arg(
            Arg::new(tool.name())
                .long(tool.name())
                .value_name("PATH")
                .num_args(0..=1)
                .default_missing_value(".")
                .action(ArgAction::Append)
                .help(format!("{help}; repeat for more")),
        );
    }
    command
        .arg(
            Arg::new("deny")
                .long("deny")
                .value_parser(DENY)
                .action(ArgAction::Append)
                .help("Also fail for this kind of cargo audit warning; repeat for more"),
        )
        .arg(
            Arg::new("audit-level")
                .long("audit-level")
                .value_parser(LEVELS)
                .default_value("high")
                .help("The lowest severity that fails an npm or Bun audit"),
        )
}

pub(super) fn run(args: &[OsString]) -> ExitCode {
    let args = match cli().try_get_matches_from(
        std::iter::once(OsString::from("akros recipe security")).chain(args.iter().cloned()),
    ) {
        Ok(args) => args,
        Err(error) => {
            let _ = error.print();
            return if error.use_stderr() {
                ExitCode::from(64)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    let structured = args.contains_id("format");
    let preview = args.get_flag("plan");
    // The root of a checkout is enough, so Akros can audit itself.
    let root = std::env::current_dir().ok().and_then(|cwd| {
        akros_check::find_root(&cwd)
            .or_else(|| cwd.join(".git").exists().then_some(cwd.as_path()))
            .map(Path::to_owned)
    });
    let Some(root) = root.or_else(|| preview.then(|| ".".into())) else {
        if structured {
            println!(
                "{}",
                json!({"version":1,"ok":false,"code":"MISSING_PROJECT"})
            );
        } else {
            eprintln!("Expected a checkout with akros.toml");
        }
        return ExitCode::FAILURE;
    };
    let policy = Policy {
        deny: args
            .get_many("deny")
            .into_iter()
            .flatten()
            .cloned()
            .collect(),
        level: args.get_one::<String>("audit-level").unwrap().clone(),
        strict: args.get_flag("strict"),
    };
    let mut locks = Vec::new();
    for tool in Tool::ALL {
        for path in args.get_many::<String>(tool.name()).into_iter().flatten() {
            match audit::locate(&root, tool, path) {
                Ok(lock) => locks.push((tool, lock)),
                Err(error) => {
                    eprintln!("error: {error}");
                    return ExitCode::FAILURE;
                }
            }
        }
    }
    let mut steps = vec![scanner(args.get_flag("config"), args.get_flag("all-sizes"))];
    steps.extend(
        locks
            .iter()
            .map(|(tool, lock)| audit::command(*tool, lock, &policy)),
    );
    let mut failed = None;
    let mut mode = None;
    let mut audits = Vec::new();
    if !preview {
        match scan(&root, &steps[0], structured) {
            Ok(true) => {}
            Ok(false) => failed = Some(&steps[0]),
            Err(error) => {
                eprintln!("error: {error}");
                failed = Some(&steps[0]);
            }
        }
        if !locks.is_empty() {
            let base = audit::base(&root, policy.strict);
            let text = match &base {
                Ok(commit) => format!("compared with the base {commit}"),
                Err(reason) => format!("strict, because {reason}"),
            };
            eprintln!("Dependency audit: {text}");
            mode = Some(text);
            for ((tool, lock), step) in locks.iter().zip(&steps[1..]) {
                let passed = match audit::run(&root, *tool, lock, &policy, &base) {
                    Ok((passed, report)) => {
                        audits.push(report);
                        passed
                    }
                    Err(error) => {
                        eprintln!("error: {error}");
                        false
                    }
                };
                if !passed {
                    failed = failed.or(Some(step));
                }
            }
        }
    }
    if structured {
        println!(
            "{}",
            json!({"version":1,"ok":failed.is_none(),"preview":preview,"commands":steps,"failed_command":failed,
          "audit_mode":mode,"audits":audits,
          "next_action":failed.map(|_|"Review the failed audit and rerun after resolving its findings")})
        );
    } else if let Some(cmd) = failed {
        eprintln!("Source check failed: {}", cmd.join(" "));
    } else if preview {
        for step in &steps {
            println!("{}", step.join(" "));
        }
    }
    ExitCode::from(u8::from(failed.is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scanner_always_redacts() {
        for config in [false, true] {
            for unlimited in [false, true] {
                let scan = scanner(config, unlimited).join(" ");
                assert!(scan.contains("--redact"));
                assert_eq!(scan.contains("--max-target-megabytes=4"), !unlimited);
                assert_eq!(scan.contains(".gitleaks.toml"), config);
            }
        }
    }
}
