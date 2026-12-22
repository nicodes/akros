//! Align the `komizo-ref` input of each delegated job with the commit its workflow pins in `uses`.
//! Dependabot updates only the `uses` pin, so the duplicated input falls behind until it is
//! rewritten. The command edits exactly the values that `akros check` compares and nothing else.

use crate::workflow::{CallFault, KomizoCall, is_commit_sha, komizo_call, owned_workflow};
use akros_config::parse_yaml;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

pub const ROOT: &str = ".github/workflows";
const PROVIDER_REPOSITORY: &str = "nicodes/komizo";
const MAX_BYTES: u64 = 1024 * 1024;
/// Candidate positions examined per value. More than this is treated as unlocatable.
const MAX_CANDIDATES: usize = 64;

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

/// A value the command leaves alone but the caller may want to review.
#[derive(Debug, PartialEq, Eq)]
pub struct Notice {
    pub path: String,
    pub line: usize,
    pub job: String,
    pub key: &'static str,
    pub value: String,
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
            match replace(&root.join(path), original, rewritten) {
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

/// Write `rewritten` to a temporary file beside `target` with the same permissions, then rename
/// it over `target`. The target holds either its old or its new text, never a partial write.
fn replace(target: &Path, original: &str, rewritten: &str) -> io::Result<()> {
    let directory = target.parent().unwrap_or(Path::new("."));
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = directory.join(format!(".{name}.akros-fix-{}.tmp", std::process::id()));
    let result = (|| {
        let metadata = fs::symlink_metadata(target)?;
        if !metadata.is_file() || fs::read(target)? != original.as_bytes() {
            return Err(io::Error::other(
                "the file changed after it was read; run the command again",
            ));
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(rewritten.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::set_permissions(&temporary, metadata.permissions())?;
        fs::rename(&temporary, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Prepare the alignment of every workflow directly under `.github/workflows`.
pub fn plan(root: &Path) -> Result<Plan, Failure> {
    let mut plan = Plan::default();
    let directory = root.join(ROOT);
    if !directory.is_dir() {
        return Ok(plan);
    }
    let failure = |error: io::Error| Failure {
        path: ROOT.to_owned(),
        message: error.to_string(),
    };
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(&directory).map_err(failure)? {
        let name = entry.map_err(failure)?.file_name();
        let lossy = name.to_string_lossy().into_owned();
        if !(lossy.ends_with(".yml") || lossy.ends_with(".yaml")) {
            continue;
        }
        if name.to_str().is_none() {
            plan.refusals.push(Refusal {
                path: format!("{ROOT}/{lossy}"),
                line: 1,
                message: "The workflow file name is not UTF-8. Rename it or align it by hand"
                    .to_owned(),
            });
            continue;
        }
        names.insert(lossy);
    }
    for name in names {
        let path = format!("{ROOT}/{name}");
        let refuse = |message: String| Refusal {
            path: path.clone(),
            line: 1,
            message,
        };
        let file = directory.join(&name);
        let link = match fs::symlink_metadata(&file) {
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
        if metadata.is_dir() {
            continue;
        }
        if !metadata.is_file() {
            plan.refusals
                .push(refuse("The workflow is not a regular file".to_owned()));
            continue;
        }
        if metadata.len() > MAX_BYTES {
            plan.refusals
                .push(refuse("The workflow is larger than 1 MiB".to_owned()));
            continue;
        }
        let bytes = match fs::read(&file) {
            Ok(bytes) => bytes,
            Err(error) => {
                plan.refusals
                    .push(refuse(format!("Could not read the workflow: {error}")));
                continue;
            }
        };
        let Ok(source) = String::from_utf8(bytes) else {
            plan.refusals
                .push(refuse("The workflow is not UTF-8 text".to_owned()));
            continue;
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
                    "The workflow is a symbolic link. Align komizo-ref in the linked file by hand"
                        .to_owned(),
                ));
                continue;
            }
            plan.changes.extend(file_plan.changes);
            plan.rewrites.push((path, source, rewritten));
        }
    }
    Ok(plan)
}

/// Whether `akros fix delivery-refs` would align this workflow without refusing.
pub(crate) fn aligns(path: &str, source: &str) -> bool {
    let plan = plan_source(path, source);
    plan.refusals.is_empty() && plan.rewritten.is_some()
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
    if !owned_workflow(name) {
        return plan;
    }
    let refusal = |line: usize, message: String| Refusal {
        path: path.to_owned(),
        line,
        message,
    };
    let document = match parse_yaml(path, source) {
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
                .push(refusal(key_line(source, job_name, key), message)),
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
        let uses_pointer = format!("/jobs/{}/uses", escape(job_name));
        let uses_line = document
            .pointer(&uses_pointer)
            .and_then(Value::as_str)
            .and_then(|uses| {
                let probe = format!("{uses}-");
                match spans(path, source, &document, &uses_pointer, uses, &probe)[..] {
                    [(start, _)] => Some(line_of(source, start)),
                    _ => None,
                }
            })
            .unwrap_or_else(|| key_line(source, job_name, "uses"));
        match document.pointer(&pointer) {
            Some(Value::String(value)) if *value == pin => {}
            Some(Value::String(value)) if value.contains("${{") => plan.refusals.push(refusal(
                key_line(source, job_name, "komizo-ref"),
                format!(
                    "komizo-ref in job {job_name} is an expression. Replace it by hand with {pin}"
                ),
            )),
            Some(Value::String(value)) => targets.push(Target {
                job: (*job_name).clone(),
                from: value.clone(),
                pointer,
                uses_line,
            }),
            None => plan.refusals.push(refusal(
                key_line(source, job_name, "uses"),
                format!("Job {job_name} passes no komizo-ref. Add with: komizo-ref: {pin} by hand"),
            )),
            Some(value) => plan.refusals.push(refusal(
                key_line(source, job_name, "komizo-ref"),
                format!(
                    "komizo-ref in job {job_name} is {value}, not a string. Set it to {pin} by hand"
                ),
            )),
        }
    }
    notices(&mut plan, path, source, &document, jobs, &pin);
    if !plan.refusals.is_empty() || targets.is_empty() {
        return plan;
    }
    // Locate each value in the text. A span qualifies only if replacing it alone changes
    // exactly that parsed value, which excludes comments, other keys and aliases.
    let mut located = Vec::new();
    for target in &targets {
        match spans(path, source, &document, &target.pointer, &target.from, &pin)[..] {
            [span] => located.push((span, target)),
            ref found => plan.refusals.push(refusal(
                key_line(source, &target.job, "komizo-ref"),
                if found.is_empty() {
                    format!(
                        "Could not locate the value of komizo-ref in job {} in the file's text. Set it to {pin} by hand",
                        target.job
                    )
                } else {
                    format!(
                        "Found komizo-ref of job {} at {} places in the file's text. Set it to {pin} by hand",
                        target.job,
                        found.len()
                    )
                },
            )),
        }
    }
    if !plan.refusals.is_empty() {
        return plan;
    }
    located.sort_by_key(|((start, _), _)| *start);
    if located.windows(2).any(|pair| pair[0].0.1 > pair[1].0.0) {
        plan.refusals.push(refusal(
            1,
            format!("Two komizo-ref values share text. Set them to {pin} by hand"),
        ));
        return plan;
    }
    let mut rewritten = String::with_capacity(source.len());
    let mut cursor = 0;
    for ((start, end), target) in &located {
        rewritten.push_str(&source[cursor..*start]);
        rewritten.push_str(&pin);
        cursor = *end;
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
    rewritten.push_str(&source[cursor..]);
    let mut expected = document.clone();
    for target in &targets {
        if let Some(value) = expected.pointer_mut(&target.pointer) {
            *value = Value::String(pin.clone());
        }
    }
    let spans: Vec<_> = located.iter().map(|(span, _)| *span).collect();
    if parse_yaml(path, &rewritten).ok().as_ref() != Some(&expected)
        || !same_outside(source, &rewritten, &spans, pin.len())
    {
        plan.changes.clear();
        plan.refusals.push(refusal(
            1,
            format!(
                "Could not rewrite komizo-ref without changing other text. Set it to {pin} by hand"
            ),
        ));
        return plan;
    }
    plan.rewritten = Some(rewritten);
    plan
}

/// List checkouts of the Komizo repository at another commit. They are never edited, because
/// `akros check` does not compare them with the pin.
fn notices(
    plan: &mut FilePlan,
    path: &str,
    source: &str,
    document: &Value,
    jobs: &serde_json::Map<String, Value>,
    pin: &str,
) {
    for (job_name, job) in jobs {
        for (index, step) in job["steps"].as_array().into_iter().flatten().enumerate() {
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
            let pointer = format!("/jobs/{}/steps/{index}/with/ref", escape(job_name));
            let probe = format!("{reference}-");
            let line = match spans(path, source, document, &pointer, reference, &probe)[..] {
                [(start, _)] => line_of(source, start),
                _ => key_line(source, job_name, "ref"),
            };
            plan.notices.push(Notice {
                path: path.to_owned(),
                line,
                job: job_name.clone(),
                key: "ref",
                value: reference.to_owned(),
                message: format!(
                    "Not changed; line {line} still references {reference}, a checkout of {PROVIDER_REPOSITORY} in job {job_name}, while the workflow pins {pin}"
                ),
            });
        }
    }
}

/// The byte ranges of `from` in `source` that, replaced alone by `to`, change exactly the value
/// at `pointer` in the parsed document and nothing else.
fn spans(
    path: &str,
    source: &str,
    document: &Value,
    pointer: &str,
    from: &str,
    to: &str,
) -> Vec<(usize, usize)> {
    if from.is_empty() {
        return Vec::new();
    }
    let mut expected = document.clone();
    let Some(value) = expected.pointer_mut(pointer) else {
        return Vec::new();
    };
    *value = Value::String(to.to_owned());
    let word = |character: Option<char>| character.is_some_and(char::is_alphanumeric);
    let candidates: Vec<_> = source
        .match_indices(from)
        .map(|(start, _)| (start, start + from.len()))
        .filter(|&(start, end)| {
            !word(source[..start].chars().next_back()) && !word(source[end..].chars().next())
        })
        .collect();
    if candidates.len() > MAX_CANDIDATES {
        return Vec::new();
    }
    candidates
        .into_iter()
        .filter(|&(start, end)| {
            let text = format!("{}{to}{}", &source[..start], &source[end..]);
            parse_yaml(path, &text).ok().as_ref() == Some(&expected)
        })
        .collect()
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

/// The one-based line of `key:` inside job `job`, else the job's own line, else 1.
pub(crate) fn key_line(source: &str, job: &str, key: &str) -> usize {
    let lines: Vec<_> = source.lines().collect();
    let indent = |line: &str| line.len() - line.trim_start().len();
    let meaningful = |line: &str| {
        let trimmed = line.trim_start();
        !trimmed.is_empty() && !trimmed.starts_with('#')
    };
    let Some(jobs) = lines.iter().position(|line| {
        line.strip_prefix("jobs")
            .is_some_and(|rest| rest.trim_start().starts_with(':'))
    }) else {
        return 1;
    };
    let Some(depth) = lines[jobs + 1..]
        .iter()
        .find(|line| meaningful(line))
        .map(|line| indent(line))
        .filter(|depth| *depth > 0)
    else {
        return 1;
    };
    let declares = |line: &str| {
        let trimmed = line.trim_start();
        [job.to_owned(), format!("'{job}'"), format!("\"{job}\"")]
            .iter()
            .any(|name| {
                trimmed
                    .strip_prefix(name.as_str())
                    .is_some_and(|rest| rest.trim_start().starts_with(':'))
            })
    };
    let mut start = None;
    for (index, line) in lines.iter().enumerate().skip(jobs + 1) {
        if !meaningful(line) {
            continue;
        }
        if indent(line) < depth {
            break;
        }
        if indent(line) == depth && declares(line) {
            start = Some(index);
            break;
        }
    }
    let Some(start) = start else {
        return 1;
    };
    for (index, line) in lines.iter().enumerate().skip(start + 1) {
        if meaningful(line) && indent(line) <= depth {
            break;
        }
        if find_key(&line[..comment_start(line)], 0, key).is_some() {
            return index + 1;
        }
    }
    start + 1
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
