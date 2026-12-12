#![forbid(unsafe_code)]

mod conversion;
mod release;

use akros_config::{Pin, Stack};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use toml_edit::{DocumentMut, Item, Table};

pub use conversion::{apply_conversion, inspect_conversion};
pub use release::{resolve, resolve_with};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const DELIVERY_TOOL: &str = r#""github:nicodes/komizo" = { version = "v0.7.0", os = ["linux", "macos"], matching = "komizo_", bin = "komizo" }"#;

const TEMPLATES: &[(&str, &str)] = &[
    (
        "akros.toml",
        include_str!("../../../templates/rust-cli/akros.toml"),
    ),
    (
        "mise.toml",
        include_str!("../../../templates/rust-cli/mise.toml"),
    ),
    (
        ".akros/action.yml",
        include_str!("../../../templates/rust-cli/.akros/action.yml"),
    ),
    (
        ".github/dependabot.yml",
        include_str!("../../../templates/rust-cli/.github/dependabot.yml"),
    ),
    (
        ".github/actionlint.yaml",
        include_str!("../../../templates/rust-cli/.github/actionlint.yaml"),
    ),
    (
        ".github/workflows/ci.yml",
        include_str!("../../../templates/rust-cli/.github/workflows/ci.yml"),
    ),
    (
        ".github/workflows/release.yml",
        include_str!("../../../templates/rust-cli/.github/workflows/release.yml"),
    ),
    (
        ".github/workflows/merge.yml",
        include_str!("../../../templates/rust-cli/.github/workflows/merge.yml"),
    ),
];

pub fn template(stack: Stack, path: &str, pin: &Pin) -> Result<String> {
    let source = match (stack, path) {
        (Stack::GodotGame, ".github/workflows/ci.yml") => {
            include_str!("../../../templates/godot-game/.github/workflows/ci.yml")
        }
        (Stack::GodotGame | Stack::GodotAddon, "mise.toml") => {
            include_str!("../../../templates/godot-game/mise.toml")
        }
        (Stack::ReactNative, "mise.toml") => {
            include_str!("../../../templates/react-native/mise.toml")
        }
        (Stack::GithubActions, "mise.toml") => {
            include_str!("../../../templates/github-actions/mise.toml")
        }
        (Stack::GodotGame | Stack::ReactNative, ".github/workflows/deploy.yml") => {
            include_str!("../../../templates/delivery/deploy.yml")
        }
        (Stack::GodotGame | Stack::ReactNative, ".github/workflows/ops.yml") => {
            include_str!("../../../templates/delivery/ops.yml")
        }
        (Stack::GithubActions | Stack::GodotAddon, ".github/workflows/release.yml") => {
            include_str!("../../../templates/github-actions/release.yml")
        }
        _ => TEMPLATES
            .iter()
            .find_map(|(name, source)| (*name == path).then_some(*source))
            .ok_or_else(|| format!("no {} template for {path}", stack.as_str()))?,
    };
    let mut rendered = source.to_owned();
    if path == "mise.toml" && matches!(stack, Stack::GodotGame | Stack::ReactNative) {
        rendered = rendered.replacen("[tools]\n", &format!("[tools]\n{DELIVERY_TOOL}\n"), 1);
    }
    if path == "akros.toml" {
        rendered = rendered.replace(
            "stack = \"rust-cli\"",
            &format!("stack = \"{}\"", stack.as_str()),
        );
    }
    if path == ".github/dependabot.yml" && stack != Stack::RustCli {
        let mut document: serde_json::Value = serde_saphyr::from_str(source)?;
        let updates = document["updates"]
            .as_array_mut()
            .ok_or("Missing update entries")?;
        updates.retain(|entry| entry["package-ecosystem"] != "cargo");
        if stack == Stack::ReactNative {
            updates.push(serde_json::json!({
                "package-ecosystem": "bun",
                "directory": "/app",
                "schedule": {"interval": "weekly"},
            }));
        }
        rendered = serde_saphyr::to_string(&document)?;
    }
    if path == ".github/workflows/ci.yml" && stack != Stack::RustCli {
        rendered = rendered.replace("        with:\n          cache: cargo\n", "");
    }
    Ok(rendered
        .replace("@AKROS_SHA@", pin.sha())
        .replace("@AKROS_TAG@", pin.tag().as_str())
        .replace(
            "@AKROS_VERSION@",
            pin.tag().as_str().trim_start_matches('v'),
        ))
}

pub fn managed_template(stack: Stack, path: &str, pin: &Pin) -> Result<String> {
    let source = template(stack, path, pin)?;
    if !matches!(path, "mise.toml" | "akros.toml") {
        return Ok(source);
    }
    let mut document = source.parse::<DocumentMut>()?;
    if path == "akros.toml" {
        document["stack_version"] = toml_edit::value(1);
    } else {
        let test = document["tasks"]["test"]
            .as_table_mut()
            .ok_or("Missing test task")?;
        test.remove("depends");
        test["run"] = toml_edit::value("akros stack test");
    }
    Ok(document.to_string())
}

pub fn initialize(root: &Path, stack: Stack, pin: &Pin, force: bool) -> Result<Vec<PathBuf>> {
    let workflows = stack
        .required_workflows()
        .iter()
        .map(|name| format!(".github/workflows/{name}"));
    let planned = TEMPLATES
        .iter()
        .filter_map(|(path, _)| {
            (!path.starts_with(".github/workflows/")).then_some((*path).to_owned())
        })
        .chain(workflows)
        .map(|relative| {
            let path = root.join(&relative);
            let existed = read_existing(root, &relative)?;
            let generated = template(stack, &relative, pin)?;
            let contents = match &existed {
                Some(previous) if relative == "mise.toml" => {
                    merge_mise(std::str::from_utf8(&previous.contents)?, &generated)?
                }
                Some(_) if !force => {
                    return Err(format!(
                        "{} already exists; use --force to replace it",
                        path.display()
                    )
                    .into());
                }
                _ => generated,
            };
            Ok(Change {
                path,
                previous: existed,
                contents: Some(contents),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    apply(planned)
}

fn apply(planned: Vec<Change>) -> Result<Vec<PathBuf>> {
    let staged = planned
        .iter()
        .map(|change| {
            change
                .contents
                .as_ref()
                .map(|contents| stage(&change.path, contents.as_bytes()))
                .transpose()
        })
        .collect::<io::Result<Vec<_>>>()?;
    let mut committed = Vec::new();
    for (change, file) in planned.iter().zip(staged) {
        match commit(change, file) {
            Ok(()) => committed.push(change),
            Err(error) => {
                let restores = committed
                    .into_iter()
                    .rev()
                    .filter_map(|written| {
                        restore(written)
                            .err()
                            .map(|error| format!("{}: {error}", written.path.display()))
                    })
                    .collect::<Vec<_>>();
                let mut message = format!("could not write {}: {error}", change.path.display());
                if !restores.is_empty() {
                    message.push_str(&format!("; rollback failed for {}", restores.join(", ")));
                }
                return Err(message.into());
            }
        }
    }
    Ok(planned.into_iter().map(|change| change.path).collect())
}

struct Change {
    path: PathBuf,
    previous: Option<Snapshot>,
    contents: Option<String>,
}

struct Snapshot {
    contents: Vec<u8>,
    permissions: fs::Permissions,
}

fn read_existing(root: &Path, relative: &str) -> io::Result<Option<Snapshot>> {
    let destination = root.join(relative);
    for parent in destination
        .ancestors()
        .skip(1)
        .take_while(|path| *path != root)
    {
        match parent.symlink_metadata() {
            Ok(metadata) if !metadata.is_dir() => {
                return Err(io::Error::other(format!(
                    "{} must be a real directory",
                    parent.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    match destination.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => Ok(Some(Snapshot {
            contents: fs::read(destination)?,
            permissions: metadata.permissions(),
        })),
        Ok(_) => Err(io::Error::other(format!(
            "{} must be a regular file",
            destination.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn stage(destination: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("missing destination directory"))?;
    fs::create_dir_all(parent)?;
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

fn commit(change: &Change, file: Option<NamedTempFile>) -> io::Result<()> {
    match &change.previous {
        Some(previous) => {
            let metadata = change.path.symlink_metadata()?;
            if !metadata.is_file() || fs::read(&change.path)? != previous.contents {
                return Err(io::Error::other(
                    "destination changed while preparing files",
                ));
            }
            match file {
                Some(file) => {
                    file.as_file().set_permissions(metadata.permissions())?;
                    file.persist(&change.path).map_err(|error| error.error)?;
                }
                None => fs::remove_file(&change.path)?,
            }
        }
        None => {
            if let Some(file) = file {
                file.persist_noclobber(&change.path)
                    .map_err(|error| error.error)?;
            }
        }
    }
    Ok(())
}

fn restore(change: &Change) -> io::Result<()> {
    let unchanged = match &change.contents {
        Some(contents) => {
            change.path.symlink_metadata()?.is_file()
                && fs::read(&change.path)? == contents.as_bytes()
        }
        None => match change.path.symlink_metadata() {
            Ok(_) => false,
            Err(error) if error.kind() == io::ErrorKind::NotFound => true,
            Err(error) => return Err(error),
        },
    };
    if !unchanged {
        return Err(io::Error::other("destination changed after it was written"));
    }
    if let Some(previous) = &change.previous {
        let file = stage(&change.path, &previous.contents)?;
        file.as_file()
            .set_permissions(previous.permissions.clone())?;
        match change.contents {
            Some(_) => file.persist(&change.path),
            None => file.persist_noclobber(&change.path),
        }
        .map_err(|error| error.error)?;
    } else if change.contents.is_some() {
        fs::remove_file(&change.path)?;
    }
    Ok(())
}

fn merge_mise(original: &str, generated: &str) -> Result<String> {
    let mut current = original.parse::<DocumentMut>()?;
    let template = generated.parse::<DocumentMut>()?;
    for key in ["tools", "tasks", "settings"] {
        let source = template
            .get(key)
            .and_then(Item::as_table_like)
            .ok_or_else(|| format!("missing template {key} table"))?;
        let target = current.entry(key).or_insert(Item::Table(Table::new()));
        let target = target
            .as_table_like_mut()
            .ok_or_else(|| format!("{key} in mise.toml must be a table"))?;
        for (name, value) in source.iter() {
            if !target.contains_key(name) {
                target.insert(name, value.clone());
            } else if key == "settings"
                && name == "task"
                && let (Some(task), Some(defaults)) = (
                    target.get_mut(name).and_then(Item::as_table_like_mut),
                    value.as_table_like(),
                )
            {
                for (setting, default) in defaults.iter() {
                    if !task.contains_key(setting) {
                        task.insert(setting, default.clone());
                    }
                }
            }
        }
    }
    Ok(current.to_string())
}
