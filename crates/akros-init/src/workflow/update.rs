use super::{MAX_WORKFLOW_BYTES, Workflow};
use crate::{Change, Result, Snapshot, apply, read_existing_bounded};
use akros_config::{CONFIG_PATH, PIN_PATH, Pin};
use std::fs;
use std::path::Path;
use toml_edit::DocumentMut;

/// Render the candidate away from the caller. Use the verified target release for `render`.
pub fn update(
    root: &Path,
    target: &Pin,
    declarations: Option<&str>,
    write: bool,
    render: impl FnOnce(&Path) -> Result<()>,
) -> Result<Vec<&'static str>> {
    let config = required(root, CONFIG_PATH)?;
    let pin = required(root, PIN_PATH)?;
    let candidate_config = candidate_config(std::str::from_utf8(&config.contents)?, declarations)?;
    let candidate_pin = candidate_pin(std::str::from_utf8(&pin.contents)?, target)?;
    let candidate = candidate_config.parse::<DocumentMut>()?;
    let declarations = candidate
        .get("workflows")
        .and_then(|item| item.as_table_like())
        .filter(|table| !table.is_empty())
        .ok_or("Declare a workflow in akros.toml to update it")?;
    let mut workflows = Vec::new();
    for workflow in Workflow::ALL {
        let key = match workflow {
            Workflow::Ci => "ci",
            Workflow::Merge => "merge",
            Workflow::Release => "release",
            Workflow::Deploy => "deploy",
        };
        if declarations.contains_key(key) {
            let path = workflow.path();
            workflows.push((path, read_existing_bounded(root, path, MAX_WORKFLOW_BYTES)?));
        }
    }
    if workflows.len() != declarations.len() {
        return Err("Use an installed Akros that supports all the workflow declarations".into());
    }

    #[cfg(unix)]
    let staged = {
        use std::os::unix::fs::PermissionsExt;
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?
    };
    #[cfg(not(unix))]
    let staged = tempfile::tempdir()?;
    fs::create_dir(staged.path().join(".akros"))?;
    fs::write(staged.path().join(CONFIG_PATH), &candidate_config)?;
    fs::write(staged.path().join(PIN_PATH), &candidate_pin)?;
    render(staged.path())?;

    let mut changed = Vec::new();
    let mut planned = Vec::new();
    let mut plan = |path, previous: Option<Snapshot>, contents: String| {
        if !previous
            .as_ref()
            .is_some_and(|file| file.contents == contents.as_bytes())
        {
            changed.push(path);
            planned.push(Change {
                path: root.join(path),
                previous,
                contents,
            });
        }
    };
    // These inputs can also affect the render when their planned bytes are unchanged.
    for (path, snapshot) in [(CONFIG_PATH, &config), (PIN_PATH, &pin)] {
        if required(root, path)?.contents != snapshot.contents {
            return Err(format!("{path} changed while preparing the workflow update").into());
        }
    }
    plan(CONFIG_PATH, Some(config), candidate_config);
    plan(PIN_PATH, Some(pin), candidate_pin);

    let outputs = fs::read_dir(staged.path().join(".github/workflows"))?
        .collect::<std::io::Result<Vec<_>>>()?;
    if outputs.len() != workflows.len() {
        return Err("The target release did not render exactly the declared workflows".into());
    }
    for (path, previous) in workflows {
        let current = read_existing_bounded(root, path, MAX_WORKFLOW_BYTES)?;
        if current.as_ref().map(|file| &file.contents)
            != previous.as_ref().map(|file| &file.contents)
        {
            return Err(format!("{path} changed while preparing the workflow update").into());
        }
        let output = required(staged.path(), path)?;
        plan(path, previous, String::from_utf8(output.contents)?);
    }
    if write {
        apply(planned)?;
    }
    Ok(changed)
}

fn required(root: &Path, path: &str) -> Result<Snapshot> {
    read_existing_bounded(root, path, MAX_WORKFLOW_BYTES)?
        .ok_or_else(|| format!("{path} is missing").into())
}

fn candidate_config(source: &str, declarations: Option<&str>) -> Result<String> {
    let Some(declarations) = declarations else {
        return Ok(source.to_owned());
    };
    let mut current = source.parse::<DocumentMut>()?;
    let patch = declarations.parse::<DocumentMut>()?;
    let workflows = patch
        .get("workflows")
        .filter(|_| patch.len() == 1)
        .and_then(|item| item.as_table_like())
        .ok_or("The declarations file must contain only the workflows table")?;
    if current
        .get("workflows")
        .and_then(|item| item.as_table_like())
        .is_some_and(|table| table.iter().any(|(key, _)| !workflows.contains_key(key)))
    {
        return Err("Keep all existing workflow declarations in the replacement table".into());
    }
    current.insert("workflows", patch["workflows"].clone());
    let candidate = current.to_string();
    if candidate.len() as u64 > MAX_WORKFLOW_BYTES {
        return Err("The updated akros.toml exceeds 1 MiB".into());
    }
    Ok(candidate)
}

fn candidate_pin(source: &str, target: &Pin) -> Result<String> {
    let current = Pin::parse(source)?;
    let mut candidate = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        let key = line.trim_start();
        let key = key.strip_prefix("- ").unwrap_or(key).trim_start();
        if key.starts_with("uses:") {
            candidate.push_str(&line.replacen(current.sha(), target.sha(), 1).replacen(
                current.tag().as_str(),
                target.tag().as_str(),
                1,
            ));
        } else {
            candidate.push_str(line);
        }
    }
    if Pin::parse(&candidate)? != *target {
        return Err("Could not replace the Akros action pin".into());
    }
    Ok(candidate)
}
