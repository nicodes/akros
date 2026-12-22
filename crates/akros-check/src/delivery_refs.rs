//! Align the duplicate Komizo commit references in app workflows with the commit that each
//! workflow pins in `uses:`. Dependabot updates only the `uses:` pin, so the `komizo-ref` input
//! and any checkout of the Komizo repository fall behind until they are rewritten.

use crate::workflow::{is_commit_sha, komizo_provider};
use akros_config::parse_yaml;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

const ROOT: &str = ".github/workflows";
const PROVIDER_REPOSITORY: &str = "nicodes/komizo";
const MAX_BYTES: u64 = 1024 * 1024;

/// One value that differs from the pinned commit.
#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub line: usize,
    pub key: &'static str,
    pub from: String,
    pub to: String,
}

/// A workflow the command will not rewrite, and why.
#[derive(Debug, PartialEq, Eq)]
pub struct Refusal {
    pub path: String,
    pub line: usize,
    pub message: String,
}

/// Every change the command would make, prepared without writing anything.
#[derive(Debug, Default)]
pub struct Plan {
    pub changes: Vec<Change>,
    pub refusals: Vec<Refusal>,
    rewrites: Vec<(String, String)>,
}

impl Plan {
    /// Write the prepared files. Refuses to write anything while any workflow was refused.
    pub fn apply(&self, root: &Path) -> Result<(), Box<dyn std::error::Error>> {
        if !self.refusals.is_empty() {
            return Err(
                "refusing to rewrite delivery references until every refusal is resolved".into(),
            );
        }
        for (path, source) in &self.rewrites {
            fs::write(root.join(path), source)?;
        }
        Ok(())
    }

    pub fn json(&self, check: bool, applied: bool) -> Value {
        json!({
            "version": 1,
            "ok": self.refusals.is_empty() && (!check || self.changes.is_empty()),
            "check": check,
            "applied": applied,
            "changes": self.changes.iter().map(|change| json!({
                "path": change.path, "line": change.line, "key": change.key,
                "from": change.from, "to": change.to,
            })).collect::<Vec<_>>(),
            "refusals": self.refusals.iter().map(|refusal| json!({
                "path": refusal.path, "line": refusal.line, "message": refusal.message,
            })).collect::<Vec<_>>(),
        })
    }
}

/// Prepare the rewrite of every workflow directly under `.github/workflows`.
pub fn plan(root: &Path) -> Result<Plan, Box<dyn std::error::Error>> {
    let mut plan = Plan::default();
    let directory = root.join(ROOT);
    let mut names = BTreeSet::new();
    if directory.is_dir() {
        for entry in fs::read_dir(&directory)? {
            let name = entry?.file_name();
            if let Some(name) = name.to_str()
                && (name.ends_with(".yml") || name.ends_with(".yaml"))
            {
                names.insert(name.to_owned());
            }
        }
    }
    for name in names {
        let path = format!("{ROOT}/{name}");
        let metadata = fs::symlink_metadata(root.join(&path))?;
        let link = metadata.is_symlink();
        if !link && !metadata.is_file() {
            continue;
        }
        let refuse = |message: &str| Refusal {
            path: path.clone(),
            line: 1,
            message: message.to_owned(),
        };
        if fs::metadata(root.join(&path))?.len() > MAX_BYTES {
            plan.refusals
                .push(refuse("Expected a workflow file no larger than 1 MiB"));
            continue;
        }
        let source = fs::read_to_string(root.join(&path))?;
        match plan_source(&path, &source) {
            Ok(Some(_)) if link => plan.refusals.push(refuse(
                "This workflow is a symbolic link. Align its references in the linked file by hand",
            )),
            Ok(Some((rewritten, changes))) => {
                plan.changes.extend(changes);
                plan.rewrites.push((path, rewritten));
            }
            Ok(None) => {}
            Err(refusals) => plan.refusals.extend(refusals),
        }
    }
    Ok(plan)
}

struct Target {
    key: &'static str,
    from: String,
    /// JSON pointer to the value in the parsed workflow.
    pointer: String,
}

/// Return the rewritten source and its changes, nothing when it is already aligned, or why the
/// workflow cannot be rewritten mechanically.
fn plan_source(path: &str, source: &str) -> Result<Option<(String, Vec<Change>)>, Vec<Refusal>> {
    if !source.contains(PROVIDER_REPOSITORY) {
        return Ok(None);
    }
    let refuse = |line: usize, message: String| Refusal {
        path: path.to_owned(),
        line,
        message,
    };
    let document = parse_yaml(path, source).map_err(|error| {
        vec![refuse(
            error.line().unwrap_or(1),
            format!("Correct the workflow YAML first: {error}"),
        )]
    })?;
    let Some(jobs) = document["jobs"].as_object() else {
        return Ok(None);
    };
    let mut refusals = Vec::new();
    let mut pins = BTreeSet::new();
    let mut targets = Vec::new();
    let mut callers = Vec::new();
    for (name, job) in jobs {
        let Some((provider, pin)) = job["uses"].as_str().and_then(|uses| uses.rsplit_once('@'))
        else {
            continue;
        };
        if komizo_provider(provider).is_none() {
            continue;
        }
        if !is_commit_sha(pin) {
            refusals.push(refuse(
                key_line(source, name, "uses"),
                format!("Pin {provider} in job {name} to a full commit SHA, not {pin}, before aligning its references"),
            ));
            continue;
        }
        pins.insert(pin.to_owned());
        callers.push(name);
    }
    if pins.len() > 1 {
        refusals.push(refuse(
            1,
            format!(
                "This workflow pins more than one Komizo commit ({}). Choose one commit by hand",
                pins.iter().cloned().collect::<Vec<_>>().join(", ")
            ),
        ));
    }
    let Some(pin) = pins.first().filter(|_| refusals.is_empty()).cloned() else {
        return if refusals.is_empty() {
            Ok(None)
        } else {
            Err(refusals)
        };
    };
    for name in callers {
        let pointer = format!("/jobs/{}/with/komizo-ref", escape(name));
        match document.pointer(&pointer) {
            None => refusals.push(refuse(
                key_line(source, name, "uses"),
                format!("Add with: komizo-ref: {pin} to job {name} by hand"),
            )),
            Some(Value::String(value)) if value.contains("${{") => refusals.push(refuse(
                key_line(source, name, "komizo-ref"),
                format!("komizo-ref in job {name} is an expression. Replace it with {pin} by hand"),
            )),
            Some(Value::String(value)) if *value == pin => {}
            Some(Value::String(value)) => targets.push(Target {
                key: "komizo-ref",
                from: value.clone(),
                pointer,
            }),
            Some(_) => refusals.push(refuse(
                key_line(source, name, "komizo-ref"),
                format!("komizo-ref in job {name} is not a string. Set it to {pin} by hand"),
            )),
        }
    }
    for (name, job) in jobs {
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
            if !checkout || !provider {
                continue;
            }
            let pointer = format!("/jobs/{}/steps/{index}/with/ref", escape(name));
            match document.pointer(&pointer) {
                Some(Value::String(value)) if value.contains("${{") || *value == pin => {}
                Some(Value::String(value)) if is_commit_sha(value) => targets.push(Target {
                    key: "ref",
                    from: value.clone(),
                    pointer,
                }),
                None => {}
                Some(value) => refusals.push(refuse(
                    key_line(source, name, "ref"),
                    format!(
                        "Job {name} checks out {PROVIDER_REPOSITORY} at {}, which is not a commit. Set it to {pin} by hand",
                        value.as_str().map_or_else(|| value.to_string(), str::to_owned)
                    ),
                )),
            }
        }
    }
    if !refusals.is_empty() {
        return Err(refusals);
    }
    if targets.is_empty() {
        return Ok(None);
    }
    let mut expected = document.clone();
    for target in &targets {
        *expected
            .pointer_mut(&target.pointer)
            .expect("target exists") = Value::String(pin.clone());
    }
    let mut rewritten = source.to_owned();
    let mut changes = Vec::new();
    let replacements: BTreeSet<_> = targets
        .iter()
        .map(|target| (target.key, target.from.as_str()))
        .collect();
    for (key, from) in replacements {
        let (next, lines) = replace_values(&rewritten, key, from, &pin);
        rewritten = next;
        changes.extend(lines.into_iter().map(|line| Change {
            path: path.to_owned(),
            line,
            key,
            from: from.to_owned(),
            to: pin.clone(),
        }));
    }
    changes.sort_by_key(|change| change.line);
    if parse_yaml(path, &rewritten).ok().as_ref() != Some(&expected) {
        return Err(vec![refuse(
            changes.first().map_or(1, |change| change.line),
            format!(
                "The same value also appears outside the Komizo references. Set them to {pin} by hand"
            ),
        )]);
    }
    Ok(Some((rewritten, changes)))
}

fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Replace each `key: from` scalar outside comments with `to`, keeping its quoting and every other
/// byte. Returns the new source and the one-based line of every replacement.
fn replace_values(source: &str, key: &str, from: &str, to: &str) -> (String, Vec<usize>) {
    let mut output = String::with_capacity(source.len());
    let mut lines = Vec::new();
    for (number, line) in source.split_inclusive('\n').enumerate() {
        let code = &line[..comment_start(line)];
        let mut cursor = 0;
        let mut replaced = false;
        while let Some((start, end)) = find_value(code, cursor, key, from) {
            output.push_str(&line[cursor..start]);
            output.push_str(to);
            cursor = end;
            replaced = true;
        }
        output.push_str(&line[cursor..]);
        if replaced {
            lines.push(number + 1);
        }
    }
    (output, lines)
}

/// Find the next `key:` at or after `cursor`, returning the byte offset just past its colon.
fn find_key(code: &str, mut cursor: usize, key: &str) -> Option<usize> {
    while let Some(offset) = code[cursor..].find(key) {
        let start = cursor + offset;
        cursor = start + key.len();
        let boundary = code[..start]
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

/// Find the next `key: from` in `code`, returning the byte range of `from`.
fn find_value(code: &str, mut cursor: usize, key: &str, from: &str) -> Option<(usize, usize)> {
    while let Some(colon) = find_key(code, cursor, key) {
        cursor = colon;
        let after_colon = &code[colon..];
        let value = after_colon.trim_start_matches([' ', '\t']);
        if value.len() == after_colon.len() && !value.is_empty() {
            continue;
        }
        let (quote, body) = match value.chars().next() {
            Some(quote @ ('\'' | '"')) => (Some(quote), &value[1..]),
            _ => (None, value),
        };
        if !body.starts_with(from) {
            continue;
        }
        let content_start = code.len() - body.len();
        let after = &body[from.len()..];
        let closed = match quote {
            Some(quote) => after.starts_with(quote),
            None => after
                .chars()
                .next()
                .is_none_or(|next| next.is_whitespace() || matches!(next, ',' | '}')),
        };
        if closed {
            return Some((content_start, content_start + from.len()));
        }
    }
    None
}

/// The byte offset where a line's comment begins, or its length when it has none.
fn comment_start(line: &str) -> usize {
    let mut quote = None;
    let mut previous: Option<char> = None;
    for (index, character) in line.char_indices() {
        let opens = previous
            .is_none_or(|before| before.is_whitespace() || matches!(before, ':' | '{' | '[' | ','));
        match (quote, character) {
            (None, '\'' | '"') if opens => quote = Some(character),
            (Some(open), _) if open == character => quote = None,
            (None, '#') if previous.is_none_or(char::is_whitespace) => return index,
            _ => {}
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

    fn workflow(uses: &str, input: &str, checkout: &str) -> String {
        format!(
            "# Deploy the app\non:\n  push:\npermissions: {{}}\njobs:\n  publish:\n    permissions: {{packages: write}}\n    \
             uses: nicodes/komizo/.github/workflows/publish-packet.yml@{uses}  # pinned\n    \
             with:\n      komizo-ref: '{input}' # keep in step\n  tools:\n    runs-on: ubuntu-24.04\n    \
             steps:\n      - uses: actions/checkout@v7\n        with:\n          repository: nicodes/komizo\n          \
             ref: \"{checkout}\"\n          path: _komizo\n"
        )
    }

    #[test]
    fn rewrites_only_the_duplicate_values() {
        let source = workflow(NEW, OLD, OLD);
        let (rewritten, changes) = plan_source("deploy.yml", &source).unwrap().unwrap();
        assert_eq!(rewritten, workflow(NEW, NEW, NEW));
        assert_eq!(
            changes
                .iter()
                .map(|change| (change.line, change.key))
                .collect::<Vec<_>>(),
            [(10, "komizo-ref"), (17, "ref")]
        );
        assert!(plan_source("deploy.yml", &rewritten).unwrap().is_none());
    }

    #[test]
    fn rewrites_flow_mappings_and_leaves_expressions() {
        let source = format!(
            "jobs:\n  publish:\n    uses: nicodes/komizo/.github/workflows/deploy-packet.yml@{NEW}\n    \
             with: {{komizo-ref: {OLD}, other: {OLD}x}}\n  build:\n    steps:\n      - uses: actions/checkout@v7\n        \
             with: {{repository: nicodes/komizo, ref: '${{{{ inputs.komizo-ref }}}}'}}\n"
        );
        let (rewritten, _) = plan_source("deploy.yml", &source).unwrap().unwrap();
        assert_eq!(
            rewritten,
            source.replacen(
                &format!("komizo-ref: {OLD}"),
                &format!("komizo-ref: {NEW}"),
                1
            )
        );
    }

    #[test]
    fn refuses_ambiguous_workflows() {
        let two_pins = format!(
            "jobs:\n  a:\n    uses: nicodes/komizo/.github/workflows/publish-packet.yml@{NEW}\n    with: {{komizo-ref: {NEW}}}\n  \
             b:\n    uses: nicodes/komizo/.github/workflows/deploy-packet.yml@{OLD}\n    with: {{komizo-ref: {OLD}}}\n"
        );
        let shared = format!(
            "jobs:\n  a:\n    uses: nicodes/komizo/.github/workflows/publish-packet.yml@{NEW}\n    with: {{komizo-ref: {OLD}}}\n  \
             b:\n    uses: ./.github/workflows/local.yml\n    with: {{komizo-ref: {OLD}}}\n"
        );
        let missing = format!(
            "jobs:\n  a:\n    uses: nicodes/komizo/.github/workflows/publish-packet.yml@{NEW}\n"
        );
        let branch = workflow(NEW, NEW, "main");
        for (source, message) in [
            (two_pins, "more than one Komizo commit"),
            (shared, "outside the Komizo references"),
            (missing, "Add with: komizo-ref"),
            (branch, "not a commit"),
        ] {
            let refusals = plan_source("deploy.yml", &source).unwrap_err();
            assert!(refusals[0].message.contains(message), "{refusals:?}");
        }
    }

    #[test]
    fn locates_job_keys() {
        let source = workflow(NEW, OLD, OLD);
        assert_eq!(key_line(&source, "publish", "komizo-ref"), 10);
        assert_eq!(key_line(&source, "publish", "uses"), 8);
        assert_eq!(key_line(&source, "tools", "ref"), 17);
        assert_eq!(key_line(&source, "missing", "uses"), 1);
    }
}
