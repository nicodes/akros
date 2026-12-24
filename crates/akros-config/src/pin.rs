use crate::{Error, document::parse_yaml, read_text};
use std::path::Path;

pub const PIN_PATH: &str = ".akros/action.yml";
pub const ACTION: &str = "nicodes/akros/actions/app";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    sha: String,
    tag: ReleaseTag,
}

impl Pin {
    pub fn from_release(sha: &str, tag: ReleaseTag) -> Result<Self, Error> {
        if !is_commit_sha(sha) {
            return Err(Error::new(PIN_PATH, "expected a 40-character commit SHA"));
        }
        Ok(Self {
            sha: sha.to_owned(),
            tag,
        })
    }

    pub fn load(root: &Path) -> Result<Self, Error> {
        Self::parse(&read_text(root, PIN_PATH)?)
    }

    pub fn parse(source: &str) -> Result<Self, Error> {
        let mut uses = source.lines().filter_map(|line| {
            let line = line.trim_start();
            let key = line.strip_prefix("- ").unwrap_or(line).trim_start();
            key.strip_prefix("uses:").map(str::trim)
        });
        let Some(value) = uses.next().filter(|_| uses.next().is_none()) else {
            return Err(Error::new(PIN_PATH, "expected exactly one uses line"));
        };
        let (reference, tag) = value.split_once(" # ").ok_or_else(|| {
            Error::new(
                PIN_PATH,
                "expected a release tag in the comment after the action reference",
            )
        })?;
        let (action, sha) = reference.trim().rsplit_once('@').ok_or_else(|| {
            Error::new(PIN_PATH, "expected an action reference pinned to a commit")
        })?;
        if action != ACTION || !is_commit_sha(sha) {
            return Err(Error::new(
                PIN_PATH,
                format!("expected {ACTION} pinned to a 40-character commit SHA"),
            ));
        }
        let document = parse_yaml(PIN_PATH, source)?;
        let steps = document
            .pointer("/runs/steps")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| Error::new(PIN_PATH, "expected a composite action steps list"))?;
        let actual: Vec<_> = steps.iter().filter_map(|step| step.get("uses")).collect();
        if actual.len() != 1 || actual[0].as_str() != Some(reference.trim()) {
            return Err(Error::new(
                PIN_PATH,
                "the pinned action must be a composite action step",
            ));
        }
        let tag =
            ReleaseTag::parse(tag.trim()).map_err(|error| Error::new(PIN_PATH, error.message))?;
        Ok(Self {
            sha: sha.to_owned(),
            tag,
        })
    }

    pub fn sha(&self) -> &str {
        &self.sha
    }

    pub fn tag(&self) -> &ReleaseTag {
        &self.tag
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseTag(String);

impl ReleaseTag {
    pub fn parse(tag: &str) -> Result<Self, Error> {
        if is_release_tag(tag) {
            Ok(Self(tag.to_owned()))
        } else {
            Err(Error::new(
                "release tag",
                "expected a release tag in vX.Y.Z format",
            ))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub fn is_commit_sha(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_release_tag(tag: &str) -> bool {
    let Some(tag) = tag.strip_prefix('v') else {
        return false;
    };
    let mut parts = tag.split('.');
    (0..3).all(|_| {
        parts.next().is_some_and(|part| {
            !part.is_empty()
                && (part.len() == 1 || !part.starts_with('0'))
                && part.bytes().all(|byte| byte.is_ascii_digit())
        })
    }) && parts.next().is_none()
}
