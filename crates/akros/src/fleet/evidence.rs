use super::read;
use serde::{Deserialize, Deserializer, de};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Evidence {
    version: u32,
    #[serde(deserialize_with = "unique_projects")]
    projects: BTreeMap<String, Observations>,
}

pub(super) fn unique_projects<'de, D, T>(deserializer: D) -> Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Projects<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Projects<T> {
        type Value = BTreeMap<String, T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object with unique project paths")
        }

        fn visit_map<M: de::MapAccess<'de>>(self, mut entries: M) -> Result<Self::Value, M::Error> {
            let mut projects = BTreeMap::new();
            while let Some((path, project)) = entries.next_entry::<String, T>()? {
                match projects.entry(path) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(project);
                    }
                    std::collections::btree_map::Entry::Occupied(entry) => {
                        return Err(de::Error::custom(format!(
                            "Repeated project {}",
                            entry.key()
                        )));
                    }
                }
            }
            Ok(projects)
        }
    }

    deserializer.deserialize_map(Projects(PhantomData))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Observations {
    #[serde(default)]
    not_applicable: Vec<String>,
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
        for (key, observations) in &evidence.projects {
            for stage in &observations.not_applicable {
                let supplied = match stage.as_str() {
                    "ci" => observations.ci.is_some(),
                    "deployment" => observations.deployment.is_some(),
                    "live" => observations.live.is_some(),
                    "authenticated" => observations.authenticated.is_some(),
                    _ => return Err(format!("Unknown verification stage {stage} for {key}")),
                };
                if supplied {
                    return Err(format!(
                        "Conflicting receipt and not_applicable for {key} {stage}"
                    ));
                }
            }
        }
        Ok(evidence)
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = &str> {
        self.projects.keys().map(String::as_str)
    }

    pub fn report(&self, key: &str, head: &str) -> Value {
        let rows = self.projects.get(key);
        let mut result = json!({
            "origin":"supplied","scope":"committed_revision_only",
            "ci":summarize(rows.and_then(|r|r.ci.as_ref()),head),
            "deployment":summarize(rows.and_then(|r|r.deployment.as_ref()),head),
            "live":summarize(rows.and_then(|r|r.live.as_ref()),head),
            "authenticated":summarize(rows.and_then(|r|r.authenticated.as_ref()),head)
        });
        if let Some(rows) = rows {
            for stage in &rows.not_applicable {
                result[stage] = json!({"state":"not_applicable"});
            }
        }
        result
    }
}
