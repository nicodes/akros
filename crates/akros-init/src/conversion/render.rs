use super::{DEPENDABOT, Pin, Result, Stack, read_yaml, relative, strings};
use serde_json::{Value as Json, json};
use std::path::Path;
use std::process::Command;
use toml::{Table, Value};
use toml_edit::{Array, DocumentMut, Item, value};

pub(super) fn render_config(plan: &Json, stack: Stack) -> Result<String> {
    let mut config: DocumentMut =
        format!("version = 1\nstack = \"{}\"\n", stack.as_str()).parse()?;
    config["merge"] = Item::Table(toml_edit::Table::new());
    let merge = &plan["merge"];
    config["merge"]["mode"] = value(merge["mode"].as_str().ok_or("Missing merge mode")?);
    config["merge"]["max_group_size"] = value(
        merge["max_group_size"]
            .as_i64()
            .ok_or("Missing group size")?,
    );
    config["merge"]["validate_stale"] = value(false);
    for key in ["required_checks", "sensitive", "managed"] {
        let values = json_strings(&merge[key])?;
        let values: Array = values
            .into_iter()
            .filter(|value| match key {
                "required_checks" => {
                    *value != "Build and test" && !value.starts_with("Build and test (")
                }
                "managed" => !legacy_glob(value),
                _ => true,
            })
            .collect();
        config["merge"][key] = value(values);
    }
    let config = config.to_string();
    akros_config::Config::parse(&config)?;
    Ok(config)
}

pub(super) fn render_dependabot(
    root: &Path,
    pin: &Pin,
    stack: Stack,
    plan: &Json,
) -> Result<String> {
    let mut dependabot = read_yaml(root, DEPENDABOT)?;
    let updates = dependabot["updates"]
        .as_array_mut()
        .ok_or("Missing Dependabot updates")?;
    for update in updates.iter_mut() {
        if let Some(ignored) = update.get_mut("ignore").and_then(Json::as_array_mut) {
            ignored.retain(|entry| !entry["dependency-name"].as_str().is_some_and(legacy_glob));
        }
        if let Some(groups) = update.get_mut("groups").and_then(Json::as_object_mut) {
            groups.retain(|_, settings| {
                for field in ["patterns", "exclude-patterns"] {
                    if let Some(patterns) = settings.get_mut(field).and_then(Json::as_array_mut) {
                        patterns.retain(|pattern| !pattern.as_str().is_some_and(legacy_glob));
                    }
                }
                settings["patterns"]
                    .as_array()
                    .is_none_or(|patterns| !patterns.is_empty())
            });
        }
    }
    let replacement = crate::template(Stack::RustCli, DEPENDABOT, pin)?;
    let replacement: Json = serde_saphyr::from_str(&replacement)?;
    let mut action_updates = updates
        .iter_mut()
        .filter(|entry| entry["package-ecosystem"] == "github-actions");
    let current = action_updates
        .next()
        .ok_or("Declare one GitHub Actions Dependabot entry before converting")?;
    if action_updates.next().is_some() {
        return Err("Expected one existing GitHub Actions Dependabot entry".into());
    }
    for field in ["directories", "schedule", "cooldown"] {
        current[field] = replacement["updates"][0][field].clone();
    }
    current
        .as_object_mut()
        .ok_or("Expected a Dependabot update object")?
        .remove("directory");
    if current["groups"].is_null() {
        current["groups"] = json!({});
    }
    let groups = current["groups"]
        .as_object_mut()
        .ok_or("Expected named Dependabot groups")?;
    for settings in groups.values_mut() {
        if let Some(patterns) = settings
            .get_mut("exclude-patterns")
            .and_then(Json::as_array_mut)
        {
            patterns.push(json!("nicodes/akros*"));
        } else {
            settings["exclude-patterns"] = json!(["nicodes/akros*"]);
        }
    }
    groups.insert(
        "akros".to_owned(),
        replacement["updates"][0]["groups"]["akros"].clone(),
    );
    let cargo_defaults = &replacement["updates"][1];
    if stack == Stack::RustCli
        && !updates
            .iter()
            .any(|entry| entry["package-ecosystem"] == "cargo")
    {
        updates.push(cargo_defaults.clone());
    }
    let managed = json_strings(&plan["merge"]["managed"])?;
    let sensitive = json_strings(&plan["merge"]["sensitive"])?;
    for update in updates
        .iter_mut()
        .filter(|entry| entry["package-ecosystem"] == "cargo")
    {
        if update["groups"].is_null() {
            update["groups"] = json!({});
        }
        let groups = update["groups"]
            .as_object_mut()
            .ok_or("Expected named Cargo groups")?;
        for name in ["routine-updates", "security-fixes"] {
            let defaults = &cargo_defaults["groups"][name];
            let group = groups.entry(name).or_insert_with(|| defaults.clone());
            if group["exclude-patterns"].is_null() {
                group["exclude-patterns"] = json!([]);
            }
            let excludes = group["exclude-patterns"]
                .as_array_mut()
                .ok_or("Expected group exclusions")?;
            for pattern in defaults["exclude-patterns"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Json::as_str)
                .chain(managed.iter().copied())
                .chain(sensitive.iter().copied())
                .filter(|pattern| !legacy_glob(pattern))
            {
                let pattern = json!(pattern);
                if !excludes.contains(&pattern) {
                    excludes.push(pattern);
                }
            }
        }
    }
    if stack == Stack::RustCli {
        repair_cargo_directories(root, updates)?;
    }
    Ok(serde_saphyr::to_string(&dependabot)?)
}

fn repair_cargo_directories(root: &Path, updates: &mut [Json]) -> Result<()> {
    let locks = Command::new("git")
        .current_dir(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            "Cargo.lock",
            ":(glob)**/Cargo.lock",
        ])
        .output()?;
    if !locks.status.success() {
        return Err("Cannot inventory the repository's Cargo roots".into());
    }
    let locks = String::from_utf8(locks.stdout)?;
    let directories: std::collections::BTreeSet<_> = locks
        .split('\0')
        .filter_map(|path| path.strip_suffix("/Cargo.lock"))
        .filter(|directory| root.join(directory).join("Cargo.toml").is_file())
        .collect();
    for update in updates
        .iter_mut()
        .filter(|update| update["package-ecosystem"] == "cargo")
    {
        if let Some(directory) = update.get_mut("directory") {
            repair_cargo_directory(root, directory, &directories);
        }
        if let Some(entries) = update.get_mut("directories").and_then(Json::as_array_mut) {
            for entry in entries {
                repair_cargo_directory(root, entry, &directories);
            }
        }
    }
    Ok(())
}

fn repair_cargo_directory(
    root: &Path,
    entry: &mut Json,
    directories: &std::collections::BTreeSet<&str>,
) {
    let Some(relative) = entry.as_str().and_then(|path| path.strip_prefix('/')) else {
        return;
    };
    if relative.contains(['*', '?', '[', '{'])
        || !super::relative(relative)
        || root.join(relative).join("Cargo.toml").is_file()
    {
        return;
    }
    let mut candidates = directories
        .iter()
        .filter(|directory| Path::new(directory).ends_with(relative));
    if let Some(candidate) = candidates.next().filter(|_| candidates.next().is_none()) {
        *entry = json!(format!("/{candidate}"));
    }
}

fn legacy_glob(value: &str) -> bool {
    ["nicodes/tools", "nicodes/cookbook"].iter().any(|prefix| {
        value
            .strip_prefix(prefix)
            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/'))
    })
}

pub(super) fn insert(table: &mut Item, key: &str, item: Item) -> Result<()> {
    if table.get(key).is_some() {
        return Err(format!(
            "Mise already declares {key}; preserve the repository-owned configuration"
        )
        .into());
    }
    table[key] = item;
    Ok(())
}

pub(super) fn set_task(
    tasks: &mut Item,
    name: &str,
    description: &str,
    commands: Vec<String>,
) -> Result<()> {
    let mut task = toml_edit::Table::new();
    task["description"] = value(description);
    task["run"] = value(commands.into_iter().collect::<Array>());
    insert(tasks, name, Item::Table(task))
}

pub(super) fn section<'a>(table: &'a Table, key: &str) -> Result<&'a Table> {
    table
        .get(key)
        .and_then(Value::as_table)
        .ok_or_else(|| format!("Expected a {key} table").into())
}

pub(super) fn supported(table: &Table, keys: &[&str], location: &str) -> Result<()> {
    if let Some(key) = table.keys().find(|key| !keys.contains(&key.as_str())) {
        return Err(format!("Unsupported {location} setting {key}").into());
    }
    Ok(())
}

pub(super) fn timeout(table: &Table, key: &str, default: i64) -> Result<i64> {
    match table.get(key) {
        Some(value) => value
            .as_integer()
            .filter(|value| (1..=180).contains(value))
            .ok_or_else(|| format!("{key} must be between 1 and 180 minutes").into()),
        None => Ok(default),
    }
}

pub(super) fn token(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

pub(super) fn paths(table: &Table, key: &str) -> Result<String> {
    let values = strings(table, key)?;
    if values.is_empty()
        || values
            .iter()
            .any(|value| !relative(value) || value.starts_with('-'))
    {
        return Err(format!("Expected relative source or output paths for {key}").into());
    }
    Ok(values.into_iter().map(shell).collect::<Vec<_>>().join(" "))
}

pub(super) fn shell(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

pub(super) fn json_strings(values: &Json) -> Result<Vec<&str>> {
    values
        .as_array()
        .ok_or("Expected a command list")?
        .iter()
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| "Expected a literal command argument".into())
        })
        .collect()
}
