use super::read;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Evidence {
    version: u32,
    projects: BTreeMap<String, Observations>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observations {
    ci: Option<Observation>,
    deployment: Option<Observation>,
    live: Option<Observation>,
    authenticated: Option<Observation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    source: String,
    passed: bool,
    reference: String,
}

fn summarize(record: Option<&Observation>, head: &str) -> Value {
    let Some(record) = record else {
        return json!({"state":"unknown"});
    };
    let state = if record.reference.trim().is_empty() || head.is_empty() {
        "unknown"
    } else if record.source != head {
        "stale"
    } else if record.passed {
        "passed"
    } else {
        "failed"
    };
    json!({"state":state,"source":record.source,"reference":record.reference})
}

impl Evidence {
    pub fn load(file: Option<&Path>) -> Result<Self, String> {
        let Some(file) = file else {
            return Ok(Self {
                version: 1,
                projects: BTreeMap::new(),
            });
        };
        let evidence: Self =
            serde_json::from_str(&read(file)?).map_err(|e| format!("Invalid evidence: {e}"))?;
        if evidence.version != 1 {
            return Err("Expected evidence version 1".into());
        }
        Ok(evidence)
    }
    pub fn report(&self, key: &str, head: &str) -> Value {
        let rows = self.projects.get(key);
        json!({
            "origin":"supplied","scope":"committed_revision_only",
            "ci":summarize(rows.and_then(|r|r.ci.as_ref()),head),
            "deployment":summarize(rows.and_then(|r|r.deployment.as_ref()),head),
            "live":summarize(rows.and_then(|r|r.live.as_ref()),head),
            "authenticated":summarize(rows.and_then(|r|r.authenticated.as_ref()),head)
        })
    }
}
