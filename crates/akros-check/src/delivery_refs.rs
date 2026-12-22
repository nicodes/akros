//! Align the `komizo-ref` input of each delegated job with the commit its workflow pins in `uses`.
//! Dependabot updates only the `uses` pin, so the duplicated input falls behind until it is
//! rewritten. The command edits exactly the values that `akros check` compares and nothing else.
//!
//! Planning parses a workflow once, finds candidate spans in the text, and confirms them with a
//! bounded number of further parses, so its cost grows with the file, not with the number of
//! jobs or repeated values.

use crate::workflow::{CallFault, KomizoCall, OWNED_WORKFLOWS, is_commit_sha, komizo_call};
use akros_config::parse_yaml;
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
/// The most candidate positions confirmed one by one in a file. Beyond this a value is refused.
pub const MAX_CANDIDATES: usize = 64;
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

/// Plan as [`plan`] does, but give up and return `None` once the workflows read exceed `budget`
/// bytes or planning fails.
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
            KomizoCall::None
            | KomizoCall::Invalid {
                fault: CallFault::Route,
                ..
            } => {}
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
    let mut expected = document.clone();
    for target in &targets {
        if let Some(value) = expected.pointer_mut(&target.pointer) {
            *value = Value::String(pin.clone());
        }
    }
    let located = match locate(path, source, &index, &document, &expected, &targets, &pin) {
        Ok(located) => located,
        Err(refusals) => {
            plan.refusals.extend(refusals);
            return plan;
        }
    };
    for ((start, _), target) in &located {
        plan.changes.push(Change {
            path: path.to_owned(),
            line: line_of(source, *start),
            job: target.job.clone(),
            key: "komizo-ref",
            from: target.from.clone(),
            to: pin.clone(),
            uses_line: target.uses_line,
        });
    }
    let spans: Vec<_> = located.iter().map(|(span, _)| *span).collect();
    plan.rewritten = Some(splice(source, &spans, &pin));
    plan
}

/// Each target with the byte span of its value in the text.
type Located<'t> = Vec<((usize, usize), &'t Target)>;

/// Find the one span of each target's value in the text, so that replacing all of them yields
/// exactly `expected` and changes no byte outside them.
///
/// First, if each value occurs outside comments exactly once inside each target's job and
/// nowhere else, one parse of the edited text confirms the whole set. Otherwise each candidate
/// is confirmed alone with one parse, up to [`MAX_CANDIDATES`] per file, and a candidate counts
/// only if it changes exactly one target value and nothing else.
fn locate<'t>(
    path: &str,
    source: &str,
    index: &JobIndex,
    document: &Value,
    expected: &Value,
    targets: &'t [Target],
    pin: &str,
) -> Result<Located<'t>, Vec<Refusal>> {
    let mut by_value: BTreeMap<&str, Vec<&Target>> = BTreeMap::new();
    for target in targets {
        by_value.entry(&target.from).or_default().push(target);
    }
    let candidates: BTreeMap<&str, Vec<(usize, usize)>> = by_value
        .keys()
        .map(|from| (*from, index.candidates(from)))
        .collect();
    let confirm = |located: &mut Located<'t>| {
        located.sort_by_key(|((start, _), _)| *start);
        let spans: Vec<_> = located.iter().map(|(span, _)| *span).collect();
        !located.windows(2).any(|pair| pair[0].0.1 > pair[1].0.0) && {
            let rewritten = splice(source, &spans, pin);
            same_outside(source, &rewritten, &spans, pin.len())
                && parse(path, &rewritten).ok().as_ref() == Some(expected)
        }
    };
    let mut located = Vec::new();
    let quick = by_value.iter().all(|(from, group)| {
        let found = &candidates[from];
        found.len() == group.len()
            && group.iter().all(|target| {
                let inside: Vec<_> = found
                    .iter()
                    .filter(|(start, _)| index.job_contains(&target.job, *start))
                    .collect();
                if let [span] = inside[..] {
                    located.push((*span, *target));
                    true
                } else {
                    false
                }
            })
    });
    if quick && confirm(&mut located) {
        return Ok(located);
    }
    let refusal = |target: &Target, message: String| Refusal {
        path: path.to_owned(),
        line: index.key_line(&target.job, "komizo-ref"),
        message,
    };
    let total: usize = candidates.values().map(Vec::len).sum();
    if total > MAX_CANDIDATES {
        let (from, group) = by_value
            .iter()
            .max_by_key(|(from, _)| candidates[*from].len())
            .expect("at least one target");
        return Err(vec![refusal(
            group[0],
            format!(
                "The value {from} of komizo-ref in job {} appears at {} places in the file's text, more than the {MAX_CANDIDATES} this command examines. Set it to {pin} by hand",
                group[0].job,
                candidates[from].len()
            ),
        )]);
    }
    let pointers: BTreeMap<&str, &Target> = targets
        .iter()
        .map(|target| (target.pointer.as_str(), target))
        .collect();
    let mut matches: BTreeMap<&str, Vec<(usize, usize)>> = BTreeMap::new();
    for (from, spans) in &candidates {
        for &span in spans {
            let text = splice(source, &[span], pin);
            let Ok(parsed) = parse(path, &text) else {
                continue;
            };
            let mut changed = Vec::new();
            differences(document, &parsed, &mut String::new(), &mut changed);
            if let [pointer] = &changed[..]
                && let Some(target) = pointers.get(pointer.as_str())
                && target.from == *from
                && parsed.pointer(pointer).and_then(Value::as_str) == Some(pin)
            {
                matches.entry(&target.pointer).or_default().push(span);
            }
        }
    }
    let mut refusals = Vec::new();
    located.clear();
    for target in targets {
        match matches.get(target.pointer.as_str()).map(Vec::as_slice) {
            Some([span]) => located.push((*span, target)),
            Some(found) if found.len() > 1 => refusals.push(refusal(
                target,
                format!(
                    "Found komizo-ref of job {} at {} places in the file's text. Set it to {pin} by hand",
                    target.job,
                    found.len()
                ),
            )),
            _ => refusals.push(refusal(
                target,
                format!(
                    "Could not locate the value of komizo-ref in job {} in the file's text. Set it to {pin} by hand",
                    target.job
                ),
            )),
        }
    }
    if !refusals.is_empty() {
        return Err(refusals);
    }
    if confirm(&mut located) {
        Ok(located)
    } else {
        Err(vec![Refusal {
            path: path.to_owned(),
            line: 1,
            message: format!(
                "Could not rewrite komizo-ref without changing other text. Set it to {pin} by hand"
            ),
        }])
    }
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
            let line = index
                .value_line(job_name, reference)
                .unwrap_or_else(|| index.key_line(job_name, "ref"));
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

fn line_of(source: &str, offset: usize) -> usize {
    source[..offset].matches('\n').count() + 1
}

fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Find the next `key:` at or after `cursor`, returning the byte offset just past its colon.
fn find_key(code: &str, mut cursor: usize, key: &str) -> Option<usize> {
    while let Some(offset) = code[cursor..].find(key) {
        let start = cursor + offset;
        cursor = start + key.len();
        let before = code[..start].chars().next_back();
        let quoted = matches!(before, Some('"' | '\''))
            && code[cursor..].starts_with(before.unwrap_or_default());
        if quoted {
            cursor += 1;
        }
        let boundary_at = if quoted { start - 1 } else { start };
        let boundary = code[..boundary_at]
            .chars()
            .next_back()
            .is_none_or(|before| before.is_whitespace() || matches!(before, '{' | ','));
        if boundary
            && let Some(after_colon) = code[cursor..]
                .trim_start_matches([' ', '\t'])
                .strip_prefix(':')
        {
            return Some(code.len() - after_colon.len());
        }
    }
    None
}

/// The byte offset where a line's comment begins, or its length when it has none. A quote opens
/// a quoted scalar only where a value starts, so a quote inside a plain scalar such as
/// `echo "x # note` does not hide the comment that follows it.
pub(crate) fn comment_start(line: &str) -> usize {
    let mut quote = None;
    let mut value_start = true;
    let mut previous: Option<char> = None;
    for (index, character) in line.char_indices() {
        match quote {
            Some(open) => {
                if character == open {
                    quote = None;
                    value_start = false;
                }
            }
            None => match character {
                '#' if previous.is_none_or(char::is_whitespace) => return index,
                '\'' | '"' if value_start => quote = Some(character),
                ':' | ',' | '[' | '{' => value_start = true,
                '-' if value_start => {}
                _ if character.is_whitespace() => {}
                _ => value_start = false,
            },
        }
        previous = Some(character);
    }
    line.len()
}

/// The lines of a workflow and the line range of each top-level job, built in one pass so every
/// lookup scans only that job's lines.
#[derive(Debug)]
pub(crate) struct JobIndex {
    lines: Vec<String>,
    offsets: Vec<usize>,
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
        let indent = |line: &str| line.len() - line.trim_start().len();
        let meaningful = |line: &str| {
            let trimmed = line.trim_start();
            !trimmed.is_empty() && !trimmed.starts_with('#')
        };
        let mut jobs = BTreeMap::new();
        let start = lines.iter().position(|line| {
            line.strip_prefix("jobs")
                .is_some_and(|rest| rest.trim_start().starts_with(':'))
        });
        if let Some(start) = start {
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
            jobs,
        }
    }

    /// The one-based line of `key:` inside `job`, else the job's own line, else 1.
    pub(crate) fn key_line(&self, job: &str, key: &str) -> usize {
        let Some(&(start, end)) = self.jobs.get(job) else {
            return 1;
        };
        (start + 1..end)
            .find(|&number| {
                let line = &self.lines[number];
                find_key(&line[..comment_start(line)], 0, key).is_some()
            })
            .map_or(start + 1, |number| number + 1)
    }

    /// The one-based line where `value` first appears outside comments inside `job`.
    fn value_line(&self, job: &str, value: &str) -> Option<usize> {
        let &(start, end) = self.jobs.get(job)?;
        (start..end)
            .find(|&number| {
                let line = &self.lines[number];
                !occurrences(&line[..comment_start(line)], value).is_empty()
            })
            .map(|number| number + 1)
    }

    /// Whether the byte offset lies inside `job`.
    fn job_contains(&self, job: &str, offset: usize) -> bool {
        self.jobs.get(job).is_some_and(|&(start, end)| {
            offset >= self.offsets[start]
                && self.offsets.get(end).is_none_or(|limit| offset < *limit)
        })
    }

    /// The byte spans of `value` outside comments, not adjacent to a letter or digit.
    fn candidates(&self, value: &str) -> Vec<(usize, usize)> {
        let mut spans = Vec::new();
        for (line, offset) in self.lines.iter().zip(&self.offsets) {
            for start in occurrences(&line[..comment_start(line)], value) {
                spans.push((offset + start, offset + start + value.len()));
            }
        }
        spans
    }
}

/// The starts of `value` in `code` that are not adjacent to a letter or digit.
fn occurrences(code: &str, value: &str) -> Vec<usize> {
    if value.is_empty() {
        return Vec::new();
    }
    let word = |character: Option<char>| character.is_some_and(char::is_alphanumeric);
    code.match_indices(value)
        .map(|(start, _)| start)
        .filter(|&start| {
            !word(code[..start].chars().next_back())
                && !word(code[start + value.len()..].chars().next())
        })
        .collect()
}

/// The key of a `key:` mapping line, plain or quoted.
fn key_name(line: &str) -> Option<String> {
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
    rest.trim_start().starts_with(':').then(|| name.to_owned())
}

/// The one-based line of `key:` inside job `job`, else the job's own line, else 1.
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

    fn rewritten(source: &str) -> String {
        let plan = plan_source(PATH, source);
        assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
        plan.rewritten.expect("a rewrite")
    }

    fn refusal(source: &str) -> String {
        let plan = plan_source(PATH, source);
        assert!(plan.rewritten.is_none());
        plan.refusals.first().expect("a refusal").message.clone()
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
    fn never_edits_a_comment_after_an_unbalanced_quote() {
        let source = format!(
            "jobs:\n{}    with: {{komizo-ref: {OLD}}}\n  notes:\n    runs-on: ubuntu-24.04\n    steps:\n      \
             - run: echo \"unbalanced # komizo-ref: {OLD}\n",
            call("publish", NEW, "")
        );
        assert_eq!(
            comment_start("      - run: echo \"unbalanced # komizo-ref: x"),
            30
        );
        let plan = plan_source(PATH, &source);
        assert_eq!(plan.changes.len(), 1, "{plan:?}");
        assert_eq!(
            plan.rewritten.as_deref(),
            Some(
                source
                    .replacen(
                        &format!("komizo-ref: {OLD}}}"),
                        &format!("komizo-ref: {NEW}}}"),
                        1
                    )
                    .as_str()
            )
        );
    }

    #[test]
    fn locates_quoted_keys_and_values_on_the_next_line() {
        for with in [
            format!("    with:\n      \"komizo-ref\": {OLD}\n"),
            format!("    with:\n      komizo-ref:\n        {OLD}\n"),
            format!("    with: {{'komizo-ref': \"{OLD}\", other: {OLD}x}}\n"),
        ] {
            let source = format!("jobs:\n{}", call("publish", NEW, &with));
            assert_eq!(
                rewritten(&source),
                source
                    .replacen(&format!("{OLD}\n"), &format!("{NEW}\n"), 1)
                    .replacen(&format!("{OLD}\""), &format!("{NEW}\""), 1)
            );
        }
    }

    #[test]
    fn refuses_an_alias_with_an_accurate_reason() {
        let source = format!(
            "x-pin: &pin {OLD}\njobs:\n{}",
            call("publish", NEW, "    with:\n      komizo-ref: *pin\n")
        );
        assert!(
            refusal(&source).starts_with("Could not locate the value of komizo-ref in job publish"),
            "{}",
            refusal(&source)
        );
    }

    #[test]
    fn refuses_what_it_cannot_align() {
        let with = |value: &str| format!("    with: {{komizo-ref: {value}}}\n");
        for (source, message) in [
            (
                format!(
                    "jobs:\n{}{}",
                    call("a", NEW, &with(NEW)),
                    call("b", OLD, &with(OLD))
                ),
                "more than one Komizo commit",
            ),
            (
                format!("jobs:\n{}", call("a", NEW, "")),
                "passes no komizo-ref",
            ),
            (
                format!("jobs:\n{}", call("a", NEW, &with("'${{ inputs.ref }}'"))),
                "is an expression",
            ),
            (
                format!("jobs:\n{}", call("a", NEW, &with("12345"))),
                "not a string",
            ),
            (
                format!("jobs:\n{}", call("a", NEW, &with("null"))),
                "not a string",
            ),
            (
                format!("jobs:\n{}", call("a", "main", &with(OLD))),
                "to a full commit SHA",
            ),
            (
                format!(
                    "jobs:\n{}",
                    call("a", NEW, &with(OLD)).replace("nicodes/komizo", "Nicodes/Komizo")
                ),
                "Akros matches the provider path exactly",
            ),
        ] {
            assert!(
                refusal(&source).contains(message),
                "{message}: {}",
                refusal(&source)
            );
        }
    }

    #[test]
    fn ignores_files_and_jobs_the_check_does_not_compare() {
        let source = format!(
            "jobs:\n{}",
            call("a", NEW, &format!("    with: {{komizo-ref: {OLD}}}\n"))
        );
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
                &format!("    with:\n      komizo-ref: {OLD} # stale since {OLD}\n"),
            ));
        }
        source
    }

    fn parses(run: impl FnOnce()) -> usize {
        let before = parses_on_this_thread();
        run();
        parses_on_this_thread() - before
    }

    #[test]
    fn planning_many_stale_jobs_takes_two_parses() {
        for (jobs, comments) in [(1, 0), (40, 0), (40, 2000)] {
            let source = stale_jobs(jobs, comments);
            let mut plan = FilePlan::default();
            assert_eq!(
                parses(|| plan = plan_source(PATH, &source)),
                2,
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
    }

    #[test]
    fn confirms_candidates_one_by_one_within_a_fixed_budget() {
        let elsewhere = format!(
            "jobs:\n{}  other:\n    runs-on: ubuntu-24.04\n    env: {{OLD_PIN: {OLD}}}\n    steps: [{{run: echo}}]\n",
            call(
                "publish",
                NEW,
                &format!("    with: {{komizo-ref: {OLD}}}\n")
            )
        );
        let mut plan = FilePlan::default();
        // The value occurs twice, so the quick path does not apply: the initial parse, one
        // per candidate, and the final confirmation.
        assert_eq!(parses(|| plan = plan_source(PATH, &elsewhere)), 4);
        assert_eq!(
            plan.rewritten.as_deref(),
            Some(
                elsewhere
                    .replacen(
                        &format!("komizo-ref: {OLD}"),
                        &format!("komizo-ref: {NEW}"),
                        1
                    )
                    .as_str()
            )
        );

        let crowded = format!(
            "{elsewhere}  more:\n    runs-on: ubuntu-24.04\n    env:\n{}    steps: [{{run: echo}}]\n",
            (0..MAX_CANDIDATES)
                .map(|n| format!("      V{n}: {OLD}\n"))
                .collect::<String>()
        );
        let mut plan = FilePlan::default();
        assert_eq!(parses(|| plan = plan_source(PATH, &crowded)), 1);
        assert!(plan.rewritten.is_none());
        assert!(
            plan.refusals[0].message.contains(&format!(
                "more than the {MAX_CANDIDATES} this command examines"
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
