use akros_config::Config;
use akros_merge::{Engine, Evaluation, Gh, State};
use std::env;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write;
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
    let mut github = Gh;
    let mut engine = Engine::new(&mut github, &repository, &config.merge)?;
    let candidates = if let Some(number) = options.number {
        vec![number]
    } else {
        engine.candidates()?
    };
    let mut results = Vec::new();
    for candidate in candidates {
        let evaluation = if let Some(authority) = &authority {
            engine.apply(candidate, authority, deploy)?
        } else {
            engine.inspect(candidate)?
        };
        let terminal = matches!(
            evaluation.state,
            State::Merged | State::DeliveryError | State::RebaseRequested
        );
        results.push(evaluation);
        if terminal {
            break;
        }
    }
    write_results(&results, options.output.as_deref())?;
    if results
        .iter()
        .any(|entry| entry.state == State::DeliveryError)
    {
        return Err("The PR merged but its final-source delivery did not complete".into());
    }
    Ok(())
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

fn write_results(results: &[Evaluation], output: Option<&Path>) -> Result<()> {
    let report = serde_json::to_string_pretty(results)?;
    if let Some(path) = output {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(path)?;
        writeln!(file, "{report}")?;
    }
    println!("{report}");
    Ok(())
}
