use crate::{Change, Result, apply, declared_ci_template, read_existing_bounded};
use akros_config::{Config, proof::CI};
use std::fmt;
use std::io;
use std::path::Path;

const MAX_WORKFLOW_BYTES: u64 = 1024 * 1024;
const NO_CI: &str = "Declare workflows.ci in akros.toml to manage the CI workflow";

#[derive(Debug, PartialEq, Eq)]
pub enum Drift {
    Missing,
    Edited,
}

impl fmt::Display for Drift {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Missing => "The generated workflow is missing",
            Self::Edited => "The workflow differs from the generated template",
        })
    }
}

pub fn check_ci(root: &Path, config: &Config) -> io::Result<Option<Drift>> {
    let Some(expected) = declared_ci_template(config) else {
        return Ok(None);
    };
    let current = read_existing_bounded(root, CI, MAX_WORKFLOW_BYTES)?;
    Ok(match current {
        None => Some(Drift::Missing),
        Some(file) if file.contents != expected.as_bytes() => Some(Drift::Edited),
        Some(_) => None,
    })
}

pub fn render_ci(root: &Path, config: &Config) -> Result<bool> {
    let expected = declared_ci_template(config).ok_or(NO_CI)?;
    let previous = read_existing_bounded(root, CI, MAX_WORKFLOW_BYTES)?;
    if previous
        .as_ref()
        .is_some_and(|file| file.contents == expected.as_bytes())
    {
        return Ok(false);
    }
    apply(vec![Change {
        path: root.join(CI),
        previous,
        contents: expected.to_owned(),
    }])?;
    Ok(true)
}
