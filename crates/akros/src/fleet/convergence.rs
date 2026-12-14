mod manifests;
mod ranges;
#[cfg(test)]
mod tests;

use super::{Pins, revision, scope::repository};
use semver::Version;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum Ecosystem {
    Cargo,
    Npm,
    Mise,
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct Source {
    manifest: String,
    section: String,
    name: String,
}

#[derive(Serialize)]
struct Requirement {
    kind: &'static str,
    values: Vec<String>,
    #[serde(skip)]
    range: Option<ranges::Range>,
}

impl Requirement {
    fn registry(kind: Ecosystem, text: &str) -> Self {
        let range = match kind {
            Ecosystem::Cargo => ranges::cargo(text),
            Ecosystem::Npm => ranges::npm(text),
            Ecosystem::Mise => unreachable!(),
        };
        if range.is_some() {
            Self {
                kind: "semver",
                values: vec![text.to_owned()],
                range,
            }
        } else if kind == Ecosystem::Npm && matches!(text, "latest" | "next" | "beta" | "canary") {
            Self {
                kind: "tag",
                values: vec![text.to_owned()],
                range: None,
            }
        } else {
            Self::redacted("unsupported_requirement")
        }
    }

    fn redacted(kind: &'static str) -> Self {
        Self {
            kind,
            values: Vec::new(),
            range: None,
        }
    }
}

#[derive(Serialize)]
struct Observation {
    checkout: String,
    #[serde(flatten)]
    source: Source,
    #[serde(skip_serializing_if = "Option::is_none")]
    inherited_from: Option<Source>,
    requirement: Requirement,
}

#[derive(Serialize)]
struct Diagnostic {
    checkout: String,
    manifest: Option<String>,
    section: Option<String>,
    code: &'static str,
}

#[derive(Default)]
struct Report {
    groups: BTreeMap<(Ecosystem, String), Vec<Observation>>,
    diagnostics: Vec<Diagnostic>,
}

impl Report {
    fn diagnostic(
        &mut self,
        checkout: &str,
        manifest: Option<&str>,
        section: Option<&str>,
        code: &'static str,
    ) {
        self.diagnostics.push(Diagnostic {
            checkout: checkout.to_owned(),
            manifest: manifest.map(str::to_owned),
            section: section.map(str::to_owned),
            code,
        });
    }

    fn record(&mut self, ecosystem: Ecosystem, name: &str, observation: Observation) {
        self.groups
            .entry((ecosystem, name.to_owned()))
            .or_default()
            .push(observation);
    }
}

pub(super) fn report(root: &Path, members: &BTreeMap<String, Pins>) -> Result<Value, String> {
    let mut report = Report::default();
    let mut checkouts = BTreeMap::new();
    for key in members.keys() {
        let Ok(checkout) = repository(root, key) else {
            report.diagnostic(key, None, None, "invalid_checkout");
            continue;
        };
        let Ok(source) = revision(&checkout) else {
            report.diagnostic(key, None, None, "unresolved_checkout_revision");
            continue;
        };
        let manifests = manifests::collect(&checkout, key, &mut report);
        checkouts.insert(key, json!({"head": source, "manifests": manifests}));
    }
    let groups: Vec<_> = report
        .groups
        .into_iter()
        .map(|((ecosystem, name), observations)| group(ecosystem, &name, observations))
        .collect();
    Ok(json!({
        "version": 1,
        "operation": "dependencies",
        "ok": report.diagnostics.is_empty(),
        "input": "working_tree",
        "checkouts": checkouts,
        "groups": groups,
        "diagnostics": report.diagnostics,
    }))
}

fn group(ecosystem: Ecosystem, name: &str, mut observations: Vec<Observation>) -> Value {
    observations.sort_by(|a, b| (&a.checkout, &a.source).cmp(&(&b.checkout, &b.source)));
    let checkouts: BTreeSet<_> = observations.iter().map(|item| &item.checkout).collect();
    let requirements: Vec<_> = observations.iter().map(|item| &item.requirement).collect();
    let comparable = requirements
        .iter()
        .all(|item| !item.values.is_empty() && item.kind != "unsupported_tool_selector");
    let literals: BTreeSet<_> = requirements.iter().map(|item| &item.values).collect();
    let different = comparable.then_some(literals.len() > 1);
    let (status, candidate) = if different.is_none() {
        ("review_required", None)
    } else if observations.len() == 1 {
        ("single_source", None)
    } else if different == Some(false) {
        ("aligned", None)
    } else if ecosystem == Ecosystem::Mise
        && requirements
            .iter()
            .all(|requirement| requirement.kind == "exact_pins")
    {
        ("different_pins", mise_candidate(&literals))
    } else if ecosystem == Ecosystem::Mise {
        ("different_tool_selectors", None)
    } else if let Some(ranges) = requirements
        .iter()
        .map(|item| item.range.as_ref())
        .collect::<Option<Vec<_>>>()
    {
        match ranges::shared_version(ranges.into_iter()) {
            Some(version) => (
                "compatible_requirements",
                Some(json!({
                    "version": version.to_string(),
                    "basis": "requirement_intersection",
                })),
            ),
            None => ("incompatible_requirements", None),
        }
    } else {
        ("review_required", None)
    };
    json!({
        "ecosystem": ecosystem,
        "name": name,
        "checkout_count": checkouts.len(),
        "status": status,
        "literal_differences": different,
        "candidate": candidate,
        "observations": observations,
    })
}

fn mise_candidate(literals: &BTreeSet<&Vec<String>>) -> Option<Value> {
    let versions = literals
        .iter()
        .map(|values| {
            let [value] = values.as_slice() else {
                return None;
            };
            Some((mise_version(value)?, value))
        })
        .collect::<Option<Vec<_>>>()?;
    let (candidate, spelling) = versions.iter().max()?;
    if versions.iter().all(|(version, value)| {
        version.major == candidate.major
            && (version.major != 0 || version.minor == candidate.minor)
            && version.pre == candidate.pre
            && (version.pre.is_empty() || version.pre.as_str() == "stable")
            && version.build.is_empty()
            && value.starts_with('v') == spelling.starts_with('v')
    }) {
        return Some(json!({
            "version": spelling,
            "basis": "highest_declared_pin_in_release_series",
        }));
    }
    None
}

fn mise_version(text: &str) -> Option<Version> {
    Version::parse(text.strip_prefix('v').unwrap_or(text)).ok()
}
