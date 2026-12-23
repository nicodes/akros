//! Dependency audits that fail only for findings the base does not have, so a new advisory about
//! `main` does not block an unrelated change. Without a readable base every finding fails.

use regex::Regex;
use semver::{Version, VersionReq};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::Write,
    path::{Component, Path, PathBuf},
    process::Command,
};

type Result<T> = std::result::Result<T, String>;

pub(super) const LEVELS: [&str; 4] = ["low", "moderate", "high", "critical"];
pub(super) const DENY: [&str; 4] = ["warnings", "unmaintained", "unsound", "yanked"];

/// Files that npm and Bun read next to a lock, also for workspace members.
const MANIFESTS: [&str; 5] = [
    "package.json",
    "package-lock.json",
    "bun.lock",
    ".npmrc",
    "bunfig.toml",
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Tool {
    Cargo,
    Npm,
    Bun,
}

impl Tool {
    pub(super) const ALL: [Self; 3] = [Self::Cargo, Self::Npm, Self::Bun];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Cargo => "cargo",
            Self::Npm => "npm",
            Self::Bun => "bun",
        }
    }

    fn lock(self) -> &'static str {
        match self {
            Self::Cargo => "Cargo.lock",
            Self::Npm => "package-lock.json",
            Self::Bun => "bun.lock",
        }
    }
}

pub(super) struct Policy {
    pub(super) deny: Vec<String>,
    pub(super) level: String,
    pub(super) strict: bool,
}

impl Policy {
    fn denies(&self, kind: &str) -> bool {
        self.deny
            .iter()
            .any(|deny| deny == kind || deny == "warnings")
    }
}

/// One advisory about one package. A finding that does not block is only shown.
#[derive(Debug)]
struct Finding {
    advisory: String,
    package: String,
    title: String,
    versions: BTreeSet<String>,
    blocking: bool,
}

/// The lock that `path` names, or the nearest one from that directory up to the root.
pub(super) fn locate(root: &Path, tool: Tool, path: &str) -> Result<PathBuf> {
    let path = Path::new(path);
    let path = path.strip_prefix(root).unwrap_or(path);
    // Git lists the lock of the root without the `./` that `.` would add.
    let path: PathBuf = path
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect();
    if path.is_absolute() || path.components().any(|part| part.as_os_str() == "..") {
        return Err(format!("{} is outside the repository", path.display()));
    }
    let named = path.file_name().is_some_and(|name| name == tool.lock());
    path.ancestors()
        .skip(usize::from(named))
        .map(|directory| directory.join(tool.lock()))
        .find(|lock| root.join(lock).is_file())
        .ok_or_else(|| format!("No {} for ./{}", tool.lock(), path.display()))
}

pub(super) fn command(tool: Tool, lock: &Path, policy: &Policy) -> Vec<String> {
    let directory = match lock.parent() {
        Some(parent) if parent != Path::new("") => parent.display().to_string(),
        _ => ".".into(),
    };
    let file = lock.display().to_string();
    let mut command: Vec<&str> = match tool {
        Tool::Cargo => vec!["cargo", "audit", "--json", "--file", &file],
        Tool::Npm => vec!["npm", "--prefix", &directory, "audit", "--json"],
        Tool::Bun => vec!["bun", "audit", "--cwd", &directory, "--json"],
    };
    if tool == Tool::Cargo {
        command.extend(
            policy
                .deny
                .iter()
                .flat_map(|kind| ["--deny", kind.as_str()]),
        );
    } else {
        command.extend(["--audit-level", &policy.level]);
    }
    command.into_iter().map(str::to_owned).collect()
}

/// Audits one lock and returns whether it passes, with a report.
pub(super) fn run(
    root: &Path,
    tool: Tool,
    lock: &Path,
    policy: &Policy,
    base: &Result<String>,
) -> Result<(bool, Value)> {
    let findings = scan(root, tool, lock, policy)?;
    let previous = match base {
        _ if !findings.iter().any(|finding| finding.blocking) => Ok(Vec::new()),
        Ok(commit) => scan_base(root, tool, lock, policy, commit),
        Err(_) => Ok(Vec::new()),
    }
    .unwrap_or_else(|error| {
        eprintln!("The base audit failed, so each finding of this lock fails: {error}");
        Vec::new()
    });
    let mut passed = true;
    let mut report = Vec::new();
    for finding in &findings {
        let (status, severity) = if !finding.blocking {
            ("allowed", "note")
        } else if is_new(finding, &findings, &previous) {
            passed = false;
            ("blocking", "error")
        } else {
            ("base", "warning")
        };
        let versions: Vec<_> = finding.versions.iter().map(String::as_str).collect();
        let text = format!(
            "{}: {} {}: {} ({status})",
            lock.display(),
            finding.package,
            versions.join(", "),
            finding.title
        )
        .replace(['\r', '\n'], " ");
        let line = format!("{severity}: {} {text}", finding.advisory);
        eprintln!("{line}");
        if finding.blocking {
            summarize(&line)?;
        }
        report.push(
            json!({"advisory": finding.advisory, "package": finding.package,
            "versions": finding.versions, "status": status}),
        );
    }
    Ok((passed, json!({"lockfile": lock, "findings": report})))
}

/// Adds a line to the summary of the GitHub Actions job. An annotation needs a line that starts with
/// its command, and Mise puts the name of the task there.
fn summarize(line: &str) -> Result<()> {
    let Some(path) = env::var_os("GITHUB_STEP_SUMMARY").filter(|path| !path.is_empty()) else {
        return Ok(());
    };
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| writeln!(file, "- `{}`", line.replace('`', "'")))
        .map_err(|error| format!("the job summary: {error}"))
}

/// The commit to compare with, or why every finding fails.
pub(super) fn base(root: &Path, strict: bool) -> Result<String> {
    let event = env::var("GITHUB_EVENT_NAME").unwrap_or_default();
    if strict {
        return Err("--strict is set".into());
    }
    if event == "schedule" {
        return Err("the event is schedule".into());
    }
    // Someone who starts the scheduled audit by hand asks for the state of main. The same event in
    // ci.yml or deploy.yml proves a commit, so an old finding must not fail it.
    let workflow = env::var("GITHUB_WORKFLOW_REF").unwrap_or_default();
    if event == "workflow_dispatch"
        && ["security.yml", "ops.yml"]
            .iter()
            .any(|name| workflow.contains(&format!("/.github/workflows/{name}@")))
    {
        return Err("this is a manual run of the scheduled audit".into());
    }
    let commit = if env::var_os("GITHUB_ACTIONS").is_some_and(|value| value == "true") {
        // A shallow clone hides the parents from revision syntax, but not from the commit itself.
        let head = git(root, &["cat-file", "-p", "HEAD"])?;
        let parents: Vec<_> = head
            .lines()
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.strip_prefix("parent "))
            .collect();
        // The parent of a pull request's own head can already contain the finding it adds.
        if event == "pull_request" && parents.len() < 2 {
            return Err("HEAD is not the merge commit of the pull request".into());
        }
        parents.first().ok_or("HEAD has no parent")?.to_string()
    } else {
        git(root, &["merge-base", "HEAD", "origin/main"])?
            .trim()
            .to_owned()
    };
    git(root, &["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .map_err(|_| format!("the base commit {commit} is not in this checkout"))?;
    Ok(commit)
}

fn git(root: &Path, arguments: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .current_dir(root)
        .args(arguments)
        .output()
        .map_err(|error| format!("git: {error}"))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git {}: {}", arguments.join(" "), error.trim()));
    }
    String::from_utf8(output.stdout).map_err(|error| error.to_string())
}

fn scan_base(
    root: &Path,
    tool: Tool,
    lock: &Path,
    policy: &Policy,
    commit: &str,
) -> Result<Vec<Finding>> {
    let directory = lock.parent().unwrap_or(Path::new(""));
    let scope = Path::new(".").join(directory).display().to_string();
    let listed = git(
        root,
        &["ls-tree", "-rz", "--name-only", commit, "--", &scope],
    )?;
    let files: Vec<_> = listed
        .split_terminator('\0')
        .map(Path::new)
        .filter(|path| {
            *path == lock
                || tool != Tool::Cargo
                    && path
                        .file_name()
                        .is_some_and(|name| MANIFESTS.iter().any(|manifest| name == *manifest))
        })
        .collect();
    if !files.contains(&lock) {
        eprintln!(
            "The base has no {}, so each of its findings is new",
            lock.display()
        );
        return Ok(Vec::new());
    }
    let copy = tempfile::tempdir().map_err(|error| error.to_string())?;
    for file in files {
        let target = copy.path().join(file);
        let contents = git(root, &["show", &format!("{commit}:./{}", file.display())])?;
        fs::create_dir_all(target.parent().expect("a file in the copy has a parent"))
            .and_then(|()| fs::write(target, contents))
            .map_err(|error| error.to_string())?;
    }
    scan(root, tool, &copy.path().join(lock), policy)
}

/// Runs the audit tool. Its JSON decides, because its exit code is the same for a finding and
/// for an audit that could not run.
fn scan(root: &Path, tool: Tool, lock: &Path, policy: &Policy) -> Result<Vec<Finding>> {
    let command = command(tool, lock, policy);
    let line = command.join(" ");
    let output = Command::new(&command[0])
        .current_dir(root)
        .args(&command[1..])
        .output()
        .map_err(|error| format!("{line}: {error}"))?;
    let errors = String::from_utf8_lossy(&output.stderr);
    eprint!("{errors}");
    // cargo audit only prints an error when it cannot look for yanked versions.
    if tool == Tool::Cargo
        && policy.denies("yanked")
        && errors.lines().any(|line| line.starts_with("error:"))
    {
        return Err(format!("{line} was not complete"));
    }
    let text = fs::read_to_string(root.join(lock))
        .map_err(|error| format!("{}: {error}", lock.display()))?;
    let findings = serde_json::from_slice(&output.stdout)
        .ok()
        .and_then(|report| findings(tool, &report, &text, policy))
        .ok_or_else(|| format!("{line} gave no audit result"))?;
    if !output.status.success() && !findings.iter().any(|finding| finding.blocking) {
        return Err(format!("{line} failed without a finding"));
    }
    Ok(findings)
}

/// Reads the findings of one report, or `None` if it is not a complete audit report.
fn findings(tool: Tool, report: &Value, lock: &str, policy: &Policy) -> Option<Vec<Finding>> {
    let mut result: BTreeMap<(String, String), Finding> = BTreeMap::new();
    let mut add = |advisory: &str, package: &str, title: &str, versions, blocking| {
        let finding = result
            .entry((package.to_owned(), advisory.to_owned()))
            .or_insert_with(|| Finding {
                advisory: advisory.to_owned(),
                package: package.to_owned(),
                title: title.to_owned(),
                versions: BTreeSet::new(),
                blocking,
            });
        finding.versions.extend::<BTreeSet<String>>(versions);
    };
    if tool == Tool::Cargo {
        let vulnerabilities = report["vulnerabilities"]["list"].as_array()?;
        let warnings = report["warnings"].as_object()?;
        let warnings = warnings
            .iter()
            .map(|(kind, entries)| Some((kind.as_str(), entries.as_array()?)))
            .collect::<Option<Vec<_>>>()?;
        for (kind, entries) in std::iter::once(("", vulnerabilities)).chain(warnings) {
            for entry in entries {
                let version = entry["package"]["version"].as_str()?.to_owned();
                add(
                    entry["advisory"]["id"].as_str().unwrap_or(kind),
                    entry["package"]["name"].as_str()?,
                    entry["advisory"]["title"].as_str().unwrap_or(kind),
                    BTreeSet::from([version]),
                    kind.is_empty() || policy.denies(kind),
                );
            }
        }
        return Some(result.into_values().collect());
    }
    let (packages, entries, range) = if tool == Tool::Npm {
        (&report["vulnerabilities"], "/via", "range")
    } else {
        (report, "", "vulnerable_versions")
    };
    let locked = locked(tool, lock)?;
    let minimum = LEVELS.iter().position(|level| *level == policy.level)?;
    for (package, details) in packages.as_object()? {
        // A name in npm's list refers to the package that has the advisory.
        for entry in details.pointer(entries)?.as_array()? {
            if entry.is_string() {
                continue;
            }
            let package = entry["name"].as_str().unwrap_or(package);
            let severity = entry["severity"].as_str()?;
            let url = entry["url"].as_str()?;
            let versions = locked.get(package).cloned().unwrap_or_default();
            add(
                url.rsplit('/').next()?,
                package,
                entry["title"].as_str().unwrap_or(url),
                affected(versions, entry[range].as_str()?),
                LEVELS
                    .iter()
                    .position(|level| *level == severity)
                    .map_or(severity != "info", |level| level >= minimum),
            );
        }
    }
    Some(result.into_values().collect())
}

/// The locked versions of each package. npm and Bun do not report the installed versions.
fn locked(tool: Tool, lock: &str) -> Option<BTreeMap<String, BTreeSet<String>>> {
    let mut result: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut add = |name: &str, version: &str| {
        result
            .entry(name.to_owned())
            .or_default()
            .insert(version.to_owned());
    };
    if tool == Tool::Npm {
        let lock: Value = serde_json::from_str(lock).ok()?;
        for (path, package) in lock["packages"].as_object()? {
            let (Some((_, name)), Some(version)) = (
                path.rsplit_once("node_modules/"),
                package["version"].as_str(),
            ) else {
                continue;
            };
            add(package["name"].as_str().unwrap_or(name), version);
        }
    } else {
        // Each package of the text lock is a list that starts with name@version.
        let entry = Regex::new(r#":\s*\["(@?[^"@]+)@([^"]+)""#).expect("the pattern is valid");
        for package in entry.captures_iter(lock) {
            add(&package[1], &package[2]);
        }
    }
    Some(result)
}

/// The versions in an npm range, or all of them if none can be matched.
fn affected(versions: BTreeSet<String>, range: &str) -> BTreeSet<String> {
    let ranges: Vec<_> = range
        .split("||")
        .map(|range| {
            let terms: Vec<_> = range
                .split_whitespace()
                .map(|term| {
                    let exact = term.starts_with(|first: char| first.is_ascii_digit());
                    format!("{}{term}", if exact { "=" } else { "" })
                })
                .collect();
            VersionReq::parse(&terms.join(", "))
        })
        .collect();
    let matched: BTreeSet<_> = versions
        .iter()
        .filter(|version| {
            Version::parse(version).is_ok_and(|version| {
                ranges
                    .iter()
                    .any(|range| range.as_ref().is_ok_and(|range| range.matches(&version)))
            })
        })
        .cloned()
        .collect();
    if matched.is_empty() {
        versions
    } else {
        matched
    }
}

/// A finding is new if the base does not have its advisory for this package, or if the change
/// has more vulnerable versions of the package and this finding is about an added one.
fn is_new(finding: &Finding, findings: &[Finding], base: &[Finding]) -> bool {
    let versions = |findings: &[Finding]| -> BTreeSet<String> {
        findings
            .iter()
            .filter(|other| other.blocking && other.package == finding.package)
            .flat_map(|other| other.versions.clone())
            .collect()
    };
    let known = base.iter().any(|other| {
        other.blocking && other.package == finding.package && other.advisory == finding.advisory
    });
    let before = versions(base);
    !known || versions(findings).len() > before.len() && !finding.versions.is_subset(&before)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(deny: &[&str], level: &str) -> Policy {
        Policy {
            deny: deny.iter().map(|kind| (*kind).to_owned()).collect(),
            level: level.into(),
            strict: false,
        }
    }

    /// Whether each blocking finding of `change` is new.
    fn new(change: &[Finding], base: &[Finding]) -> Vec<(String, bool)> {
        change
            .iter()
            .filter(|finding| finding.blocking)
            .map(|finding| (finding.package.clone(), is_new(finding, change, base)))
            .collect()
    }

    fn cargo(entries: &[(&str, &str, &str)]) -> Vec<Finding> {
        let list: Vec<_> = entries
            .iter()
            .map(|(id, name, version)| {
                json!({"advisory": {"id": id, "title": "Example"},
                    "package": {"name": name, "version": version}})
            })
            .collect();
        let report = json!({"vulnerabilities": {"list": list}, "warnings": {}});
        findings(Tool::Cargo, &report, "", &policy(&[], "high")).unwrap()
    }

    #[test]
    fn only_an_added_finding_is_new() {
        let one = [("R-1", "a", "1.0.0")];
        let check = |change: &[_], base: &[_], expected: &[(&str, bool)]| {
            let expected: Vec<_> = expected
                .iter()
                .map(|(name, new)| ((*name).to_owned(), *new))
                .collect();
            assert_eq!(new(&cargo(change), &cargo(base)), expected);
        };
        check(&one, &one, &[("a", false)]);
        check(&one, &[], &[("a", true)]);
        check(&[], &one, &[]);
        check(
            &[one[0], ("R-2", "b", "1.0.0")],
            &one,
            &[("a", false), ("b", true)],
        );
        // Another vulnerable version instead of the old one is not new, a second one is.
        check(&[("R-1", "a", "1.1.0")], &one, &[("a", false)]);
        check(&[one[0], ("R-1", "a", "1.1.0")], &one, &[("a", true)]);
        // Another advisory about the same package is new.
        check(
            &[one[0], ("R-2", "a", "1.0.0")],
            &one,
            &[("a", false), ("a", true)],
        );
    }

    #[test]
    fn cargo_warnings_block_only_when_denied() {
        let report = json!({"vulnerabilities": {"list": []}, "warnings": {
            "yanked": [{"advisory": null, "package": {"name": "a", "version": "1.0.0"}}],
            "unsound": [{"advisory": {"id": "R-1", "title": "Example"},
                "package": {"name": "b", "version": "1.0.0"}}]}});
        for (deny, expected) in [
            (vec![], vec![]),
            (vec!["yanked"], vec!["yanked"]),
            (vec!["warnings"], vec!["yanked", "R-1"]),
        ] {
            let result = findings(Tool::Cargo, &report, "", &policy(&deny, "high")).unwrap();
            assert_eq!(result.len(), 2);
            let blocking: Vec<_> = result
                .iter()
                .filter(|finding| finding.blocking)
                .map(|finding| finding.advisory.as_str())
                .collect();
            assert_eq!(blocking, expected);
        }
    }

    #[test]
    fn npm_and_bun_reports_use_the_locked_versions_and_the_level() {
        let npm_lock = json!({"packages": {"": {"version": "9.0.0"},
            "node_modules/a": {"version": "1.0.0"},
            "node_modules/b/node_modules/a": {"version": "1.1.0"},
            "node_modules/c/node_modules/a": {"version": "2.0.0"},
            "node_modules/alias": {"name": "@x/b", "version": "1.0.0"}}})
        .to_string();
        let bun_lock = r#"{"packages": {
            "a": ["a@1.0.0", "", {}, "sha512-x"],
            "b/a": ["a@1.1.0", "", {"dependencies": {"d": "1"}}, "sha512-x"],
            "c/a": ["a@2.0.0", "", {}, "sha512-x"],
            "alias": ["@x/b@1.0.0", "", {}, "sha512-x"],
        }}"#;
        let advisory = |id: &str, severity: &str, name: &str| {
            json!({"url": format!("https://example.invalid/{id}"), "title": "Example",
                "severity": severity, "name": name, "range": ">=1.0.0 <1.2.0 || 1.5.0",
                "vulnerable_versions": ">=1.0.0 <1.2.0 || 1.5.0"})
        };
        let npm = json!({"vulnerabilities": {
            "a": {"via": [advisory("G-1", "high", "a"), advisory("G-2", "moderate", "a")]},
            "@x/b": {"via": [advisory("G-3", "critical", "@x/b")]},
            "parent": {"via": ["a"]}}});
        let bun = json!({"a": [advisory("G-1", "high", "a"), advisory("G-2", "moderate", "a")],
            "@x/b": [advisory("G-3", "critical", "@x/b")]});
        for (tool, report, lock) in [
            (Tool::Npm, &npm, npm_lock.as_str()),
            (Tool::Bun, &bun, bun_lock),
        ] {
            let result = findings(tool, report, lock, &policy(&[], "high")).unwrap();
            let summary: Vec<_> = result
                .iter()
                .map(|finding| {
                    let versions: Vec<_> = finding.versions.iter().map(String::as_str).collect();
                    (finding.advisory.as_str(), versions, finding.blocking)
                })
                .collect();
            assert_eq!(
                summary,
                [
                    ("G-3", vec!["1.0.0"], true),
                    ("G-1", vec!["1.0.0", "1.1.0"], true),
                    ("G-2", vec!["1.0.0", "1.1.0"], false),
                ]
            );
        }
    }

    #[test]
    fn an_error_report_is_not_an_audit() {
        let policy = policy(&[], "high");
        let error = json!({"message": "request failed", "error": {"summary": ""}});
        for tool in Tool::ALL {
            assert!(findings(tool, &error, r#"{"packages":{}}"#, &policy).is_none());
        }
        assert!(
            findings(Tool::Bun, &json!({}), "", &policy)
                .unwrap()
                .is_empty()
        );
    }
}
