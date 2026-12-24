#![forbid(unsafe_code)]

mod recipe;
pub mod regular_file;
mod release;
pub mod workflow;

use akros_config::{Config, Delivery, Pin, Stack};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use toml_edit::{DocumentMut, Item, Table};

pub use recipe::{declared_ci_template, initialize_recipes, parse_recipe_spec, recipe_template};
pub use release::{resolve, resolve_with};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const DELIVERY_TOOL: &str = r#""github:nicodes/komizo" = { version = "v0.8.0", os = ["linux", "macos"], matching = "komizo_", bin = "komizo" }"#;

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

pub fn template(stack: Stack, delivery: Option<Delivery>, path: &str, pin: &Pin) -> Result<String> {
    if delivery.is_some() && !stack.supports_delivery() {
        return Err("Komizo delivery requires godot-game or react-native".into());
    }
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
        (Stack::GodotGame | Stack::ReactNative, ".github/workflows/deploy.yml")
            if delivery.is_some() =>
        {
            include_str!("../../../templates/delivery/deploy.yml")
        }
        (Stack::GodotGame | Stack::ReactNative, ".github/workflows/ops.yml")
            if delivery.is_some() =>
        {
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
    if path == "mise.toml" && delivery.is_some() {
        rendered = rendered.replacen("[tools]\n", &format!("[tools]\n{DELIVERY_TOOL}\n"), 1);
    }
    if path == "akros.toml" {
        if delivery.is_some() {
            rendered = rendered.replace("\n[merge]", "delivery = \"komizo\"\n\n[merge]");
        }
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
        .replace("@AKROS_TAG@", pin.tag().as_str()))
}

pub fn managed_template(
    stack: Stack,
    delivery: Option<Delivery>,
    path: &str,
    pin: &Pin,
) -> Result<String> {
    let source = template(stack, delivery, path, pin)?;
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

pub fn initialize(
    root: &Path,
    stack: Stack,
    delivery: Option<Delivery>,
    pin: &Pin,
    force: bool,
) -> Result<Vec<PathBuf>> {
    if force
        && delivery.is_none()
        && let Some(existing) = read_existing(root, "akros.toml")?
        && Config::parse(std::str::from_utf8(&existing.contents)?)?
            .delivery
            .is_some()
    {
        return Err("Use --with-komizo to preserve existing delivery setup".into());
    }
    let workflows = stack
        .required_workflows(delivery)
        .iter()
        .map(|name| format!(".github/workflows/{name}"));
    let planned = TEMPLATES
        .iter()
        .filter_map(|(path, _)| {
            (!path.starts_with(".github/workflows/")).then_some((*path).to_owned())
        })
        .chain(workflows)
        .map(|relative| {
            let generated = managed_template(stack, delivery, &relative, pin)?;
            plan_change(root, &relative, generated, force)
        })
        .collect::<Result<Vec<_>>>()?;
    apply(planned)
}

fn plan_change(root: &Path, relative: &str, generated: String, force: bool) -> Result<Change> {
    let path = root.join(relative);
    let previous = read_existing(root, relative)?;
    let contents = match &previous {
        Some(snapshot) if relative == "mise.toml" => {
            merge_mise(std::str::from_utf8(&snapshot.contents)?, &generated)?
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
        previous,
        contents,
    })
}

fn apply(planned: Vec<Change>) -> Result<Vec<PathBuf>> {
    let staged = planned
        .iter()
        .map(|change| stage(&change.path, change.contents.as_bytes()))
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
    contents: String,
}

struct Snapshot {
    contents: Vec<u8>,
    permissions: fs::Permissions,
}

fn read_existing(root: &Path, relative: &str) -> io::Result<Option<Snapshot>> {
    read_existing_bounded(root, relative, u64::MAX)
}

fn read_existing_bounded(root: &Path, relative: &str, limit: u64) -> io::Result<Option<Snapshot>> {
    let destination = root.join(relative);
    let mut directory = root.to_owned();
    for component in Path::new(relative)
        .parent()
        .into_iter()
        .flat_map(Path::components)
    {
        directory.push(component);
        match directory.symlink_metadata() {
            Ok(metadata) if !metadata.is_dir() || regular_file::is_reparse_point(&metadata) => {
                return Err(io::Error::other(format!(
                    "{} must be a real directory",
                    directory.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    match read_snapshot(&destination, limit) {
        Ok(snapshot) => Ok(Some(snapshot)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_snapshot(path: &Path, limit: u64) -> io::Result<Snapshot> {
    let file = regular_file::open(path, limit).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("Cannot read {} as a regular file: {error}", path.display()),
        )
    })?;
    let permissions = file.metadata()?.permissions();
    let mut contents = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut contents)?;
    if contents.len() as u64 > limit {
        return Err(io::Error::other(format!(
            "{} exceeds {limit} bytes",
            path.display()
        )));
    }
    Ok(Snapshot {
        contents,
        permissions,
    })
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

fn commit(change: &Change, file: NamedTempFile) -> io::Result<()> {
    match &change.previous {
        Some(previous) => {
            let current = read_snapshot(&change.path, previous.contents.len() as u64)?;
            if current.contents != previous.contents {
                return Err(io::Error::other(
                    "destination changed while preparing files",
                ));
            }
            file.as_file()
                .set_permissions(previous.permissions.clone())?;
            file.persist(&change.path).map_err(|error| error.error)?;
        }
        None => {
            file.persist_noclobber(&change.path)
                .map_err(|error| error.error)?;
        }
    }
    Ok(())
}

fn restore(change: &Change) -> io::Result<()> {
    let current = read_snapshot(&change.path, change.contents.len() as u64)?;
    if current.contents != change.contents.as_bytes() {
        return Err(io::Error::other("destination changed after it was written"));
    }
    if let Some(previous) = &change.previous {
        let file = stage(&change.path, &previous.contents)?;
        file.as_file()
            .set_permissions(previous.permissions.clone())?;
        file.persist(&change.path).map_err(|error| error.error)?;
    } else {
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
