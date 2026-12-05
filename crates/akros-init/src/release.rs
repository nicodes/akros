use crate::Result;
use akros_config::{Pin, ReleaseTag};
use serde_json::Value;
use std::process::Command;

const REPOSITORY: &str = "nicodes/akros";

pub fn resolve(requested: Option<&str>) -> Result<Pin> {
    resolve_with(requested, |path| {
        let output = Command::new("gh").args(["api", path]).output()?;
        if !output.status.success() {
            return Err(format!(
                "GitHub API request failed for {path}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )
            .into());
        }
        Ok(serde_json::from_slice(&output.stdout)?)
    })
}

fn resolve_with(
    requested: Option<&str>,
    mut api: impl FnMut(&str) -> Result<Value>,
) -> Result<Pin> {
    let requested = requested.map(ReleaseTag::parse).transpose()?;
    let endpoint = match &requested {
        Some(tag) => format!("repos/{REPOSITORY}/releases/tags/{}", tag.as_str()),
        None => format!("repos/{REPOSITORY}/releases/latest"),
    };
    let release = api(&endpoint)?;
    let value = release
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or("GitHub release has no tag")?;
    let tag = ReleaseTag::parse(value)?;
    if release.get("draft").and_then(Value::as_bool) != Some(false)
        || requested.as_ref().is_some_and(|expected| expected != &tag)
    {
        return Err("GitHub did not return the requested published release".into());
    }
    let reference = api(&format!("repos/{REPOSITORY}/git/ref/tags/{}", tag.as_str()))?;
    let mut object = reference
        .get("object")
        .cloned()
        .ok_or("GitHub tag has no object")?;
    for _ in 0..5 {
        let sha = object
            .get("sha")
            .and_then(Value::as_str)
            .ok_or("GitHub tag has no object SHA")?;
        let pin = Pin::from_release(sha, tag.clone())?;
        match object.get("type").and_then(Value::as_str) {
            Some("commit") => return Ok(pin),
            Some("tag") => {
                object = api(&format!("repos/{REPOSITORY}/git/tags/{sha}"))?
                    .get("object")
                    .cloned()
                    .ok_or("GitHub annotated tag has no object")?;
            }
            _ => return Err("GitHub tag does not reference a commit or annotated tag".into()),
        }
    }
    Err("GitHub tag exceeds the annotation depth limit".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn r_setup_verify_resolve_annotated_release_to_exact_commit() {
        let tag = "v2026.12.5-rc.2";
        let annotation = "a".repeat(40);
        let commit = "b".repeat(40);
        let pin = resolve_with(Some(tag), |path| {
            if path.ends_with(&format!("/releases/tags/{tag}")) {
                Ok(json!({"tag_name": tag, "draft": false}))
            } else if path.ends_with(&format!("/git/ref/tags/{tag}")) {
                Ok(json!({"object": {"type": "tag", "sha": annotation}}))
            } else {
                assert!(path.ends_with(&format!("/git/tags/{annotation}")));
                Ok(json!({"object": {"type": "commit", "sha": commit}}))
            }
        })
        .unwrap();
        assert_eq!(pin.sha(), commit);
        assert_eq!(pin.tag().as_str(), tag);
    }

    #[test]
    fn r_setup_verify_refuse_draft_or_mismatched_release() {
        assert!(
            resolve_with(None, |_| Ok(
                json!({"tag_name": "v2026.12.5", "draft": true})
            ))
            .is_err()
        );
        assert!(
            resolve_with(Some("v2026.12.5"), |_| Ok(
                json!({"tag_name": "v2026.12.4", "draft": false})
            ))
            .is_err()
        );
    }
}
