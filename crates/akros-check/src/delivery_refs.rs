//! Align the `komizo-ref` input of each supported Komizo call with the commit it pins in `uses`.
//! Dependabot updates only the `uses` pin, so the duplicated input falls behind until it is
//! rewritten. The command edits exactly the values that `akros check` compares and nothing else.
//!
//! It edits only a value written in one canonical form: `komizo-ref: <value>` on its own line in
//! the job's block `with:` mapping, with optional quotes and an optional trailing comment. Any
//! other form is refused with the line and the reason, for the author to set by hand. Each edit
//! is proven by parsing: replacing that value alone changes exactly its job's input, and the
//! whole edited file parses to exactly the planned values. Planning parses a file at most
//! `MAX_TARGETS + 2` times and reads each job's lines a fixed number of times.

use crate::workflow::{CallFault, KomizoCall, OWNED_WORKFLOWS, komizo_call};
use akros_config::{is_commit_sha, parse_yaml, proof};
use serde_json::Value;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const ROOT: &str = ".github/workflows";
const PROVIDER_REPOSITORY: &str = "nicodes/komizo";
const MAX_BYTES: u64 = 1024 * 1024;
/// The most workflow bytes `akros check` plans to decide whether to name the fix command.
pub(crate) const HINT_BUDGET_BYTES: u64 = 256 * 1024;
/// The most values changed in one file. Each is proven by one parse, so beyond this the file is
/// refused and the values are set by hand.
pub const MAX_TARGETS: usize = 32;
const TEMPORARY_MARK: &str = ".akros-fix-";

thread_local! {
    static PARSES: Cell<usize> = const { Cell::new(0) };
}

/// How many workflow parses planning has made on this thread. Tests use it to bound the cost.
#[doc(hidden)]
pub fn parses_on_this_thread() -> usize {
    PARSES.with(Cell::get)
}

fn parse(path: &str, source: &str) -> Result<Value, akros_config::Error> {
    PARSES.with(|parses| parses.set(parses.get() + 1));
    parse_yaml(path, source)
}

/// One `komizo-ref` value that differs from the pinned commit.
#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub line: usize,
    pub job: String,
    pub key: &'static str,
    pub from: String,
    pub to: String,
    /// The line of the `uses` pin the new value comes from.
    pub uses_line: usize,
}

/// Something the command leaves alone but the caller may want to review.
#[derive(Debug, PartialEq, Eq)]
pub struct Notice {
    pub path: String,
    pub line: usize,
    pub job: Option<String>,
    pub key: Option<&'static str>,
    pub value: Option<String>,
    pub message: String,
}

/// A file the command will not rewrite, and why.
#[derive(Debug, PartialEq, Eq)]
pub struct Refusal {
    pub path: String,
    pub line: usize,
    pub message: String,
}

/// A failure that stops the command, naming the file it concerns.
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub path: String,
    pub message: String,
}

/// Every change the command would make, prepared without writing anything.
#[derive(Debug, Default)]
pub struct Plan {
    pub changes: Vec<Change>,
    pub notices: Vec<Notice>,
    pub refusals: Vec<Refusal>,
    /// Path, original text and rewritten text of each file to replace, in path order.
    rewrites: Vec<(String, String, String)>,
}

/// What `Plan::apply` did. A file is either fully replaced or untouched.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub replaced: Vec<String>,
    pub not_replaced: Vec<String>,
    pub failure: Option<Failure>,
}

impl Plan {
    /// The files that would be rewritten.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.rewrites.iter().map(|(path, _, _)| path.as_str())
    }

    /// Replace each prepared file atomically, stopping at the first failure. Writes nothing
    /// while any file was refused.
    pub fn apply(&self, root: &Path) -> Outcome {
        let mut outcome = Outcome::default();
        if !self.refusals.is_empty() {
            outcome.not_replaced = self.paths().map(str::to_owned).collect();
            return outcome;
        }
        for (path, original, rewritten) in &self.rewrites {
            if outcome.failure.is_some() {
                outcome.not_replaced.push(path.clone());
                continue;
            }
            let target = root.join(path);
            match replace(&target, &temporary_name(&target), original, rewritten) {
                Ok(()) => outcome.replaced.push(path.clone()),
                Err(error) => {
                    outcome.not_replaced.push(path.clone());
                    outcome.failure = Some(Failure {
                        path: path.clone(),
                        message: error.to_string(),
                    });
                }
            }
        }
        outcome
    }
}

/// A temporary name beside `target` that cannot collide in practice: the process id, a
/// per-process counter and the clock's nanoseconds.
fn temporary_name(target: &Path) -> std::path::PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    target.with_file_name(format!(
        ".{name}{TEMPORARY_MARK}{}-{}-{nanos:08x}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Write `rewritten` to `temporary`, created exclusively beside `target` with the same
/// permissions, then rename it over `target`. The target holds either its old or its new text,
/// never a partial write. The temporary file is removed on failure only if this call created it.
fn replace(target: &Path, temporary: &Path, original: &str, rewritten: &str) -> io::Result<()> {
    let metadata = fs::symlink_metadata(target)?;
    if !metadata.is_file() || fs::read(target)? != original.as_bytes() {
        return Err(io::Error::other(
            "the file changed after it was read; run the command again",
        ));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)?;
    let result = (|| {
        file.write_all(rewritten.as_bytes())?;
        file.sync_all()?;
        fs::set_permissions(temporary, metadata.permissions())?;
        fs::rename(temporary, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

/// Read a workflow of at most 1 MiB as UTF-8 text.
pub(crate) fn read_capped(path: &Path) -> io::Result<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the workflow is larger than 1 MiB",
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "the workflow is not UTF-8 text"))
}

/// Prepare the alignment of every workflow that `akros check` compares.
pub fn plan(root: &Path) -> Result<Plan, Failure> {
    plan_inner(root, u64::MAX).map(Option::unwrap_or_default)
}

/// Plan as [`plan`] does, but return `None` without planning anything when the compared
/// workflows total more than `budget` bytes, or when planning fails.
pub(crate) fn plan_within(root: &Path, budget: u64) -> Option<Plan> {
    plan_inner(root, budget).ok().flatten()
}

fn plan_inner(root: &Path, budget: u64) -> Result<Option<Plan>, Failure> {
    let mut plan = Plan::default();
    let directory = root.join(ROOT);
    let failure = |error: io::Error| Failure {
        path: ROOT.to_owned(),
        message: error.to_string(),
    };
    match fs::symlink_metadata(&directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Some(plan)),
        Err(error) => return Err(failure(error)),
        Ok(metadata) if metadata.is_symlink() => {
            plan.refusals.push(Refusal {
                path: ROOT.to_owned(),
                line: 1,
                message: "The workflows directory is a symbolic link. Align komizo-ref by hand"
                    .to_owned(),
            });
            return Ok(Some(plan));
        }
        Ok(metadata) if !metadata.is_dir() => return Ok(Some(plan)),
        Ok(_) => {}
    }
    let mut leftovers = BTreeSet::new();
    for entry in fs::read_dir(&directory).map_err(failure)? {
        let name = entry.map_err(failure)?.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') && name.contains(TEMPORARY_MARK) && name.ends_with(".tmp") {
            leftovers.insert(name.into_owned());
        }
    }
    for name in leftovers {
        plan.notices.push(Notice {
            path: format!("{ROOT}/{name}"),
            line: 1,
            job: None,
            key: None,
            value: None,
            message: "A temporary file from an interrupted akros fix run. It was left alone; review and delete it".to_owned(),
        });
    }
    // Decide the budget from sizes alone before planning anything, so a large later file never
    // lets earlier files be planned first.
    let total: u64 = OWNED_WORKFLOWS
        .iter()
        .filter_map(|name| fs::metadata(directory.join(name)).ok())
        .filter(fs::Metadata::is_file)
        .map(|metadata| metadata.len())
        .sum();
    if total > budget {
        return Ok(None);
    }
    let mut read = 0;
    // Only the workflows akros check compares can be edited, so only they can refuse.
    for name in OWNED_WORKFLOWS {
        let path = format!("{ROOT}/{name}");
        let refuse = |message: String| Refusal {
            path: path.clone(),
            line: 1,
            message,
        };
        let file = directory.join(name);
        let link = match fs::symlink_metadata(&file) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Ok(metadata) if metadata.is_dir() => continue,
            Ok(metadata) => metadata.is_symlink(),
            Err(error) => {
                plan.refusals
                    .push(refuse(format!("Could not inspect the workflow: {error}")));
                continue;
            }
        };
        let metadata = match fs::metadata(&file) {
            Ok(metadata) => metadata,
            Err(error) => {
                plan.refusals.push(refuse(if link {
                    format!("The workflow is a symbolic link to a missing file: {error}")
                } else {
                    format!("Could not inspect the workflow: {error}")
                }));
                continue;
            }
        };
        if !metadata.is_file() {
            plan.refusals
                .push(refuse("The workflow is not a regular file".to_owned()));
            continue;
        }
        read += metadata.len();
        if read > budget {
            return Ok(None);
        }
        let source = match read_capped(&file) {
            Ok(source) => source,
            Err(error) => {
                plan.refusals
                    .push(refuse(format!("Could not read the workflow: {error}")));
                continue;
            }
        };
        let file_plan = plan_source(&path, &source);
        plan.notices.extend(file_plan.notices);
        if !file_plan.refusals.is_empty() {
            plan.refusals.extend(file_plan.refusals);
            continue;
        }
        if let Some(rewritten) = file_plan.rewritten {
            if link {
                plan.refusals.push(refuse(
                    "The workflow is a symbolic link and needs a change. Align komizo-ref in the linked file by hand"
                        .to_owned(),
                ));
                continue;
            }
            plan.changes.extend(file_plan.changes);
            plan.rewrites.push((path, source, rewritten));
        }
    }
    Ok(Some(plan))
}

#[derive(Debug, Default)]
struct FilePlan {
    changes: Vec<Change>,
    notices: Vec<Notice>,
    refusals: Vec<Refusal>,
    rewritten: Option<String>,
}

struct Target {
    job: String,
    from: String,
    pointer: String,
    uses_line: usize,
}

fn plan_source(path: &str, source: &str) -> FilePlan {
    let mut plan = FilePlan::default();
    let name = path.rsplit('/').next().unwrap_or(path);
    if !OWNED_WORKFLOWS.contains(&name) {
        return plan;
    }
    let refusal = |line: usize, message: String| Refusal {
        path: path.to_owned(),
        line,
        message,
    };
    if source.len() as u64 > MAX_BYTES {
        plan.refusals
            .push(refusal(1, "The workflow is larger than 1 MiB".to_owned()));
        return plan;
    }
    // A workflow that names no Komizo workflow path, in any letter case, has nothing to align.
    if !source
        .to_ascii_lowercase()
        .contains("nicodes/komizo/.github/workflows/")
    {
        return plan;
    }
    let document = match parse(path, source) {
        Ok(document) => document,
        Err(error) => {
            plan.refusals.push(refusal(
                error.line().unwrap_or(1),
                format!("Correct the workflow YAML first: {error}"),
            ));
            return plan;
        }
    };
    let Some(jobs) = document["jobs"].as_object() else {
        return plan;
    };
    let index = JobIndex::new(source);
    let mut pins = BTreeSet::new();
    let mut compared = Vec::new();
    for (job_name, job) in jobs {
        match komizo_call(name, job_name, job) {
            KomizoCall::None => {}
            KomizoCall::Invalid {
                fault: CallFault::Route,
                ..
            } if !proof::calls_notification(job) => {}
            KomizoCall::Invalid { key, message, .. } => plan
                .refusals
                .push(refusal(index.key_line(job_name, key), message)),
            KomizoCall::Compared { pin, .. } => {
                pins.insert(pin.to_owned());
                compared.push((job_name, pin.to_owned()));
            }
        }
    }
    if pins.len() > 1 {
        let jobs: Vec<_> = compared
            .iter()
            .map(|(job, pin)| format!("{job} at {pin}"))
            .collect();
        plan.refusals.push(refusal(
            1,
            format!(
                "This workflow pins more than one Komizo commit ({}). Choose one commit by hand",
                jobs.join(", ")
            ),
        ));
    }
    if !plan.refusals.is_empty() {
        return plan;
    }
    let Some(pin) = pins.into_iter().next() else {
        return plan;
    };
    let mut targets = Vec::new();
    for (job_name, _) in &compared {
        let pointer = format!("/jobs/{}/with/komizo-ref", escape(job_name));
        match document.pointer(&pointer) {
            Some(Value::String(value)) if *value == pin => {}
            Some(Value::String(value)) if value.contains("${{") => plan.refusals.push(refusal(
                index.key_line(job_name, "komizo-ref"),
                format!(
                    "komizo-ref in job {job_name} is an expression. Replace it by hand with {pin}"
                ),
            )),
            Some(Value::String(value)) => targets.push(Target {
                job: (*job_name).clone(),
                from: value.clone(),
                pointer,
                uses_line: index.key_line(job_name, "uses"),
            }),
            None => plan.refusals.push(refusal(
                index.key_line(job_name, "uses"),
                format!("Job {job_name} passes no komizo-ref. Add with: komizo-ref: {pin} by hand"),
            )),
            Some(value) => plan.refusals.push(refusal(
                index.key_line(job_name, "komizo-ref"),
                format!(
                    "komizo-ref in job {job_name} is {value}, not a string. Set it to {pin} by hand"
                ),
            )),
        }
    }
    notices(&mut plan, path, &index, jobs, &pin);
    if !plan.refusals.is_empty() || targets.is_empty() {
        return plan;
    }
    if targets.len() > MAX_TARGETS {
        plan.refusals.push(refusal(
            targets[MAX_TARGETS].uses_line,
            format!(
                "This workflow has {} stale komizo-ref values, more than the {MAX_TARGETS} akros fix delivery-refs changes in one file. Set them to {pin} by hand",
                targets.len()
            ),
        ));
        return plan;
    }
    let mut spans = Vec::new();
    for target in &targets {
        match canonical_span(&index, target) {
            Ok(span) => spans.push((span, target)),
            Err((line, reason)) => plan.refusals.push(refusal(
                line,
                format!(
                    "Line {line} {reason}, so akros fix delivery-refs does not change komizo-ref in job {}. Set it to {pin} by hand",
                    target.job
                ),
            )),
        }
    }
    if !plan.refusals.is_empty() {
        return plan;
    }
    // Prove each span on its own: replacing it alone must change exactly its target's value.
    for &((span, line), target) in &spans {
        let alone = splice(source, &[span], &pin);
        let proven = parse(path, &alone).is_ok_and(|after| {
            let mut changed = Vec::new();
            differences(&document, &after, &mut String::new(), &mut changed);
            changed == [target.pointer.as_str()]
                && after.pointer(&target.pointer) == Some(&Value::String(pin.clone()))
        });
        if !proven {
            plan.refusals.push(refusal(
                line,
                format!(
                    "Changing line {line} would not change only komizo-ref in job {}. Set it to {pin} by hand",
                    target.job
                ),
            ));
        }
    }
    if !plan.refusals.is_empty() {
        return plan;
    }
    spans.sort_by_key(|(span, _)| *span);
    let bounds: Vec<_> = spans.iter().map(|((span, _), _)| *span).collect();
    let rewritten = splice(source, &bounds, &pin);
    // Confirm the whole edit independently: the new text parses to exactly the planned values,
    // and every byte outside the replaced values is unchanged.
    let mut expected = document.clone();
    for target in &targets {
        if let Some(value) = expected.pointer_mut(&target.pointer) {
            *value = Value::String(pin.clone());
        }
    }
    // The notification participates only if the repaired Deploy workflow meets the same
    // terminal job contract as the checker and merge robot.
    if path == proof::DEPLOY
        && jobs.values().any(proof::calls_notification)
        && let Err(message) = proof::deploy_contract(&expected)
    {
        plan.refusals.push(refusal(1, message));
        return plan;
    }
    let confirmed = same_outside(source, &rewritten, &bounds, pin.len())
        && parse(path, &rewritten).is_ok_and(|after| after == expected);
    if !confirmed {
        plan.refusals.push(refusal(
            spans[0].0.1,
            format!("The edited workflow would not parse to the planned values. Set komizo-ref to {pin} by hand"),
        ));
        return plan;
    }
    for ((_, line), target) in &spans {
        plan.changes.push(Change {
            path: path.to_owned(),
            line: *line,
            job: target.job.clone(),
            key: "komizo-ref",
            from: target.from.clone(),
            to: pin.clone(),
            uses_line: target.uses_line,
        });
    }
    plan.rewritten = Some(rewritten);
    plan
}

/// The byte range of a value in the text and its one-based line.
type Span = ((usize, usize), usize);

/// The byte span of a target's value, when the job writes it in the one form this command edits:
/// a block `jobs:` mapping, the job's own block `with:` mapping, and on its own line
/// `komizo-ref: <value>` with optional matching quotes and an optional trailing comment.
/// Anything else is refused with the line and the reason, because the author should set it.
fn canonical_span(index: &JobIndex, target: &Target) -> Result<Span, (usize, String)> {
    let Some(jobs) = index.jobs_line else {
        return Err((
            1,
            "does not start a block jobs: mapping that this command can read".to_owned(),
        ));
    };
    if !bare_key(index.lines[jobs].trim_start_matches('\u{feff}'), "jobs") {
        return Err((jobs + 1, describe(&index.lines[jobs], false)));
    }
    let Some(&(start, end)) = index.jobs.get(&target.job) else {
        return Err((
            jobs + 1,
            format!(
                "does not give job {} a line of its own under jobs:",
                target.job
            ),
        ));
    };
    let job_line = index.lines[start].trim_start_matches(' ');
    if !key_rest(job_line).is_some_and(|(_, rest)| nothing_but_comment(rest)) {
        return Err((start + 1, describe(job_line, false)));
    }
    let with = child_lines(index, start, end).find(|&number| {
        key_rest(index.lines[number].trim_start()).is_some_and(|(key, _)| key == "with")
    });
    let Some(with) = with else {
        let culprit = child_lines(index, start, end).find(|&number| {
            let code = index.lines[number].trim_start_matches(' ');
            code.starts_with(['\t', '&', '*', '!', '{', '[']) || code.starts_with("<<")
        });
        return Err(match culprit {
            Some(number) => (number + 1, describe(&index.lines[number], false)),
            None => (
                start + 1,
                "has no with: block of its own for this job".to_owned(),
            ),
        });
    };
    if !bare_key(&index.lines[with], "with") {
        return Err((with + 1, describe(&index.lines[with], false)));
    }
    let block_end = (with + 1..end)
        .find(|&number| {
            meaningful(&index.lines[number])
                && indent(&index.lines[number]) <= indent(&index.lines[with])
        })
        .unwrap_or(end);
    if let Some(number) = child_lines(index, with, block_end).find(|&number| {
        let code = index.lines[number].trim_start_matches(' ');
        code.starts_with(['\t', '&', '*', '!', '{', '[']) || code.starts_with("<<")
    }) {
        return Err((number + 1, describe(&index.lines[number], false)));
    }
    let references: Vec<_> = child_lines(index, with, block_end)
        .filter(|&number| {
            key_rest(index.lines[number].trim_start_matches(' '))
                .is_some_and(|(key, _)| key == "komizo-ref")
        })
        .collect();
    let [number] = references[..] else {
        return Err(match references[..] {
            [first, second, ..] => (
                second + 1,
                format!("repeats komizo-ref, first set at line {}", first + 1),
            ),
            _ => (
                with + 1,
                "starts a with: block that has no komizo-ref line".to_owned(),
            ),
        });
    };
    let line = &index.lines[number];
    let Some((from, to)) = reference_value(line) else {
        return Err((number + 1, describe(line, true)));
    };
    if line[from..to] != target.from {
        return Err((
            number + 1,
            "writes the value with characters this command does not edit".to_owned(),
        ));
    }
    let offset = index.offsets[number];
    Ok(((offset + from, offset + to), number + 1))
}

/// The value span of `<spaces>komizo-ref: <value>`, where the value is plain or in matching
/// quotes, is made of letters, digits, `.`, `_`, `/` and `-`, and is followed only by spaces and
/// an optional comment. With the span removed nothing else on the line can be a value.
fn reference_value(line: &str) -> Option<(usize, usize)> {
    let rest = line.trim_start_matches(' ');
    let rest = rest.strip_prefix("komizo-ref:")?;
    let value = rest.trim_start_matches(' ');
    if value.len() == rest.len() {
        return None;
    }
    let quote = value
        .chars()
        .next()
        .filter(|first| matches!(first, '"' | '\''));
    let body = &value[quote.map_or(0, char::len_utf8)..];
    let length = body
        .find(|character: char| {
            !(character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '/' | '-'))
        })
        .unwrap_or(body.len());
    let mut tail = &body[length..];
    if let Some(quote) = quote {
        tail = tail.strip_prefix(quote)?;
    }
    let first = body.chars().next()?;
    if length == 0 || !first.is_ascii_alphanumeric() || !nothing_but_comment(tail) {
        return None;
    }
    let from = line.len() - body.len();
    Some((from, from + length))
}

/// Whether `rest` holds only spaces and an optional comment that follows a space.
fn nothing_but_comment(rest: &str) -> bool {
    let trimmed = rest.trim_start_matches(' ');
    trimmed.is_empty() || trimmed.starts_with('#') && trimmed.len() < rest.len()
}

/// Whether the line is exactly `key:` indented by spaces, with an optional comment.
fn bare_key(line: &str, key: &str) -> bool {
    line.trim_start_matches(' ')
        .strip_prefix(key)
        .and_then(|rest| rest.strip_prefix(':'))
        .is_some_and(nothing_but_comment)
}

/// Why a line is not in the form this command edits. Only the text before a comment is read;
/// the reason names the first construct found, in the order the reader would fix them.
fn describe(line: &str, reference: bool) -> String {
    let code = line
        .find(" #")
        .map_or(line, |comment| &line[..comment])
        .trim_end();
    let body = code.trim_start_matches(' ');
    let (key, value) = body.split_once(':').unwrap_or((body, ""));
    let value = value.trim_start_matches([' ', '\t']);
    let reason = if code.contains('\t') {
        "contains a tab"
    } else if key.starts_with("<<") {
        "uses a merge key"
    } else if key.starts_with(['"', '\'']) {
        "quotes the key"
    } else if key.starts_with('&') {
        "puts an anchor on the key"
    } else if key.starts_with('*') {
        "uses an alias as the key"
    } else if key.starts_with(['{', '[']) || value.starts_with(['{', '[']) {
        "uses a flow-style mapping"
    } else if value.starts_with('&') {
        "puts an anchor on the value"
    } else if value.starts_with('*') {
        "uses an alias for the value"
    } else if value.starts_with('!') || key.starts_with('!') {
        "uses a tag"
    } else if value.starts_with(['|', '>']) {
        "uses a block or folded scalar"
    } else if reference && value.is_empty() {
        "puts the value on the next line"
    } else if reference {
        "is not written as komizo-ref: <value> with a plain or quoted value"
    } else {
        "is not a plain key that starts a block mapping"
    };
    reason.to_owned()
}

/// The meaningful lines directly under line `parent`, up to line `end`: those at the indent of
/// the first meaningful line after it.
fn child_lines(index: &JobIndex, parent: usize, end: usize) -> impl Iterator<Item = usize> + '_ {
    let depth = (parent + 1..end)
        .find(|&number| meaningful(&index.lines[number]))
        .map(|number| indent(&index.lines[number]));
    (parent + 1..end).filter(move |&number| {
        meaningful(&index.lines[number]) && Some(indent(&index.lines[number])) == depth
    })
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn meaningful(line: &str) -> bool {
    let trimmed = line.trim_start();
    !trimmed.is_empty() && !trimmed.starts_with('#')
}

/// Collect the JSON pointers where `after` differs from `before`, stopping after two.
fn differences(before: &Value, after: &Value, pointer: &mut String, out: &mut Vec<String>) {
    if out.len() > 1 || before == after {
        return;
    }
    match (before, after) {
        (Value::Object(old), Value::Object(new))
            if old.len() == new.len() && old.keys().all(|key| new.contains_key(key)) =>
        {
            for (key, value) in old {
                let length = pointer.len();
                pointer.push('/');
                pointer.push_str(&escape(key));
                differences(value, &new[key], pointer, out);
                pointer.truncate(length);
            }
        }
        (Value::Array(old), Value::Array(new)) if old.len() == new.len() => {
            for (position, (value, other)) in old.iter().zip(new).enumerate() {
                let length = pointer.len();
                pointer.push_str(&format!("/{position}"));
                differences(value, other, pointer, out);
                pointer.truncate(length);
            }
        }
        _ => out.push(pointer.clone()),
    }
}

/// Replace each span of `source` with `with`. The spans are sorted and do not overlap.
fn splice(source: &str, spans: &[(usize, usize)], with: &str) -> String {
    let mut rewritten = String::with_capacity(source.len() + spans.len() * with.len());
    let mut cursor = 0;
    for &(start, end) in spans {
        rewritten.push_str(&source[cursor..start]);
        rewritten.push_str(with);
        cursor = end;
    }
    rewritten.push_str(&source[cursor..]);
    rewritten
}

/// List checkouts of the Komizo repository at another commit. They are never edited, because
/// `akros check` does not compare them with the pin.
fn notices(
    plan: &mut FilePlan,
    path: &str,
    index: &JobIndex,
    jobs: &serde_json::Map<String, Value>,
    pin: &str,
) {
    for (job_name, job) in jobs {
        // Steps appear in order, so each search starts after the previous notice's line and the
        // job's lines are read once in total.
        let mut cursor = index.jobs.get(job_name).map_or(0, |&(start, _)| start);
        for step in job["steps"].as_array().into_iter().flatten() {
            let checkout = step["uses"]
                .as_str()
                .is_some_and(|uses| uses.starts_with("actions/checkout@"));
            let provider = step
                .pointer("/with/repository")
                .and_then(Value::as_str)
                .is_some_and(|repository| {
                    repository.trim().eq_ignore_ascii_case(PROVIDER_REPOSITORY)
                });
            let Some(reference) = step.pointer("/with/ref").and_then(Value::as_str) else {
                continue;
            };
            if !checkout || !provider || !is_commit_sha(reference) || reference == pin {
                continue;
            }
            let line = match index.value_line(job_name, reference, cursor) {
                Some(found) => {
                    cursor = found;
                    found
                }
                None => index.key_line(job_name, "ref"),
            };
            plan.notices.push(Notice {
                path: path.to_owned(),
                line,
                job: Some(job_name.clone()),
                key: Some("ref"),
                value: Some(reference.to_owned()),
                message: format!(
                    "Not changed; line {line} still references {reference}, a checkout of {PROVIDER_REPOSITORY} in job {job_name}, while the workflow pins {pin}"
                ),
            });
        }
    }
}

/// Whether `rewritten` equals `source` everywhere outside the replaced spans.
fn same_outside(source: &str, rewritten: &str, spans: &[(usize, usize)], width: usize) -> bool {
    let mut original = 0;
    let mut shifted = 0;
    for &(start, end) in spans {
        let gap = start - original;
        if source.get(original..start) != rewritten.get(shifted..shifted + gap) {
            return false;
        }
        original = end;
        shifted += gap + width;
    }
    source.get(original..) == rewritten.get(shifted..)
}

fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// The lines of a workflow and the line range of each top-level job, built in one pass so every
/// lookup scans only that job's lines. It only places lines for messages and proposes spans;
/// every proposed span is proven by parsing before anything is written.
#[derive(Debug)]
pub(crate) struct JobIndex {
    lines: Vec<String>,
    offsets: Vec<usize>,
    jobs_line: Option<usize>,
    jobs: BTreeMap<String, (usize, usize)>,
}

impl JobIndex {
    pub(crate) fn new(source: &str) -> Self {
        let mut lines = Vec::new();
        let mut offsets = Vec::new();
        let mut position = 0;
        for line in source.split_inclusive('\n') {
            offsets.push(position);
            position += line.len();
            lines.push(line.trim_end_matches(['\n', '\r']).to_owned());
        }
        let mut jobs = BTreeMap::new();
        let jobs_line = lines.iter().position(|line| {
            line.trim_start_matches('\u{feff}')
                .strip_prefix("jobs")
                .is_some_and(|rest| rest.trim_start().starts_with(':'))
        });
        if let Some(start) = jobs_line {
            let depth = lines[start + 1..]
                .iter()
                .find(|line| meaningful(line))
                .map(|line| indent(line))
                .filter(|depth| *depth > 0);
            if let Some(depth) = depth {
                let mut current: Option<(String, usize)> = None;
                let mut end = lines.len();
                for (number, line) in lines.iter().enumerate().skip(start + 1) {
                    if !meaningful(line) {
                        continue;
                    }
                    if indent(line) < depth {
                        end = number;
                        break;
                    }
                    if indent(line) == depth
                        && let Some(name) = key_name(line.trim_start())
                    {
                        if let Some((previous, first)) = current.take() {
                            jobs.entry(previous).or_insert((first, number));
                        }
                        current = Some((name, number));
                    }
                }
                if let Some((previous, first)) = current {
                    jobs.entry(previous).or_insert((first, end));
                }
            }
        }
        Self {
            lines,
            offsets,
            jobs_line,
            jobs,
        }
    }

    /// The one-based line where `key:` starts a line inside `job`, else the line that first
    /// mentions `key:` there, else the job's own line, else 1. It places messages only.
    pub(crate) fn key_line(&self, job: &str, key: &str) -> usize {
        let Some(&(start, end)) = self.jobs.get(job) else {
            return 1;
        };
        let starts = |line: &str| {
            let code = line.trim_start().trim_start_matches("- ").trim_start();
            key_name(code).as_deref() == Some(key)
        };
        let mentions = |line: &str| {
            meaningful(line)
                && line.match_indices(key).any(|(at, _)| {
                    let before = line[..at].chars().next_back();
                    let after = line[at + key.len()..].trim_start_matches(['"', '\'', ' ']);
                    before.is_none_or(|character| !character.is_alphanumeric() && character != '-')
                        && after.starts_with(':')
                })
        };
        (start + 1..end)
            .find(|&number| starts(&self.lines[number]))
            .or_else(|| (start + 1..end).find(|&number| mentions(&self.lines[number])))
            .map_or(start + 1, |number| number + 1)
    }

    /// The one-based line at or after zero-based line `from` inside `job` that contains `value`
    /// and is not a comment line.
    fn value_line(&self, job: &str, value: &str, from: usize) -> Option<usize> {
        let &(start, end) = self.jobs.get(job)?;
        (from.max(start)..end)
            .find(|&number| {
                let line = &self.lines[number];
                meaningful(line) && line.contains(value)
            })
            .map(|number| number + 1)
    }
}

/// The key of a `key:` mapping line, plain or quoted, and the text after its colon.
fn key_rest(line: &str) -> Option<(String, &str)> {
    let (name, rest) = match line.chars().next()? {
        quote @ ('"' | '\'') => {
            let close = line[1..].find(quote)? + 1;
            (&line[1..close], &line[close + 1..])
        }
        _ => {
            let colon = line.find(':')?;
            (line[..colon].trim_end(), &line[colon..])
        }
    };
    let rest = rest.trim_start().strip_prefix(':')?;
    Some((name.to_owned(), rest))
}

fn key_name(line: &str) -> Option<String> {
    key_rest(line).map(|(name, _)| name)
}

#[cfg(test)]
fn key_line(source: &str, job: &str, key: &str) -> usize {
    JobIndex::new(source).key_line(job, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "13d3902afee594cac69f8a7a5a61980a6e2894a3";
    const NEW: &str = "f9aaa401b16055648cd2c92c620af7376b91e190";
    const PATH: &str = ".github/workflows/deploy.yml";

    fn workflow(uses: &str, input: &str, checkout: &str) -> String {
        format!(
            "# Deploy the app\non:\n  push:\npermissions: {{}}\njobs:\n  publish:\n    permissions: {{packages: write}}\n    \
             uses: nicodes/komizo/.github/workflows/publish-packet.yml@{uses}  # pinned\n    \
             with:\n      komizo-ref: '{input}' # keep in step with {input}\n  tools:\n    runs-on: ubuntu-24.04\n    \
             steps:\n      - uses: actions/checkout@v7\n        with:\n          repository: nicodes/komizo\n          \
             ref: \"{checkout}\"\n          path: _komizo\n"
        )
    }

    fn call(job: &str, pin: &str, with: &str) -> String {
        format!(
            "  {job}:\n    uses: nicodes/komizo/.github/workflows/deploy-packet.yml@{pin}\n{with}"
        )
    }

    /// A job's block `with:` holding `komizo-ref: <value>`.
    fn block(value: &str) -> String {
        format!("    with:\n      komizo-ref: {value}\n")
    }

    fn refusal(source: &str) -> Refusal {
        let plan = plan_source(PATH, source);
        assert!(plan.rewritten.is_none(), "{source}");
        assert!(plan.changes.is_empty());
        plan.refusals.into_iter().next().expect("a refusal")
    }

    fn parses(run: impl FnOnce()) -> usize {
        let before = parses_on_this_thread();
        run();
        parses_on_this_thread() - before
    }

    #[test]
    fn rewrites_only_the_compared_input_and_lists_stale_checkouts() {
        let source = workflow(NEW, OLD, OLD);
        let plan = plan_source(PATH, &source);
        // The comment that repeats the old commit and the checkout are left as they were.
        let expected = source.replacen(
            &format!("komizo-ref: '{OLD}'"),
            &format!("komizo-ref: '{NEW}'"),
            1,
        );
        assert_eq!(plan.rewritten.as_deref(), Some(expected.as_str()));
        assert_eq!(
            plan.changes,
            [Change {
                path: PATH.to_owned(),
                line: 10,
                job: "publish".to_owned(),
                key: "komizo-ref",
                from: OLD.to_owned(),
                to: NEW.to_owned(),
                uses_line: 8,
            }]
        );
        assert_eq!(plan.notices.len(), 1);
        assert_eq!(plan.notices[0].line, 17);
        assert!(
            plan.notices[0]
                .message
                .starts_with("Not changed; line 17 still references")
        );
        let again = plan_source(PATH, &expected);
        assert!(again.rewritten.is_none() && again.refusals.is_empty());
        assert_eq!(again.notices.len(), 1);
    }

    #[test]
    fn checkouts_never_refuse_or_change() {
        for checkout in ["main", "v1", NEW] {
            let plan = plan_source(PATH, &workflow(NEW, NEW, checkout));
            assert!(
                plan.refusals.is_empty() && plan.rewritten.is_none() && plan.notices.is_empty()
            );
        }
    }

    #[test]
    fn edits_the_canonical_form_and_nothing_else() {
        let plain = format!("jobs:\n{}", call("publish", NEW, &block(OLD)));
        let cases = [
            plain.clone(),
            plain.replace(&format!(": {OLD}"), &format!(": '{OLD}'")),
            plain.replace(&format!(": {OLD}"), &format!(": \"{OLD}\"   ")),
            plain.replace(
                &format!(": {OLD}"),
                &format!(": {OLD}  # was {OLD} # \"{OLD}'"),
            ),
            plain.replace('\n', "\r\n"),
            format!("\u{feff}{plain}"),
            plain.trim_end().to_owned(),
            plain
                .trim_end()
                .replace(&format!(": {OLD}"), &format!(": '{OLD}' # {OLD}")),
        ];
        for source in cases {
            let mut plan = FilePlan::default();
            // The initial parse, the proof of the one span, and the whole-file confirmation.
            assert_eq!(
                parses(|| plan = plan_source(PATH, &source)),
                3,
                "{source:?}"
            );
            let at = source.find("komizo-ref: ").unwrap() + "komizo-ref: ".len();
            let at = at + usize::from(source[at..].starts_with(['\'', '"']));
            let mut expected = source.clone();
            expected.replace_range(at..at + OLD.len(), NEW);
            assert_eq!(
                plan.rewritten.as_deref(),
                Some(expected.as_str()),
                "{source:?}"
            );
            assert_eq!(plan.changes.len(), 1);
            assert_eq!(plan.changes[0].line, 5);
        }
    }

    #[test]
    fn edits_two_stale_jobs_and_leaves_lookalikes_untouched() {
        let source = format!(
            "env:\n  NOTE: |\n    jobs:\n      a:\n        with:\n          komizo-ref: {OLD}\njobs:\n{}{}  \
             tools:\n    runs-on: ubuntu-24.04\n    env:\n      komizo-ref: {OLD}\n    steps:\n      \
             - run: |\n          echo komizo-ref: {OLD}\n          a:\n            with:\n              komizo-ref: {OLD}\n",
            call("a", NEW, &block(OLD)),
            call("b", NEW, &block(&format!("\"{OLD}\" # {OLD}"))),
        );
        let plan = plan_source(PATH, &source);
        assert_eq!(
            plan.changes
                .iter()
                .map(|change| (change.job.as_str(), change.line))
                .collect::<Vec<_>>(),
            [("a", 11), ("b", 15)]
        );
        let expected = source
            .replacen(
                &format!("    with:\n      komizo-ref: {OLD}"),
                &format!("    with:\n      komizo-ref: {NEW}"),
                1,
            )
            .replacen(&format!("\"{OLD}\""), &format!("\"{NEW}\""), 1);
        assert_eq!(plan.rewritten.as_deref(), Some(expected.as_str()));
        assert_eq!(expected.matches(OLD).count(), 5);
    }

    #[test]
    fn refuses_the_alias_reproductions() {
        let a = format!(
            "jobs:\n{}{}",
            call("a", NEW, &block(&format!("&r {OLD}"))),
            call(
                "b",
                NEW,
                &format!(
                    "    with:\n      komizo-ref: *r\n      note: first\n        \"second # {OLD}\n"
                )
            ),
        );
        let b = a.replace(
            &format!("      note: first\n        \"second # {OLD}\n"),
            &format!("      note: &{OLD} hello\n"),
        );
        for source in [a, b] {
            let plan = plan_source(PATH, &source);
            assert!(
                plan.rewritten.is_none() && plan.changes.is_empty(),
                "{plan:?}"
            );
            let messages: Vec<_> = plan
                .refusals
                .iter()
                .map(|r| (r.line, r.message.as_str()))
                .collect();
            assert_eq!(messages.len(), 2, "{messages:?}");
            assert_eq!(messages[0].0, 5);
            assert!(messages[0].1.starts_with("Line 5 puts an anchor on the value, so akros fix delivery-refs does not change komizo-ref in job a. Set it to"), "{messages:?}");
            assert_eq!(messages[1].0, 9);
            assert!(
                messages[1]
                    .1
                    .starts_with("Line 9 uses an alias for the value"),
                "{messages:?}"
            );
        }
    }

    #[test]
    fn refuses_each_form_it_does_not_edit() {
        let job = |with: &str| format!("jobs:\n{}", call("a", NEW, with));
        let cases = [
            (
                job(&block(&format!("&r {OLD}"))),
                5,
                "puts an anchor on the value",
            ),
            (
                job(&format!("    with:\n      &k komizo-ref: {OLD}\n")),
                5,
                "puts an anchor on the key",
            ),
            (
                format!("x-pin: &pin {OLD}\n{}", job(&block("*pin"))),
                6,
                "uses an alias for the value",
            ),
            (
                format!(
                    "x-key: &k komizo-ref\n{}",
                    job(&format!("    with:\n      *k : {OLD}\n"))
                ),
                6,
                "uses an alias as the key",
            ),
            (
                job(&format!("    with:\n      komizo-ref:\n        {OLD}\n")),
                5,
                "puts the value on the next line",
            ),
            (
                job(&block(&format!("|-\n        {OLD}"))),
                5,
                "uses a block or folded scalar",
            ),
            (
                job(&block(&format!(">-\n        {OLD}"))),
                5,
                "uses a block or folded scalar",
            ),
            (job(&block(&format!("!!str {OLD}"))), 5, "uses a tag"),
            (
                job(&format!("    with: {{komizo-ref: {OLD}}}\n")),
                4,
                "uses a flow-style mapping",
            ),
            (
                format!(
                    "jobs: {{a: {{uses: nicodes/komizo/.github/workflows/deploy-packet.yml@{NEW}, with: {{komizo-ref: {OLD}}}}}}}\n"
                ),
                1,
                "uses a flow-style mapping",
            ),
            (
                job(&format!("    with:\n      \"komizo-ref\": {OLD}\n")),
                5,
                "quotes the key",
            ),
            (
                job(&format!("    with:\n      'komizo-ref': {OLD}\n")),
                5,
                "quotes the key",
            ),
            (
                format!(
                    "x-with: &w {{komizo-ref: {OLD}}}\n{}",
                    job("    with:\n      <<: *w\n")
                ),
                6,
                "uses a merge key",
            ),
            (
                job(&format!("    with:\n      komizo-ref:\t{OLD}\n")),
                5,
                "contains a tab",
            ),
            (
                job(&format!("    with:\n      komizo-ref: {OLD}\t# note\n")),
                5,
                "contains a tab",
            ),
            (
                format!(
                    "jobs:\n{}  b: *a\n",
                    call("a", NEW, &block(OLD)).replace("  a:\n", "  a: &a\n")
                ),
                2,
                "puts an anchor on the value",
            ),
        ];
        for (source, line, reason) in cases {
            let refused = refusal(&source);
            assert_eq!(
                (
                    refused.line,
                    refused
                        .message
                        .starts_with(&format!("Line {line} {reason}, so"))
                ),
                (line, true),
                "{source}\n{}",
                refused.message
            );
            assert!(
                refused
                    .message
                    .ends_with(&format!("Set it to {NEW} by hand"))
            );
        }
    }

    #[test]
    fn refuses_what_it_cannot_align() {
        for (source, message) in [
            (
                format!(
                    "jobs:\n{}{}",
                    call("a", NEW, &block(NEW)),
                    call("b", OLD, &block(OLD))
                ),
                "more than one Komizo commit",
            ),
            (
                format!("jobs:\n{}", call("a", NEW, "")),
                "passes no komizo-ref",
            ),
            (
                format!("jobs:\n{}", call("a", NEW, &block("'${{ inputs.ref }}'"))),
                "is an expression",
            ),
            (
                format!("jobs:\n{}", call("a", NEW, &block("12345"))),
                "not a string",
            ),
            (
                format!("jobs:\n{}", call("a", NEW, &block("null"))),
                "not a string",
            ),
            (
                format!("jobs:\n{}", call("a", "main", &block(OLD))),
                "to a full commit SHA",
            ),
            (
                format!(
                    "jobs:\n{}",
                    call("a", NEW, &block(OLD)).replace("nicodes/komizo", "Nicodes/Komizo")
                ),
                "Akros matches the provider path exactly",
            ),
            (
                format!("jobs:\n{}", call("a", NEW, &block("\"v1\\x2e0\""))),
                "is not written as komizo-ref: <value>",
            ),
            (
                format!(
                    "jobs:\n{}{}",
                    call("a", NEW, &block(OLD)),
                    call("a", NEW, &block(OLD)).replace("  a:", "  'a':")
                ),
                "Correct the workflow YAML first",
            ),
        ] {
            let refused = refusal(&source);
            assert!(
                refused.message.contains(message),
                "{message}: {}",
                refused.message
            );
        }
    }

    #[test]
    fn ignores_files_and_jobs_the_check_does_not_compare() {
        let source = format!("jobs:\n{}", call("a", NEW, &block(OLD)));
        let other = plan_source(".github/workflows/extra.yml", &source);
        assert!(other.rewritten.is_none() && other.refusals.is_empty());
        let misplaced = source.replace("deploy-packet.yml", "operations-packet.yml");
        let plan = plan_source(PATH, &misplaced);
        assert!(plan.rewritten.is_none() && plan.refusals.is_empty());
    }

    fn stale_jobs(count: usize, comments: usize) -> String {
        let mut source = "on: {push: null}\npermissions: {}\njobs:\n".to_owned();
        source.push_str(&format!("# komizo-ref: {OLD} was the old pin\n").repeat(comments));
        for job in 0..count {
            source.push_str(&call(
                &format!("job{job}"),
                NEW,
                &block(&format!("{OLD} # stale since {OLD}")),
            ));
        }
        source
    }

    #[test]
    fn parses_once_per_target_and_caps_the_targets() {
        for (jobs, comments) in [(1, 0), (MAX_TARGETS, 0), (MAX_TARGETS, 2000)] {
            let source = stale_jobs(jobs, comments);
            let mut plan = FilePlan::default();
            assert_eq!(
                parses(|| plan = plan_source(PATH, &source)),
                jobs + 2,
                "{jobs} jobs"
            );
            assert_eq!(plan.changes.len(), jobs);
            assert!(plan.refusals.is_empty());
            assert_eq!(
                plan.rewritten.as_deref(),
                Some(
                    source
                        .replace(
                            &format!("      komizo-ref: {OLD}"),
                            &format!("      komizo-ref: {NEW}")
                        )
                        .as_str()
                )
            );
        }
        let source = stale_jobs(MAX_TARGETS + 1, 0);
        let mut plan = FilePlan::default();
        assert_eq!(parses(|| plan = plan_source(PATH, &source)), 1);
        assert!(plan.rewritten.is_none());
        assert!(
            plan.refusals[0].message.starts_with(&format!(
                "This workflow has {} stale komizo-ref values, more than the {MAX_TARGETS}",
                MAX_TARGETS + 1
            )),
            "{:?}",
            plan.refusals
        );
    }

    #[test]
    fn refuses_a_workflow_over_one_mebibyte_without_parsing() {
        let source = format!("{}{}", stale_jobs(1, 0), "#".repeat(1024 * 1024));
        let mut plan = FilePlan::default();
        assert_eq!(parses(|| plan = plan_source(PATH, &source)), 0);
        assert!(plan.refusals[0].message.contains("larger than 1 MiB"));
    }

    #[cfg(unix)]
    #[test]
    fn removes_only_a_temporary_file_it_created() {
        let directory =
            std::env::temp_dir().join(format!("akros-fix-temporary-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let target = directory.join("deploy.yml");
        fs::write(&target, "old\n").unwrap();
        let temporary = directory.join(".deploy.yml.akros-fix-placed.tmp");
        let _ = fs::remove_file(&temporary);
        std::os::unix::fs::symlink(directory.join("elsewhere"), &temporary).unwrap();
        let error = replace(&target, &temporary, "old\n", "new\n").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(fs::symlink_metadata(&temporary).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), "old\n");

        fs::remove_file(&temporary).unwrap();
        replace(&target, &temporary, "old\n", "new\n").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "new\n");
        assert!(fs::symlink_metadata(&temporary).is_err());
        assert_ne!(temporary_name(&target), temporary_name(&target));
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn locates_job_keys() {
        let source = workflow(NEW, OLD, OLD);
        assert_eq!(key_line(&source, "publish", "komizo-ref"), 10);
        assert_eq!(key_line(&source, "publish", "uses"), 8);
        assert_eq!(key_line(&source, "tools", "ref"), 17);
        assert_eq!(key_line(&source, "missing", "uses"), 1);
        assert_eq!(
            key_line(
                "jobs:\n  a:\n    with:\n      \"komizo-ref\": x\n",
                "a",
                "komizo-ref"
            ),
            4
        );
    }
}
