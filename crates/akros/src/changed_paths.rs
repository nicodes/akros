use crate::process_output;
use clap::{Arg, Command};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Deserialize;
use serde_json::json;
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    path::Path,
    process::{Command as Process, ExitCode},
    time::Duration,
};

const UNAVAILABLE: &str = "pull request event or Git comparison unavailable";
const EVENT_LIMIT: u64 = 64 << 20;
type Comparison<T> = Result<T, &'static str>;

#[derive(Deserialize)]
struct Event {
    pull_request: PullRequest,
}

#[derive(Deserialize)]
struct PullRequest {
    base: Revision,
    head: Revision,
}

#[derive(Deserialize)]
struct Revision {
    sha: String,
}

fn oid(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn read_event(path: &Path) -> Comparison<Event> {
    let mut data = Vec::new();
    if !fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Err(UNAVAILABLE);
    }
    fs::File::open(path)
        .and_then(|file| file.take(EVENT_LIMIT + 1).read_to_end(&mut data))
        .map_err(|_| UNAVAILABLE)?;
    if data.len() as u64 > EVENT_LIMIT {
        return Err(UNAVAILABLE);
    }
    serde_json::from_slice(&data).map_err(|_| UNAVAILABLE)
}

fn git(args: &[&str], seconds: u64) -> Comparison<String> {
    process_output::bounded_text(
        Process::new("git")
            .env("GIT_NO_LAZY_FETCH", "1")
            .arg("--no-replace-objects")
            .args(args),
        Duration::from_secs(seconds),
    )
    .map_err(|_| UNAVAILABLE)
}

fn compare(patterns: &GlobSet) -> Comparison<Option<String>> {
    if git(&["rev-parse", "--is-shallow-repository"], 10)?.trim() != "false" {
        return Err("shallow Git history");
    }
    let path = env::var_os("GITHUB_EVENT_PATH").ok_or(UNAVAILABLE)?;
    let PullRequest { base, head } = read_event(Path::new(&path))?.pull_request;
    let (base, head) = (base.sha.as_str(), head.sha.as_str());
    if !oid(base) || !oid(head) {
        return Err("missing pull request revisions");
    }

    let parents = git(&["rev-list", "--parents", "-n", "1", "HEAD"], 10)?;
    let parents: Vec<_> = parents.split_ascii_whitespace().collect();
    let [merge, first, second] = parents.as_slice() else {
        return Err("checkout does not match the pull request merge");
    };
    if !oid(merge) || *first != base || *second != head {
        return Err("checkout does not match the pull request merge");
    }
    let common = git(&["merge-base", "--all", base, head], 10)?;
    let common = common.trim();
    if !oid(common) {
        return Err("no unique merge base");
    }

    // The merge tree can contain changes that are absent from the PR head.
    for (before, after) in [(common, head), (base, *merge)] {
        let paths = git(
            &[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-relative",
                "--ignore-submodules=none",
                before,
                after,
                "--",
            ],
            30,
        )?;
        if paths.is_empty() {
            continue;
        }
        let paths = paths.strip_suffix('\0').ok_or(UNAVAILABLE)?;
        if let Some(path) = paths
            .split('\0')
            .filter(|path| patterns.is_match(path))
            .min()
        {
            return Ok(Some(path.to_owned()));
        }
    }
    Ok(None)
}

pub(super) fn cli() -> Command {
    Command::new("akros changed-paths")
        .about("Check whether a GitHub pull request changed any of the given paths")
        .after_help(
            "Only pull_request with full Git history and the expected merge checked out can \
             report no. This command compares the unique merge base with the PR head, and the \
             base with HEAD. Both sides of a rename count. An uncertain comparison reports yes.\n\n\
             Exit 0 means the command returned an answer. Exit 64 means invalid arguments.",
        )
        .arg(Arg::new("format").long("format").value_parser(["json"]))
        .arg(
            Arg::new("patterns")
                .value_name("GLOB")
                .help("Repository-relative glob; quote it. * stays in one path component; ** crosses directories")
                .required(true)
                .num_args(1..),
        )
}

pub(super) fn run(args: &[OsString]) -> ExitCode {
    let options = match cli().try_get_matches_from(
        std::iter::once(OsStr::new("akros changed-paths"))
            .chain(args.iter().map(OsString::as_os_str)),
    ) {
        Ok(options) => options,
        Err(error) => {
            let _ = error.print();
            return ExitCode::from(if error.use_stderr() { 64 } else { 0 });
        }
    };

    let mut patterns = GlobSetBuilder::new();
    for pattern in options.get_many::<String>("patterns").unwrap() {
        if pattern
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
        {
            eprintln!("error: expected a repository-relative glob: {pattern:?}");
            return ExitCode::from(64);
        }
        match GlobBuilder::new(pattern)
            .literal_separator(true)
            .backslash_escape(true)
            .build()
        {
            Ok(glob) => patterns.add(glob),
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::from(64);
            }
        };
    }
    let patterns = match patterns.build() {
        Ok(patterns) => patterns,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(64);
        }
    };

    let (changed, reason, path) = match env::var_os("GITHUB_EVENT_NAME") {
        Some(event) if event == "pull_request" => match compare(&patterns) {
            Ok(Some(path)) => (true, "matched path".into(), Some(path)),
            Ok(None) => (false, "no matching paths".into(), None),
            Err(reason) => (true, reason.into(), None),
        },
        Some(event) if !event.is_empty() => {
            (true, format!("event {event:?} is not pull_request"), None)
        }
        _ => (true, "missing GitHub event".into(), None),
    };
    if options.contains_id("format") {
        println!(
            "{}",
            json!({"version": 1, "changed": changed, "reason": reason, "path": path})
        );
    } else if let Some(path) = path {
        println!("yes, changed: {reason} {path:?}");
    } else if changed {
        println!("yes, changed: {reason}");
    } else {
        println!("no, unchanged: {reason}");
    }
    ExitCode::SUCCESS
}
