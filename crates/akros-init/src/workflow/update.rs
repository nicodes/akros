use super::{MAX_WORKFLOW_BYTES, Workflow};
use crate::{Change, Result, Snapshot, apply, read_existing_bounded};
use akros_config::{CONFIG_PATH, PIN_PATH, Pin};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use toml_edit::visit_mut::{self, VisitMut};
use toml_edit::{DocumentMut, Item, Table, TableLike};

const ATTRIBUTES: &str = ".gitattributes";

/// Render the candidate away from the caller. Use the verified target release for `render`.
pub fn update(
    root: &Path,
    target: &Pin,
    declarations: Option<&str>,
    write: bool,
    render: impl FnOnce(&Path) -> Result<()>,
) -> Result<Vec<&'static str>> {
    prepare_update(root, target, declarations, render)?.finish(write)
}

pub struct UpdatePlan {
    root: PathBuf,
    staged: tempfile::TempDir,
    files: Vec<(&'static str, Change)>,
}

impl UpdatePlan {
    pub fn changed_paths(&self) -> Vec<&'static str> {
        self.files
            .iter()
            .filter(|(_, change)| differs(change))
            .map(|(path, _)| *path)
            .collect()
    }

    pub fn repeat(
        &self,
        target: &Pin,
        declarations: Option<&str>,
        render: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<Vec<&'static str>> {
        prepare_update(self.staged.path(), target, declarations, render)?.finish(false)
    }

    pub fn finish(self, write: bool) -> Result<Vec<&'static str>> {
        for (path, change) in &self.files {
            ensure_unchanged(&self.root, path, change.previous.as_ref())?;
        }
        let changed = self.changed_paths();
        if write {
            apply(
                self.files
                    .into_iter()
                    .map(|(_, file)| file)
                    .filter(differs)
                    .collect(),
            )?;
        }
        Ok(changed)
    }
}

fn differs(change: &Change) -> bool {
    change
        .previous
        .as_ref()
        .is_none_or(|previous| previous.contents != change.contents.as_bytes())
}

/// Prepare an update without writing the checkout. Render only with a verified target.
pub fn prepare_update(
    root: &Path,
    target: &Pin,
    declarations: Option<&str>,
    render: impl FnOnce(&Path) -> Result<()>,
) -> Result<UpdatePlan> {
    let config = required(root, CONFIG_PATH)?;
    let pin = required(root, PIN_PATH)?;
    let attributes = read_existing_bounded(root, ATTRIBUTES, MAX_WORKFLOW_BYTES)?;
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
            Workflow::Security => "security",
            Workflow::Documentation => "documentation",
            Workflow::Maintenance => "maintenance",
            Workflow::PreviewSignal => "preview_signal",
            Workflow::SourceChecks => "source_checks",
        };
        if declarations.contains_key(key) {
            let path = workflow.path();
            workflows.push((path, read_existing_bounded(root, path, MAX_WORKFLOW_BYTES)?));
        }
    }
    if workflows.len() != declarations.len() {
        return Err("Use an installed Akros that supports all the workflow declarations".into());
    }
    let attributes_source = attributes.as_ref().map_or(&[][..], |file| &file.contents);
    let candidate_attributes = workflow_attributes(
        std::str::from_utf8(attributes_source)?,
        workflows.iter().map(|(path, _)| *path),
    );
    if candidate_attributes.len() as u64 > MAX_WORKFLOW_BYTES {
        return Err("The updated .gitattributes exceeds 1 MiB".into());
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
    let mut files = Vec::new();
    for (path, previous, contents) in [
        (CONFIG_PATH, Some(config), candidate_config),
        (PIN_PATH, Some(pin), candidate_pin),
        (ATTRIBUTES, attributes, candidate_attributes),
    ] {
        fs::write(staged.path().join(path), &contents)?;
        files.push((
            path,
            Change {
                path: root.join(path),
                previous,
                contents,
            },
        ));
    }
    render(staged.path())?;

    for (path, file) in &files {
        if required(staged.path(), path)?.contents != file.contents.as_bytes() {
            return Err(format!("The target release changed the staged {path}").into());
        }
    }

    let outputs = fs::read_dir(staged.path().join(".github/workflows"))?
        .collect::<std::io::Result<Vec<_>>>()?;
    if outputs.len() != workflows.len() {
        return Err("The target release did not render exactly the declared workflows".into());
    }
    for (path, previous) in workflows {
        let output = required(staged.path(), path)?;
        files.push((
            path,
            Change {
                path: root.join(path),
                previous,
                contents: String::from_utf8(output.contents)?,
            },
        ));
    }
    Ok(UpdatePlan {
        root: root.to_owned(),
        staged,
        files,
    })
}

fn ensure_unchanged(root: &Path, path: &str, previous: Option<&Snapshot>) -> Result<()> {
    let current = read_existing_bounded(root, path, MAX_WORKFLOW_BYTES)?;
    if current.as_ref().map(|file| &file.contents) != previous.map(|file| &file.contents) {
        return Err(format!("{path} changed while preparing the workflow update").into());
    }
    Ok(())
}

fn workflow_attributes<'a>(source: &str, paths: impl Iterator<Item = &'a str>) -> String {
    const LF_RULE: &str = " text eol=lf";
    // A later rule can override an earlier one. Reuse only trailing LF rules.
    let trailing_lf_rules: BTreeSet<_> = source
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map_while(|line| line.strip_prefix('/')?.strip_suffix(LF_RULE))
        .collect();
    let mut candidate = source.to_owned();
    for path in paths.filter(|path| !trailing_lf_rules.contains(path)) {
        if !candidate.is_empty() && !candidate.ends_with('\n') {
            candidate.push('\n');
        }
        candidate.push('/');
        candidate.push_str(path);
        candidate.push_str(LF_RULE);
        candidate.push('\n');
    }
    candidate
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
    let original_values: toml::Table = toml::from_str(source)?;
    let requested_values: toml::Table = toml::from_str(declarations)?;
    let original = original_values
        .get("workflows")
        .and_then(toml::Value::as_table);
    let requested = requested_values
        .get("workflows")
        .and_then(toml::Value::as_table)
        .ok_or("The declarations file must contain only the workflows table")?;
    if original == Some(requested) {
        return Ok(source.to_owned());
    }
    if let Some(existing) = current
        .get_mut("workflows")
        .and_then(Item::as_table_like_mut)
    {
        update_workflow_fields(existing, workflows, original, requested);
    } else {
        current.insert("workflows", copy_without_positions(&patch["workflows"]));
    }
    let candidate = current.to_string();
    if candidate.len() as u64 > MAX_WORKFLOW_BYTES {
        return Err("The updated akros.toml exceeds 1 MiB".into());
    }
    Ok(candidate)
}

fn update_workflow_fields(
    current: &mut dyn TableLike,
    requested: &dyn TableLike,
    before: Option<&toml::Table>,
    after: &toml::Table,
) {
    let removed: Vec<_> = current
        .iter()
        .filter(|(key, _)| !requested.contains_key(key))
        .map(|(key, _)| key.to_owned())
        .collect();
    for key in removed {
        current.remove(&key);
    }
    for (key, proposed) in requested.iter() {
        let before = before.and_then(|table| table.get(key));
        let after = after.get(key);
        if before == after {
            continue;
        }
        if let (Some(existing), Some(proposed), Some(after)) = (
            current.get_mut(key).and_then(Item::as_table_like_mut),
            proposed.as_table_like(),
            after.and_then(toml::Value::as_table),
        ) {
            update_workflow_fields(
                existing,
                proposed,
                before.and_then(toml::Value::as_table),
                after,
            );
            continue;
        }
        let mut replacement = copy_without_positions(proposed);
        if let Some(existing) = current.get_mut(key)
            && let (Some(old), Some(new)) = (existing.as_value(), replacement.as_value_mut())
        {
            *new.decor_mut() = old.decor().clone();
            *existing = replacement;
        } else {
            current.insert(key, replacement);
        }
    }
}

fn copy_without_positions(item: &Item) -> Item {
    struct ClearPositions;

    impl VisitMut for ClearPositions {
        fn visit_table_mut(&mut self, table: &mut Table) {
            // Positions belong to the source document. Insert new tables at their destination.
            table.set_position(None);
            visit_mut::visit_table_mut(self, table);
        }
    }

    let mut item = item.clone();
    ClearPositions.visit_item_mut(&mut item);
    item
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
