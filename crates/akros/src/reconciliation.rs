use akros_config::Config;
use akros_merge::{Engine, Evaluation, Gh, State};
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
    let deploy = root.join(".github/workflows/deploy.yml").is_file();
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
        workflow_pull_request(&repository)?
    } else {
        WorkflowTrigger::Sweep
    };
    if let Some(authority) = &authority
        && !matches!(&event, WorkflowTrigger::Ignore)
        && !engine.reconcile_main(authority)?
    {
        println!("Akros paused because current main needs successful final-source CI");
        return write_results(&[], report);
    }
    let (priority, sweep) = match (options.number, event) {
        (Some(number), _) => (Some(number), false),
        (None, WorkflowTrigger::Sweep) => (None, true),
        (None, WorkflowTrigger::Ignore) => (None, false),
        (None, WorkflowTrigger::PullRequest { head, hint }) => {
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
            engine.apply(candidate, authority, deploy)?
        } else {
            engine.inspect(candidate)?
        };
        let terminal = matches!(
            evaluation.state,
            State::Merged
                | State::DeliveryError
                | State::Paused
                | State::RebaseRequested
                | State::ValidationRequested
        );
        results.push(evaluation);
        if terminal {
            break;
        }
    }
    write_results(&results, report)?;
    if results
        .iter()
        .any(|entry| entry.state == State::DeliveryError)
    {
        return Err("The PR merged but its final-source delivery did not complete".into());
    }
    Ok(())
}

enum WorkflowTrigger {
    Sweep,
    Ignore,
    PullRequest { head: String, hint: Option<u64> },
}

fn workflow_pull_request(repository: &str) -> Result<WorkflowTrigger> {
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
    let run = &event["workflow_run"];
    if run["repository"]["full_name"].as_str() != Some(repository) {
        return Ok(WorkflowTrigger::Ignore);
    }
    match run["event"].as_str() {
        Some("push" | "workflow_dispatch") if run["head_branch"].as_str() == Some("main") => {
            return Ok(WorkflowTrigger::Sweep);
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
    })
}

struct Options {
    apply: bool,
    number: Option<u64>,
    output: Option<PathBuf>,
}

impl Options {
    fn parse(arguments: &[OsString]) -> Result<Self> {
        let mut options = Self {
            apply: false,
            number: None,
            output: None,
        };
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            match argument.to_str() {
                Some("--apply") if !options.apply => options.apply = true,
                Some("--pr") if options.number.is_none() => {
                    let number = arguments
                        .next()
                        .and_then(|value| value.to_str())
                        .and_then(|value| value.parse::<u64>().ok())
                        .filter(|number| *number > 0);
                    options.number =
                        Some(number.ok_or("Expected a pull request number after --pr")?);
                }
                Some("--output") if options.output.is_none() => {
                    options.output = Some(
                        arguments
                            .next()
                            .map(PathBuf::from)
                            .ok_or("Expected a report path after --output")?,
                    );
                }
                _ => {
                    return Err(
                        "usage: akros merge [--apply] [--pr <number>] [--output <report>]".into(),
                    );
                }
            }
        }
        Ok(options)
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

fn write_results(results: &[Evaluation], output: Option<File>) -> Result<()> {
    let report = serde_json::to_string_pretty(results)?;
    if let Some(mut file) = output {
        writeln!(file, "{report}")?;
    }
    if let Some(path) = env::var_os("GITHUB_STEP_SUMMARY") {
        let mut summary = OpenOptions::new().append(true).open(path)?;
        writeln!(summary, "## Akros dependency reconciliation\n")?;
        for result in results {
            writeln!(
                summary,
                "- PR #{} · {:?} · {}",
                result.number, result.state, result.reason
            )?;
        }
    }
    println!("{report}");
    Ok(())
}
