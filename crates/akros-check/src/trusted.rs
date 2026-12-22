//! The trusted CI run builds `main` code that nobody proposed: a push to `main`, or a dispatch on
//! `main` without a proposed dependency head, which is how the merge robot asks for final-source
//! CI after it merges with the workflow token. Only jobs limited to that run may save caches,
//! because every later run restores them.
//!
//! A CI job that saves is a twin: `ci.yml` excludes a job from the trusted run with
//! `!(<trusted>) &&` and adds `<job>-main`, an exact copy limited to the trusted run.

use crate::{Check, Rule, Scope};
use akros_config::expression::{self, Token};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

pub(crate) const TRUSTED: &str = "github.ref == 'refs/heads/main' && (github.event_name == 'push' || github.event_name == 'workflow_dispatch' && inputs.head == '')";
const TWIN: &str = "-main";
/// Keys a twin may change. Every other key must match the job it mirrors.
const OWN: &[&str] = &["if", "name", "cache-mode", "permissions"];
/// The mirrored keys, in the order findings name them.
const MIRRORED: &[&str] = &[
    "runs-on",
    "strategy",
    "env",
    "defaults",
    "services",
    "container",
    "timeout-minutes",
    "outputs",
    "continue-on-error",
    "needs",
    "steps",
];

fn condition(job: &Value) -> Option<Vec<Token>> {
    job.get("if")
        .and_then(Value::as_str)
        .and_then(expression::tokenize)
}

fn trusted() -> String {
    expression::render(&expression::tokenize(TRUSTED).expect("the trusted guard tokenizes"))
}

/// Whether the job runs only for the trusted run.
pub(crate) fn is_trusted(job: &Value) -> bool {
    condition(job).is_some_and(|tokens| expression::render(expression::strip(&tokens)) == trusted())
}

/// For a job whose condition is `!(<trusted>) && <rest>`, the normalised rest.
pub(crate) fn excluded_rest(job: &Value) -> Option<String> {
    let tokens = condition(job)?;
    let tokens = expression::strip(&tokens);
    if expression::split(tokens, "||").len() > 1 {
        return None;
    }
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate() {
        match token {
            Token::Open | Token::OpenIndex => depth += 1,
            Token::Close | Token::CloseIndex => depth = depth.saturating_sub(1),
            Token::Operator("&&") if depth == 0 => {
                let exclusion = format!("!({})", trusted());
                return (expression::render(&tokens[..index]) == exclusion)
                    .then(|| expression::render(&tokens[index + 1..]));
            }
            _ => {}
        }
    }
    None
}

/// The job ids a job needs. GitHub matches `needs` entries with job ids without regard to ASCII
/// case, so each entry resolves to the id it matches.
fn needs<'a>(jobs: &'a Map<String, Value>, job: &'a Value) -> Vec<&'a str> {
    names(&job["needs"])
        .into_iter()
        .map(|name| canonical(jobs, name))
        .collect()
}

fn canonical<'a>(jobs: &'a Map<String, Value>, name: &'a str) -> &'a str {
    if jobs.contains_key(name) {
        return name;
    }
    jobs.keys()
        .find(|id| id.eq_ignore_ascii_case(name))
        .map_or(name, String::as_str)
}

/// The job a trusted copy mirrors: its id without the `-main` suffix, in any case.
fn original_of<'a>(jobs: &'a Map<String, Value>, name: &'a str) -> Option<&'a str> {
    let split = name.len().checked_sub(TWIN.len())?;
    let (original, suffix) = (name.get(..split)?, name.get(split..)?);
    (!original.is_empty() && suffix.eq_ignore_ascii_case(TWIN)).then(|| canonical(jobs, original))
}

fn names(value: &Value) -> Vec<&str> {
    match value {
        Value::String(name) => vec![name.as_str()],
        Value::Array(names) => names.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

/// Checks that every excluded job has its trusted twin and that jobs after an excluded job still
/// run on `main`. A half-applied migration tests nothing on `main`, so these are errors.
pub(crate) fn check(
    check: &mut Check<'_>,
    path: &str,
    jobs: &Map<String, Value>,
    aggregate: impl Fn(&Value) -> bool,
) {
    let excluded: BTreeSet<&str> = jobs
        .iter()
        .filter(|(_, job)| excluded_rest(job).is_some())
        .map(|(name, _)| name.as_str())
        .collect();
    let twin_of = |name: &str| format!("{name}{TWIN}");
    let find = |name: &str| {
        jobs.iter()
            .find(|(id, _)| id.eq_ignore_ascii_case(name))
            .map(|(_, job)| job)
    };
    let mut findings = Vec::new();
    let mut report = |name: &str, message: String| findings.push((name.to_owned(), message));
    if excluded.is_empty() && !jobs.values().any(is_trusted) {
        return;
    }
    // Later rules rely on exact names, so ask for them first.
    let ids: Vec<&String> = jobs.keys().collect();
    for (index, first) in ids.iter().enumerate() {
        for second in &ids[index + 1..] {
            if first.eq_ignore_ascii_case(second) {
                report(
                    second,
                    format!(
                        "Rename {first} or {second}: GitHub matches job ids without regard to case, so these two are ambiguous"
                    ),
                );
            }
        }
    }
    for (name, job) in jobs {
        for need in names(&job["needs"]) {
            let id = canonical(jobs, need);
            if id != need {
                report(
                    name,
                    format!("Write needs: {id} in {name} exactly as the job id, not {need}"),
                );
            }
        }
    }
    let required = &check.config.merge.required_checks;
    for (name, job) in jobs {
        if !is_trusted(job) {
            continue;
        }
        let Some(original) = original_of(jobs, name).filter(|original| excluded.contains(original))
        else {
            report(
                name,
                format!(
                    "Name the trusted-run job {name} after the job it copies, as <job>{TWIN}, and start that job's condition with !({TRUSTED}) &&"
                ),
            );
            continue;
        };
        if let Some((key, need)) = reads_excluded_needs(jobs, &jobs[original], &excluded) {
            report(
                name,
                format!(
                    "{name} cannot copy {original}: {original}.{key} reads {need}, which the copy does not have, so anything guarded by it is skipped or empty on trusted runs. Stop reading excluded jobs through needs in shared keys, or keep {original} unexcluded with cache-mode: read and remove {name}"
                ),
            );
        }
        if let Some(key) = first_difference(jobs, &jobs[original], job, &excluded) {
            report(
                name,
                format!(
                    "Make {name} an exact copy of {original}: {key} differs. Only if, name, cache-mode and permissions may differ, and needs names the {TWIN} copy of each excluded job"
                ),
            );
        }
        let own = job["name"].as_str().unwrap_or(name);
        let shared = own.contains("${{")
            || check_names(jobs, name).contains(own)
            || required.iter().any(|required| required == own);
        if shared {
            report(
                name,
                format!(
                    "Give {name} a literal name that no other check uses, such as Main - Test, so a skipped {name} never satisfies a required check"
                ),
            );
        }
    }
    for original in &excluded {
        let twin = twin_of(original);
        if !find(&twin).is_some_and(is_trusted) {
            report(
                original,
                format!(
                    "Add {twin}, a copy of {original} with if: {TRUSTED}. Without it, {original} does not run on main"
                ),
            );
        }
    }
    for (name, job) in jobs {
        if excluded.contains(name.as_str()) || is_trusted(job) {
            continue;
        }
        let needed = needs(jobs, job);
        for original in needed.iter().filter(|need| excluded.contains(*need)) {
            let twin = twin_of(original);
            if !aggregate(job) {
                report(
                    name,
                    format!(
                        "Exclude {name} from the trusted run like {original} and add {name}{TWIN} that needs {twin}. Trusted runs skip {original}, so {name} would not run on main"
                    ),
                );
                continue;
            }
            let runs_after_skips = condition(job)
                .is_some_and(|tokens| expression::calls(&tokens, &["always", "cancelled"]));
            if !needed.iter().any(|need| need.eq_ignore_ascii_case(&twin))
                || !runs_after_skips
                || !reads_either(job, original, &twin)
            {
                report(
                    name,
                    format!(
                        "Make {name} need both {original} and {twin}, run with always(), and read their results only as ${{{{ needs.{original}.result == 'skipped' && needs.{twin}.result || needs.{original}.result }}}}"
                    ),
                );
            }
        }
    }
    for (name, message) in findings {
        check.report_scoped(Rule::Structure, path, 1, Some(Scope::Job(&name)), message);
    }
}

/// The literal check names other jobs can report.
fn check_names<'a>(jobs: &'a Map<String, Value>, except: &str) -> BTreeSet<&'a str> {
    jobs.iter()
        .filter(|(name, _)| name.as_str() != except)
        .flat_map(|(name, job)| match job["name"].as_str() {
            Some(display) if display.contains("${{") => {
                display.split('\'').skip(1).step_by(2).collect::<Vec<_>>()
            }
            Some(display) => vec![display],
            None => vec![name.as_str()],
        })
        .collect()
}

fn first_difference(
    jobs: &Map<String, Value>,
    original: &Value,
    twin: &Value,
    excluded: &BTreeSet<&str>,
) -> Option<String> {
    let empty = Map::new();
    let original = original.as_object().unwrap_or(&empty);
    let twin = twin.as_object().unwrap_or(&empty);
    let mut keys: Vec<&str> = original
        .keys()
        .chain(twin.keys())
        .map(String::as_str)
        .filter(|key| !OWN.contains(key))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    keys.sort_by_key(|key| {
        MIRRORED
            .iter()
            .position(|known| known == key)
            .unwrap_or(MIRRORED.len())
    });
    keys.into_iter()
        .find(|key| {
            if *key == "needs" {
                let expected: Vec<String> = names(original.get("needs").unwrap_or(&Value::Null))
                    .into_iter()
                    .map(|need| canonical(jobs, need))
                    .map(|need| {
                        if excluded.contains(need) {
                            format!("{need}{TWIN}").to_ascii_lowercase()
                        } else {
                            need.to_ascii_lowercase()
                        }
                    })
                    .collect();
                let actual: Vec<String> = names(twin.get("needs").unwrap_or(&Value::Null))
                    .into_iter()
                    .map(str::to_ascii_lowercase)
                    .collect();
                expected != actual
            } else {
                original.get(*key) != twin.get(*key)
            }
        })
        .map(str::to_owned)
}

/// A reference to the `needs` context: a named job, or one Akros cannot name.
#[derive(Debug, PartialEq, Eq)]
enum Need {
    Job(String),
    Unknown,
}

impl Need {
    fn describe(&self) -> String {
        match self {
            Self::Job(name) => format!("needs.{name}"),
            Self::Unknown => "the needs context in a form Akros cannot resolve".to_owned(),
        }
    }
}

/// The expressions in a value, with the references each makes to `needs`: an `if` string is one
/// expression, and any other string contributes its `${{ }}` segments. Text the tokenizer cannot
/// read counts as an unknown reference.
fn expressions(value: &Value, key: Option<&str>, out: &mut Vec<(Option<Vec<Token>>, Vec<Need>)>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                expressions(value, Some(key), out);
            }
        }
        Value::Array(values) => {
            for value in values {
                expressions(value, None, out);
            }
        }
        Value::String(text) if key == Some("if") => out.push(parsed(text)),
        Value::String(text) => {
            let mut rest = text.as_str();
            while let Some(start) = rest.find("${{") {
                let after = &rest[start + 3..];
                let Some(end) = after.find("}}") else {
                    out.push((None, vec![Need::Unknown]));
                    break;
                };
                out.push(parsed(&after[..end]));
                rest = &after[end + 2..];
            }
        }
        _ => {}
    }
}

fn parsed(text: &str) -> (Option<Vec<Token>>, Vec<Need>) {
    match expression::tokenize(text) {
        Some(tokens) => {
            let needs = references(&tokens);
            (Some(tokens), needs)
        }
        None => (None, vec![Need::Unknown]),
    }
}

/// The `needs` references in an expression: `needs.<job>`, `needs['<job>']`, and anything else
/// that reads the context, such as `needs.*` or `toJSON(needs)`, as unknown.
fn references(tokens: &[Token]) -> Vec<Need> {
    let mut found = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let Token::Word(word) = token else {
            continue;
        };
        let word = word.to_ascii_lowercase();
        if word == "needs" {
            found.push(match &tokens[index + 1..] {
                [Token::OpenIndex, Token::Text(name), Token::CloseIndex, ..] => {
                    Need::Job(name.to_ascii_lowercase())
                }
                _ => Need::Unknown,
            });
        } else if let Some(rest) = word.strip_prefix("needs.") {
            let name = rest.split('.').next().unwrap_or_default();
            found.push(if name.is_empty() || name.contains('*') {
                Need::Unknown
            } else {
                Need::Job(name.to_owned())
            });
        }
    }
    found
}

/// The first shared key of a mirrored job that reads an excluded job through `needs`. An unknown
/// reference counts when the job needs any excluded job.
fn reads_excluded_needs(
    jobs: &Map<String, Value>,
    job: &Value,
    excluded: &BTreeSet<&str>,
) -> Option<(String, String)> {
    let needs_excluded = needs(jobs, job).iter().any(|need| excluded.contains(need));
    let object = job.as_object()?;
    let mut keys: Vec<&String> = object
        .keys()
        .filter(|key| !OWN.contains(&key.as_str()) && key.as_str() != "needs")
        .collect();
    keys.sort_by_key(|key| {
        MIRRORED
            .iter()
            .position(|known| known == key)
            .unwrap_or(MIRRORED.len())
    });
    for key in keys {
        let mut found = Vec::new();
        expressions(&object[key], Some(key), &mut found);
        for need in found.into_iter().flat_map(|(_, needs)| needs) {
            let reads = match &need {
                Need::Job(name) => excluded.iter().any(|job| job.eq_ignore_ascii_case(name)),
                Need::Unknown => needs_excluded,
            };
            if reads {
                return Some((key.clone(), need.describe()));
            }
        }
    }
    None
}

/// Whether an aggregate reads the excluded job and its copy only through the supported form,
/// `needs.<job>.result == 'skipped' && needs.<job>-main.result || needs.<job>.result`.
fn reads_either(job: &Value, original: &str, twin: &str) -> bool {
    let supported = expression::tokenize(&format!(
        "needs.{original}.result == 'skipped' && needs.{twin}.result || needs.{original}.result"
    ))
    .map(|tokens| expression::render(&tokens));
    let mut found = Vec::new();
    for (key, value) in job.as_object().into_iter().flatten() {
        if !matches!(key.as_str(), "needs" | "if" | "name") {
            expressions(value, Some(key), &mut found);
        }
    }
    found.into_iter().all(|(tokens, needs)| {
        let reads = needs.iter().any(|need| match need {
            Need::Job(name) => {
                name.eq_ignore_ascii_case(original) || name.eq_ignore_ascii_case(twin)
            }
            Need::Unknown => true,
        });
        !reads
            || tokens.is_some_and(|tokens| {
                supported.as_ref().is_some_and(|supported| {
                    expression::render(expression::strip(&tokens)).eq_ignore_ascii_case(supported)
                })
            })
    })
}
