use crate::api::{get, http_status};
use crate::{GitHub, Result};
use akros_config::Pin;
use serde::Deserialize;
use std::collections::BTreeSet;

const REPOSITORY: &str = "nicodes/akros";
const MAX_TAG_DEPTH: usize = 8;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    immutable: Option<bool>,
    published_at: Option<String>,
}

#[derive(Deserialize)]
struct Reference {
    object: Object,
}

#[derive(Deserialize)]
struct Object {
    #[serde(rename = "type")]
    kind: String,
    sha: String,
}

pub(crate) fn verify(
    github: &mut impl GitHub,
    pin: &Pin,
) -> Result<std::result::Result<(), &'static str>> {
    let tag = pin.tag().as_str();
    let release: Release = match get(github, &format!("repos/{REPOSITORY}/releases/tags/{tag}")) {
        Ok(release) => release,
        Err(error) if http_status(error.as_ref()) == Some(404) => {
            return Ok(Err("Akros pin names an unpublished release"));
        }
        Err(error) => return Err(error),
    };
    if release.tag_name != tag
        || release.draft
        || release.prerelease
        || release.immutable != Some(true)
        || release.published_at.is_none_or(|date| date.is_empty())
    {
        return Ok(Err("Akros pin requires a published, immutable release"));
    }
    let mut reference: Reference = get(github, &format!("repos/{REPOSITORY}/git/ref/tags/{tag}"))?;
    let mut seen = BTreeSet::new();
    for _ in 0..=MAX_TAG_DEPTH {
        let object = reference.object;
        match object.kind.as_str() {
            "commit" => {
                return Ok(if object.sha == pin.sha() {
                    Ok(())
                } else {
                    Err("Akros pin SHA does not match the immutable release tag")
                });
            }
            "tag"
                if seen.len() < MAX_TAG_DEPTH
                    && Pin::from_release(&object.sha, pin.tag().clone()).is_ok()
                    && seen.insert(object.sha.clone()) =>
            {
                reference = get(
                    github,
                    &format!("repos/{REPOSITORY}/git/tags/{}", object.sha),
                )?;
            }
            _ => break,
        }
    }
    Ok(Err("Akros release tag did not resolve to a commit"))
}
