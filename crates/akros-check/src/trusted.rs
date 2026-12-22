//! The trusted CI run builds `main` code that nobody proposed: a push to `main`, or a dispatch on
//! `main` without a proposed dependency head, which is how the merge robot asks for final-source
//! CI after it merges with the workflow token. Only jobs limited to that run may save caches,
//! because every later run restores them.
//!
//! A CI job that saves is a twin: `ci.yml` excludes a job from the trusted run with
//! `!(<trusted>) &&` and adds `<job>-main`, an exact copy limited to the trusted run.

use crate::expression::{self, Token};
use crate::{Check, Rule, Scope};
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

fn needs(job: &Value) -> Vec<&str> {
    names(&job["needs"])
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
    let mut findings = Vec::new();
    let mut report = |name: &str, message: String| findings.push((name.to_owned(), message));
    let required = &check.config.merge.required_checks;
    for (name, job) in jobs {
        if !is_trusted(job) {
            continue;
        }
        let Some(original) = name
            .strip_suffix(TWIN)
            .filter(|original| excluded.contains(original))
        else {
            report(
                name,
                format!(
                    "Name the trusted-run job {name} after the job it copies, as <job>{TWIN}, and start that job's condition with !({TRUSTED}) &&"
                ),
            );
            continue;
        };
        if let Some(key) = first_difference(&jobs[original], job, &excluded) {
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
        if !jobs.get(&twin).is_some_and(is_trusted) {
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
        let needed = needs(job);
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
            let steps = serde_json::to_string(&job["steps"]).unwrap_or_default();
            let reads_both = !steps.contains(&format!("needs.{original}."))
                || steps.contains(&format!("needs.{twin}."));
            if !needed.contains(&twin.as_str()) || !runs_after_skips || !reads_both {
                report(
                    name,
                    format!(
                        "Make {name} need both {original} and {twin}, run with always(), and accept whichever ran, such as ${{{{ needs.{original}.result == 'skipped' && needs.{twin}.result || needs.{original}.result }}}}"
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

fn first_difference(original: &Value, twin: &Value, excluded: &BTreeSet<&str>) -> Option<String> {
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
                    .map(|need| {
                        if excluded.contains(need) {
                            format!("{need}{TWIN}")
                        } else {
                            need.to_owned()
                        }
                    })
                    .collect();
                let actual: Vec<String> = names(twin.get("needs").unwrap_or(&Value::Null))
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                expected != actual
            } else {
                original.get(*key) != twin.get(*key)
            }
        })
        .map(str::to_owned)
}
