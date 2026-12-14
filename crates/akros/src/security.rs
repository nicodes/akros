use clap::{Arg, ArgAction, Command};
use serde_json::json;
use std::{
    ffi::OsString,
    process::{ExitCode, Stdio},
};

fn tasks(config: bool, unlimited: bool, cargo: bool, npm: bool) -> Vec<Vec<&'static str>> {
    let mut scan = vec!["gitleaks", "dir", "--redact", "--no-banner"];
    if !unlimited {
        scan.push("--max-target-megabytes=4");
    }
    if config {
        scan.extend(["--config", ".gitleaks.toml"]);
    }
    scan.push(".");
    let mut tasks = vec![scan];
    if cargo {
        tasks.push(vec!["cargo", "audit", "--file", "Cargo.lock"]);
    }
    if npm {
        tasks.push(vec![
            "npm",
            "--prefix",
            ".",
            "audit",
            "--audit-level",
            "high",
        ]);
    }
    tasks
}

pub(super) fn run(args: &[OsString]) -> ExitCode {
    let mut command = Command::new("akros recipe security")
        .about(
            "Run the pinned source scanner and selected dependency audits at the repository root",
        )
        .arg(Arg::new("format").long("format").value_parser(["json"]));
    for (key, help) in [
        ("config", "Require the root .gitleaks.toml"),
        ("all-sizes", "Scan files without the default 4 MB limit"),
        ("cargo", "Also audit the root Cargo.lock"),
        ("npm", "Also audit the root npm project at high severity"),
        ("plan", "Show commands without executing them"),
    ] {
        command = command.arg(
            Arg::new(key)
                .long(key)
                .action(ArgAction::SetTrue)
                .help(help),
        );
    }
    let args = match command.try_get_matches_from(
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
    let steps = tasks(
        args.get_flag("config"),
        args.get_flag("all-sizes"),
        args.get_flag("cargo"),
        args.get_flag("npm"),
    );
    let structured = args.contains_id("format");
    let preview = args.get_flag("plan");
    let mut failed = None;
    if !preview {
        let Some(cwd) = std::env::current_dir().ok() else {
            return ExitCode::FAILURE;
        };
        let Some(root) = akros_check::find_root(&cwd) else {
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
        for step in &steps {
            let mut cmd = std::process::Command::new(step[0]);
            cmd.current_dir(root).args(&step[1..]);
            if structured {
                cmd.stdout(Stdio::from(std::io::stderr()));
            }
            if !cmd.status().is_ok_and(|s| s.success()) {
                failed = Some(step);
                break;
            }
        }
    }
    if structured {
        println!(
            "{}",
            json!({"version":1,"ok":failed.is_none(),"preview":preview,"commands":steps,"failed_command":failed,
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
    fn selects_only_requested_audits_and_keeps_redaction() {
        for cfg in [false, true] {
            for unlimited in [false, true] {
                let base = tasks(cfg, unlimited, false, false);
                assert_eq!(base.len(), 1);
                assert!(base[0].contains(&"--redact"));
                assert_eq!(base[0].contains(&"--max-target-megabytes=4"), !unlimited);
                assert_eq!(base[0].contains(&".gitleaks.toml"), cfg);
                let both = tasks(cfg, unlimited, true, true);
                assert_eq!(base[0], both[0]);
                assert_eq!(both[1], ["cargo", "audit", "--file", "Cargo.lock"]);
                assert_eq!(
                    both[2],
                    ["npm", "--prefix", ".", "audit", "--audit-level", "high"]
                );
            }
        }
    }
}
