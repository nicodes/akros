mod worktree;

use super::{Pins, evidence, read, revision, scope};
use evidence::Evidence;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const STAGES: &[&str] = &["ci", "deployment", "live", "authenticated"];

pub(super) fn required(policy: &str) -> Result<&'static [&'static str], String> {
    match policy {
        "ci" | "inactive" => Ok(&STAGES[..1]),
        "fixture" => Ok(&STAGES[..2]),
        "public" => Ok(&STAGES[..3]),
        "authenticated" => Ok(STAGES),
        _ => Err(format!("Unknown verification policy {policy:?}")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    version: u32,
    #[serde(deserialize_with = "evidence::unique_projects")]
    projects: BTreeMap<String, String>,
}

pub(super) fn policies(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let policy: Policy = serde_json::from_str(&read(path)?)
        .map_err(|e| format!("Invalid verification policy: {e}"))?;
    if policy.version != 1 {
        return Err("Expected verification policy version 1".into());
    }
    for (key, policy) in &policy.projects {
        required(policy).map_err(|e| format!("{key}: {e}"))?;
    }
    Ok(policy.projects)
}

pub(super) fn clean(path: &Path) -> Result<(), String> {
    worktree::clean(path).map_err(|issue| issue.message.unwrap_or(issue.code))
}

pub(super) fn status_bytes(path: &Path) -> Result<Vec<u8>, String> {
    worktree::worktree_status(path).map_err(|issue| issue.message.unwrap_or(issue.code))
}

fn check_members<'a>(
    name: &str,
    members: &BTreeMap<String, Pins>,
    actual: impl Iterator<Item = &'a str>,
) -> Result<(), String> {
    let expected: BTreeSet<_> = members.keys().map(String::as_str).collect();
    let actual: BTreeSet<_> = actual.collect();
    let missing: Vec<_> = expected.difference(&actual).copied().collect();
    let unexpected: Vec<_> = actual.difference(&expected).copied().collect();
    if !missing.is_empty() || !unexpected.is_empty() {
        return Err(format!(
            "Verification {name} must match inventory paths. Missing: {missing:?}. Unexpected: {unexpected:?}"
        ));
    }
    Ok(())
}

struct Issue {
    code: String,
    next_action: &'static str,
    stage: Option<&'static str>,
    message: Option<String>,
}

impl Issue {
    fn checkout(code: &str, next_action: &'static str, message: String) -> Self {
        Self {
            code: code.to_owned(),
            next_action,
            stage: None,
            message: Some(message),
        }
    }

    fn evidence(stage: &'static str, code: &str, next_action: &'static str) -> Self {
        Self {
            code: format!("{stage}_{code}"),
            next_action,
            stage: Some(stage),
            message: None,
        }
    }
}

fn stage_issue(
    stage: &'static str,
    receipt: &Value,
    required: bool,
    inactive: bool,
    has_source: bool,
) -> Option<Issue> {
    let supplied = receipt.get("reference").is_some();
    if inactive && stage != "ci" && supplied {
        return Some(Issue::evidence(
            stage,
            "unexpected",
            "review_inactive_policy",
        ));
    }
    if !has_source {
        return None;
    }
    let (code, action) = match receipt["state"].as_str() {
        Some("passed") => return None,
        Some("failed") => ("failed", "resolve_failed_stage"),
        Some("stale") => ("stale", "collect_current_source_evidence"),
        Some("not_applicable") if required => ("required", "collect_required_evidence"),
        Some("unknown") if supplied => ("missing_reference", "add_evidence_reference"),
        Some("unknown") if required => ("missing", "collect_required_evidence"),
        _ => return None,
    };
    Some(Issue::evidence(stage, code, action))
}

fn project(root: &Path, key: &str, policy: &str, required: &[&str], evidence: &Evidence) -> Value {
    let mut source = None;
    let checkout_issue = match scope::repository(root, key) {
        Ok(path) => match revision(&path) {
            Ok(head) => {
                let issue = worktree::issue(&path, &head);
                source = Some(head);
                issue
            }
            Err(message) => Some(Issue::checkout(
                "source_unavailable",
                "resolve_source",
                message,
            )),
        },
        Err(message) => Some(Issue::checkout(
            "checkout_unavailable",
            "restore_checkout",
            message,
        )),
    };

    let inactive = policy == "inactive";
    let mut verification = evidence.report(key, source.as_deref().unwrap_or(""));
    let mut issues: Vec<_> = checkout_issue.into_iter().collect();
    for &stage in STAGES {
        let required = required.contains(&stage);
        let receipt = &mut verification[stage];
        if let Some(issue) = stage_issue(stage, receipt, required, inactive, source.is_some()) {
            issues.push(issue);
        }
        if inactive && stage != "ci" {
            *receipt = json!({"state": "inactive"});
        }
        receipt["required"] = json!(required);
    }
    let ok = issues.is_empty();
    let status = match (ok, inactive) {
        (true, true) => "inactive",
        (true, false) => "verified",
        (false, _) => "blocked",
    };
    let first = issues.first();
    json!({
        "path": key,
        "source": source,
        "policy": policy,
        "ok": ok,
        "status": status,
        "code": first.map_or(status, |issue| issue.code.as_str()),
        "next_action": first.map(|issue| issue.next_action),
        "verification": verification,
        "issues": issues.iter().map(|issue| json!({
            "code": issue.code,
            "next_action": issue.next_action,
            "stage": issue.stage,
            "message": issue.message,
        })).collect::<Vec<_>>(),
    })
}

pub(super) fn report(
    root: &Path,
    members: &BTreeMap<String, Pins>,
    evidence: &Path,
    policy: &Path,
) -> Result<Value, String> {
    let policies = policies(policy)?;
    check_members("policy", members, policies.keys().map(String::as_str))?;
    let evidence = Evidence::load(Some(evidence))?;
    check_members("evidence", members, evidence.paths())?;
    let projects = policies
        .iter()
        .map(|(key, policy)| {
            let stages = required(policy).map_err(|e| format!("{key}: {e}"))?;
            Ok(project(root, key, policy, stages, &evidence))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let inactive = projects
        .iter()
        .filter(|row| row["status"] == "inactive")
        .count();
    let verified = projects
        .iter()
        .filter(|row| row["status"] == "verified")
        .count();
    let blocked = projects.len() - verified - inactive;
    Ok(json!({
        "version": 1,
        "operation": "verify",
        "ok": blocked == 0,
        "root": root,
        "summary": {"selected": projects.len(), "verified": verified, "inactive": inactive, "blocked": blocked},
        "projects": projects,
    }))
}

#[cfg(test)]
mod tests;
