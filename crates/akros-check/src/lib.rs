#![forbid(unsafe_code)]

mod source;
mod tasks;
mod workflow;

use akros_config::{CONFIG_PATH, Config, PIN_PATH, Pin, Rule, Stack, read_yaml};
use std::fmt;
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    pub rule: Rule,
    pub path: String,
    pub message: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "error {} {}: {}",
            self.rule.id(),
            self.path,
            self.message
        )
    }
}

impl Finding {
    pub fn annotation(&self) -> String {
        let path = annotation_escape(&self.path)
            .replace(':', "%3A")
            .replace(',', "%2C");
        format!(
            "::error file={path},title={}::{}",
            self.rule.id(),
            annotation_escape(&self.message)
        )
    }
}

fn annotation_escape(value: &str) -> String {
    value
        .replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

pub fn find_root(start: &Path) -> Option<&Path> {
    start
        .ancestors()
        .find(|ancestor| ancestor.join(CONFIG_PATH).is_file())
}

pub fn explain(id: &str) -> Option<&'static str> {
    let rules = [
        (
            Rule::Tasks,
            "Define the documented Mise tasks and have test invoke every ordinary test group.",
        ),
        (
            Rule::Help,
            "Use a single literal printf or echo command so help works offline.",
        ),
        (
            Rule::NoBuild,
            "Put dependency installation and product builds in the setup and build tasks.",
        ),
        (
            Rule::NoEmpty,
            "Provide real task commands and keep product tests in tests/.",
        ),
        (
            Rule::Pin,
            "Forward the standard inputs through one exact, release-tagged Akros SHA pin.",
        ),
        (
            Rule::NoReuse,
            "Call ./.akros from app workflows to keep the updateable pin in one place.",
        ),
        (
            Rule::Sha,
            "Pin remote actions by full commit SHA. Use major tags for GitHub-owned actions.",
        ),
        (
            Rule::Permissions,
            "Set workflow-level permissions to {} and grant only the scopes needed by each job.",
        ),
        (
            Rule::Secrets,
            "Keep named secrets in the applicable privileged workflow jobs and keep PR CI read-only.",
        ),
        (
            Rule::PullRequestTarget,
            "Run PR validation on pull_request without privileged access.",
        ),
        (
            Rule::Refs,
            "Make privileged jobs check out the current repository's trusted source.",
        ),
        (
            Rule::Checkout,
            "Begin app workflow jobs with a credential-free checkout.",
        ),
        (
            Rule::Structure,
            "Keep the stack's CI, publication or delivery, and merge workflows with their required triggers.",
        ),
        (
            Rule::Runners,
            "Use an allowed hosted runner or explicitly opt in to an installed Blacksmith runner.",
        ),
        (
            Rule::Dependabot,
            "Update GitHub Actions daily, group Akros separately, and enable the manifest ecosystems in use.",
        ),
        (
            Rule::Images,
            "Use official upstream images pinned by digest.",
        ),
        (
            Rule::Zero,
            "Remove legacy provider references from tracked and unignored source.",
        ),
        (
            Rule::Mise,
            "Declare the Akros binary and GitHub CLI in Mise and lock the configured tools.",
        ),
    ];
    rules
        .into_iter()
        .find_map(|(rule, explanation)| (rule.id() == id).then_some(explanation))
}

pub fn check(root: &Path) -> Result<Vec<Finding>, Box<dyn std::error::Error>> {
    let config = Config::load(root)?;
    let mut check = Check {
        root,
        config,
        findings: Vec::new(),
    };

    check.pin();
    tasks::check(&mut check);
    let paths = source::paths(root)?;
    workflow::check(&mut check, &paths);
    source::check(&mut check, &paths);

    Ok(check.findings)
}

struct Check<'a> {
    root: &'a Path,
    config: Config,
    findings: Vec<Finding>,
}

impl Check<'_> {
    fn report(&mut self, rule: Rule, path: &str, message: impl Into<String>) {
        if self
            .config
            .check
            .allow
            .iter()
            .any(|entry| entry.rule == rule && entry.path == path)
        {
            return;
        }
        self.findings.push(Finding {
            rule,
            path: path.to_owned(),
            message: message.into(),
        });
    }

    fn pin(&mut self) {
        if let Err(error) = Pin::load(self.root) {
            self.report(Rule::Pin, PIN_PATH, error.to_string());
            return;
        }
        let Ok(document) = read_yaml(self.root, PIN_PATH) else {
            return;
        };
        let valid = document
            .pointer("/runs/using")
            .and_then(serde_json::Value::as_str)
            == Some("composite")
            && document
                .pointer("/runs/steps")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|steps| steps.len() == 1)
            && ["task", "cache", "subject-path"].into_iter().all(|input| {
                document
                    .get("inputs")
                    .and_then(|inputs| inputs.get(input))
                    .is_some()
                    && document
                        .pointer("/runs/steps/0/with")
                        .and_then(|fields| fields.get(input))
                        .and_then(serde_json::Value::as_str)
                        == Some(format!("${{{{ inputs.{input} }}}}").as_str())
            });
        if !valid {
            self.report(
                Rule::Pin,
                PIN_PATH,
                "Use one composite step that forwards task, cache, and subject-path inputs",
            );
        }
    }

    fn required_workflows(&self) -> &'static [&'static str] {
        match self.config.stack {
            Stack::RustCli | Stack::GodotAddon => &["ci.yml", "release.yml", "merge.yml"],
            Stack::GodotGame | Stack::ReactNative => {
                &["ci.yml", "deploy.yml", "ops.yml", "merge.yml"]
            }
        }
    }
}
