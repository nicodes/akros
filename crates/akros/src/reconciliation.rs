use akros_config::Config;
use akros_merge::{Engine, Evaluation, Gh, Pause, State};
use clap::{Arg, ArgAction, Command as CliCommand};
use std::env;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn run(arguments: &[OsString]) -> Result<()> {
    let options = Options::parse(arguments)?;
    let directory = env::current_dir()?;
    let root = akros_check::find_root(&directory)
        .ok_or("No akros.toml found in this directory or its parents")?;
    let repository = env::var("GITHUB_REPOSITORY")
        .map_err(|_| "Set GITHUB_REPOSITORY to owner/name to inspect its dependency PRs")?;
    let authority = if options.apply {
        Some(authorize(root, &repository)?)
    } else {
        None
    };
    let config = Config::load(root)?;
    let report_path = options.output.or_else(|| {
        options
            .apply
            .then(|| {
                env::var_os("RUNNER_TEMP")
                    .map(|directory| PathBuf::from(directory).join("akros-merge.json"))
            })
            .flatten()
    });
    let report = report_path.as_deref().map(open_report).transpose()?;
    let mut github = Gh;
    let mut engine = Engine::new(&mut github, &repository, &config.merge)?;
    if options.apply {
        engine = engine.with_current_run(env::var("GITHUB_RUN_ID")?.parse()?);
    }
    let event = if options.apply && options.number.is_none() {
        workflow_trigger(&repository)?
    } else {
        WorkflowTrigger::Sweep
    };
    if let Some(authority) = &authority
        && options.number.is_none()
    {
        let recovery = match &event {
            WorkflowTrigger::Sweep => engine.retry_runner_capacity(authority, None),
            WorkflowTrigger::MainRun {
                completed: Some(run),
            }
            | WorkflowTrigger::PullRequest {
                completed: Some(run),
                ..
            } => engine.retry_runner_capacity(authority, Some(*run)),
            _ => Ok(()),
        };
        if let Err(error) = recovery {
            eprintln!("Could not check CI for a hosted runner retry: {error}");
        }
    }
    if let Some(authority) = &authority
        && !matches!(&event, WorkflowTrigger::Ignore)
        && let Some(pause) = engine.reconcile_main(authority)?
    {
        write_results(&[], Some(&pause), report)?;
        return signal(&pause);
    }
    let (priority, sweep) = match (options.number, event) {
        (Some(number), _) => (Some(number), false),
        (None, WorkflowTrigger::Sweep | WorkflowTrigger::MainRun { .. }) => (None, true),
        (None, WorkflowTrigger::Ignore) => (None, false),
        (None, WorkflowTrigger::PullRequest { head, hint, .. }) => {
            let number = match hint {
                Some(number) => Some(number),
                None => engine.candidate_for_head(&head)?,
            };
            if number.is_none() {
                println!("No open Dependabot PR for workflow run on {head}");
            }
            (number, number.is_some())
        }
    };
    let mut results = Vec::new();
    let mut remaining = Vec::new().into_iter();
    let mut candidate = priority;
    let mut load_sweep = sweep;
    loop {
        let candidate = match candidate.take().or_else(|| remaining.next()) {
            Some(candidate) => candidate,
            None if load_sweep => {
                remaining = engine.candidates()?.into_iter();
                load_sweep = false;
                continue;
            }
            None => break,
        };
        if results
            .iter()
            .any(|entry: &Evaluation| entry.number == candidate)
        {
            continue;
        }
        let evaluation = if let Some(authority) = &authority {
            engine.apply(candidate, authority)?
        } else {
            engine.inspect(candidate)?
        };
        let terminal = evaluation.state.ends_run();
        results.push(evaluation);
        if terminal {
            break;
        }
    }
    let pause = match (&authority, results.last()) {
        (Some(authority), Some(last)) if last.state == State::Paused => {
            Some(engine.pause(authority, last.reason.to_owned())?)
        }
        _ => None,
    };
    write_results(&results, pause.as_ref(), report)?;
    if let Some(pause) = &pause {
        signal(pause)?;
    }
    if results
        .iter()
        .any(|entry| entry.state == State::DeliveryError)
    {
        return Err("The PR merged but its final-source delivery did not complete".into());
    }
    Ok(())
}

fn signal(pause: &Pause) -> Result<()> {
    if !pause.fails(&env::var("GITHUB_EVENT_NAME")?) {
        return Ok(());
    }
    println!("::error title=Akros merges are paused::{}", pause.reason);
    Err("Merges have been paused for more than 24 hours".into())
}

pub(super) fn status_cli() -> CliCommand {
    CliCommand::new("akros merge status")
        .about("Scan owners for issues or inspect one dependency pull request")
        .long_about(
            "Choose exactly one mode: --owner NAME (repeatable) or --pull OWNER/REPOSITORY#NUMBER (one pull request). Both modes are read-only and use the installed Akros.\n\n\
             --owner: Report workflows whose newest scheduled run failed or whose last seven runs include at least two failures in the past seven days. Where akros.toml and merge.yml are on the default branch, also report merge robots without a scheduled run in the past 48 hours and Dependabot pull requests older than seven days.\n\
             Exit 0 if nothing needs attention; exit 1 if something needs attention or a request failed.\n\n\
             --pull: Read review and required-check evidence for one dependency pull request. Evidence does not grant merge approval.\n\
             Exit 0 after a successful read, even if a required check failed. Exit 1 if the request failed.\n\n\
             Both modes exit 64 for usage errors.",
        )
        .arg(
            Arg::new("owner")
                .long("owner")
                .value_name("NAME")
                .action(ArgAction::Append)
                .required_unless_present("pull")
                .conflicts_with("pull")
                .help("GitHub user or organization; repeat for more"),
        )
        .arg(
            Arg::new("pull")
                .long("pull")
                .value_name("OWNER/REPOSITORY#NUMBER")
                .value_parser(clap::value_parser!(akros_merge::PullSelection))
                .help("Read evidence for one dependency pull request instead of scanning owners"),
        )
        .arg(
            Arg::new("head")
                .long("head")
                .value_name("SHA")
                .requires("pull")
                .value_parser(|value: &str| {
                    akros_config::is_commit_sha(value)
                        .then(|| value.to_owned())
                        .ok_or("Expected a 40-character commit SHA")
                })
                .help("Treat evidence tied to another head as unknown"),
        )
        .arg(Arg::new("format").long("format").value_parser(["json"]).help("Output either report as JSON"))
}

pub(super) fn status(arguments: &[OsString]) -> Result<()> {
    let matches = status_cli().try_get_matches_from(
        std::iter::once(std::ffi::OsStr::new("akros merge status"))
            .chain(arguments.iter().map(OsString::as_os_str)),
    )?;
    let json = matches.contains_id("format");
    if let Some(pull) = matches.get_one::<akros_merge::PullSelection>("pull") {
        let expected = matches.get_one::<String>("head").map(String::as_str);
        let detail = akros_merge::pull_detail(&mut Gh, pull, expected);
        if json {
            println!("{}", serde_json::to_string(&detail)?);
        } else {
            println!("{} #{}", detail.repository, detail.number);
            println!(
                "Observed head: {}",
                detail.head_sha.as_deref().unwrap_or("unknown")
            );
            println!(
                "Review label: {}",
                match detail.review_label {
                    Some(true) => "present",
                    Some(false) => "absent",
                    None => "unknown",
                }
            );
            println!("Review decision: {}", detail.review_decision);
            println!("Required checks: {}", detail.required_checks);
            if let Some(failure) = detail.first_failing_required_check {
                println!(
                    "First observed required failure: {} ({})",
                    failure.name.escape_debug(),
                    failure.state
                );
            }
        }
        return detail.error.map_or(Ok(()), |error| Err(error.into()));
    }
    let owners: Vec<_> = matches.get_many::<String>("owner").unwrap().collect();
    let status = akros_merge::status(&mut Gh, &owners).inspect_err(|error| {
        if json {
            let error = error.to_string();
            println!(
                "{}",
                serde_json::json!({"version": 1, "ok": false, "error": error})
            );
        }
    })?;
    let attention = &status.attention;
    if json {
        println!(
            "{}",
            serde_json::json!({"version": 1, "ok": attention.is_empty(),
                "repositories": status.repositories, "attention": attention})
        );
    } else {
        let width = attention.iter().map(|entry| entry.repository.len()).max();
        for entry in attention {
            println!(
                "{:width$}  {}  {}",
                entry.repository,
                entry.reason,
                entry.url,
                width = width.unwrap_or(0)
            );
        }
        println!("Checked {} repositories", status.repositories);
    }
    if attention.is_empty() {
        return Ok(());
    }
    Err(format!("Items that need attention: {}", attention.len()).into())
}

enum WorkflowTrigger {
    Sweep,
    MainRun {
        completed: Option<(u64, u64)>,
    },
    Ignore,
    PullRequest {
        head: String,
        hint: Option<u64>,
        completed: Option<(u64, u64)>,
    },
}

fn workflow_trigger(repository: &str) -> Result<WorkflowTrigger> {
    if env::var("GITHUB_EVENT_NAME").as_deref() != Ok("workflow_run") {
        return Ok(WorkflowTrigger::Sweep);
    }
    const LIMIT: u64 = 8 * 1024 * 1024;
    let mut bytes = Vec::new();
    File::open(env::var_os("GITHUB_EVENT_PATH").ok_or("Missing workflow event payload")?)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err("Workflow event payload exceeds 8 MiB".into());
    }
    let event: serde_json::Value = serde_json::from_slice(&bytes)?;
    route_workflow_run(&event, repository)
}

fn route_workflow_run(event: &serde_json::Value, repository: &str) -> Result<WorkflowTrigger> {
    let run = &event["workflow_run"];
    if run["repository"]["full_name"].as_str() != Some(repository) {
        return Ok(WorkflowTrigger::Ignore);
    }
    let completed = match run["conclusion"].as_str() {
        Some("failure" | "cancelled") => run["id"].as_u64().zip(run["run_attempt"].as_u64()),
        _ => None,
    };
    match run["event"].as_str() {
        Some("push" | "workflow_dispatch") if run["head_branch"].as_str() == Some("main") => {
            return Ok(WorkflowTrigger::MainRun { completed });
        }
        Some("pull_request") => {}
        _ => return Ok(WorkflowTrigger::Ignore),
    }
    let head = run["head_sha"]
        .as_str()
        .ok_or("Missing workflow head SHA")?;
    let pull = &run["pull_requests"][0];
    let repo_id = event["repository"]["id"].as_u64();
    let hint = if repo_id.is_some()
        && pull["base"]["repo"]["id"].as_u64() == repo_id
        && pull["head"]["repo"]["id"].as_u64() == repo_id
        && pull["base"]["ref"].as_str() == Some("main")
        && pull["head"]["sha"].as_str() == Some(head)
    {
        pull["number"].as_u64()
    } else {
        None
    };
    Ok(WorkflowTrigger::PullRequest {
        head: head.to_owned(),
        hint,
        completed,
    })
}

struct Options {
    apply: bool,
    number: Option<u64>,
    output: Option<PathBuf>,
}

pub(super) fn cli() -> CliCommand {
    CliCommand::new("akros merge")
            .about("Inspect or reconcile dependency updates")
            .long_about("Inspect or reconcile dependency updates. Apply requires successful proof on the exact main revision: ci.yml when it has a push trigger, or a configured Deploy workflow that builds and tests before delivery. Pull requests and proposed merge validation still use ci.yml.\n\nApply without --pr checks for hosted runner cancellations in ci.yml on current main and open same-repository pull requests to main. It retries a job when GitHub confirms it never found a hosted runner and CI uses independent jobs. The limit is three attempts per commit, including the first attempt, with at least 15 minutes between attempt starts. Scheduled and manual merge runs check for missed completions. A scheduled run fails when merges have been paused for more than 24 hours.")
            .after_help("To scan owners or inspect one dependency pull request, see akros merge status --help.")
            .arg(Arg::new("apply").long("apply").action(ArgAction::SetTrue))
            .arg(
                Arg::new("pr")
                    .long("pr")
                    .value_name("NUMBER")
                    .value_parser(clap::value_parser!(u64).range(1..)),
            )
            .arg(
                Arg::new("output")
                    .long("output")
                    .value_name("REPORT")
                    .value_parser(clap::value_parser!(PathBuf)),
            )
}

impl Options {
    fn parse(arguments: &[OsString]) -> Result<Self> {
        let matches = cli().try_get_matches_from(
            std::iter::once(std::ffi::OsStr::new("akros merge"))
                .chain(arguments.iter().map(OsString::as_os_str)),
        )?;
        Ok(Self {
            apply: matches.get_flag("apply"),
            number: matches.get_one::<u64>("pr").copied(),
            output: matches.get_one::<PathBuf>("output").cloned(),
        })
    }
}

fn authorize(root: &Path, repository: &str) -> Result<String> {
    let expected_workflow = format!("{repository}/.github/workflows/merge.yml@refs/heads/main");
    if env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || env::var("GITHUB_REF").as_deref() != Ok("refs/heads/main")
        || env::var("GITHUB_WORKFLOW_REF").as_deref() != Ok(expected_workflow.as_str())
        || !matches!(
            env::var("GITHUB_EVENT_NAME").as_deref(),
            Ok("workflow_run" | "workflow_dispatch" | "schedule")
        )
    {
        return Err(
            "--apply requires the repository's merge.yml workflow on GitHub Actions main".into(),
        );
    }
    let sha = env::var("GITHUB_SHA")?;
    let checkout = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()?;
    if !checkout.status.success() || std::str::from_utf8(&checkout.stdout)?.trim() != sha {
        return Err(
            "The merge worktree does not match the authorized GitHub source revision".into(),
        );
    }
    Ok(sha)
}

fn open_report(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    Ok(options.open(path)?)
}

fn write_results(
    results: &[Evaluation],
    pause: Option<&Pause>,
    output: Option<File>,
) -> Result<()> {
    let report = serde_json::to_string_pretty(results)?;
    if let Some(mut file) = output {
        writeln!(file, "{report}")?;
    }
    if let Some(path) = env::var_os("GITHUB_STEP_SUMMARY") {
        let mut summary = OpenOptions::new().append(true).open(path)?;
        writeln!(summary, "## Akros dependency reconciliation\n")?;
        if let Some(pause) = pause {
            writeln!(summary, "Merges are paused: {}\n", pause.reason)?;
        }
        for result in results {
            writeln!(
                summary,
                "- PR #{} · {:?} · {}",
                result.number, result.state, result.reason
            )?;
        }
    }
    if let Some(pause) = pause {
        println!("Akros paused: {}", pause.reason);
    }
    println!("{report}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn routes_failed_ci_completions_to_their_attempt() {
        let repository = "owner/app";
        let mut event = json!({
            "workflow_run": {
                "id": 12, "run_attempt": 2, "conclusion": "failure", "event": "pull_request",
                "repository": {"full_name": repository}, "head_sha": "a", "head_branch": "feature",
            },
        });
        assert!(matches!(
            route_workflow_run(&event, repository).unwrap(),
            WorkflowTrigger::PullRequest {
                completed: Some((12, 2)),
                hint: None,
                ..
            }
        ));
        event["workflow_run"]["conclusion"] = json!("success");
        assert!(matches!(
            route_workflow_run(&event, repository).unwrap(),
            WorkflowTrigger::PullRequest {
                completed: None,
                ..
            }
        ));
        event["workflow_run"]["conclusion"] = json!("cancelled");
        event["workflow_run"]["event"] = json!("push");
        event["workflow_run"]["head_branch"] = json!("main");
        assert!(matches!(
            route_workflow_run(&event, repository).unwrap(),
            WorkflowTrigger::MainRun {
                completed: Some((12, 2))
            }
        ));
        event["workflow_run"]["repository"]["full_name"] = json!("other/app");
        assert!(matches!(
            route_workflow_run(&event, repository).unwrap(),
            WorkflowTrigger::Ignore
        ));
    }
}
