use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use toml_edit::{Document, Item, TableLike, Value as TomlValue};

const SIZE_LIMIT: u64 = 16 * 1024 * 1024;

pub(super) fn preview(root: &Path, targets: &BTreeMap<String, String>) -> Result<Value, String> {
    Ok(inspect(root, targets)?.report)
}

pub(super) fn apply(
    root: &Path,
    targets: &BTreeMap<String, String>,
    expected: &Value,
) -> Result<(), String> {
    let edit = inspect(root, targets)?;
    if &edit.report != expected {
        return Err("The reviewed Mise plan is stale".into());
    }
    if edit.report["blocked"]
        .as_array()
        .is_some_and(|items| !items.is_empty())
    {
        return Err("The reviewed Mise plan contains blocked edits".into());
    }
    let Some((contents, permissions)) = edit.replacement else {
        return Ok(());
    };

    let write_error = |error: io::Error| format!("Cannot replace mise.toml: {error}");
    let mut staged = tempfile::NamedTempFile::new_in(root).map_err(write_error)?;
    staged.write_all(contents.as_bytes()).map_err(write_error)?;
    staged
        .as_file()
        .set_permissions(permissions)
        .map_err(write_error)?;
    staged.as_file().sync_all().map_err(write_error)?;

    if preview(root, targets)? != *expected {
        return Err("Mise files changed while staging the reviewed plan".into());
    }
    staged
        .persist(root.join("mise.toml"))
        .map_err(|error| write_error(error.error))?;
    Ok(())
}

struct Edit {
    report: Value,
    replacement: Option<(String, Permissions)>,
}

fn inspect(root: &Path, targets: &BTreeMap<String, String>) -> Result<Edit, String> {
    let mut report = json!({
        "changes": [],
        "blocked": [],
        "before_sha256": null,
        "after_sha256": null,
        "lock_sha256": null,
        "next_argv": [],
    });
    if targets.is_empty() {
        return Ok(Edit {
            report,
            replacement: None,
        });
    }
    if !fs::symlink_metadata(root).is_ok_and(|metadata| metadata.is_dir()) {
        return Err("Expected a regular repository directory for Mise edits".into());
    }

    let (source, permissions) =
        read(root, "mise.toml")?.ok_or("Expected mise.toml for the requested tool versions")?;
    let manifest = parse(&source, "mise.toml")?;
    let lock = read(root, "mise.lock")?;
    let locked = lock
        .as_ref()
        .map(|(source, _)| parse(source, "mise.lock"))
        .transpose()?;

    let mut changes = Vec::new();
    let mut blocked = Vec::new();
    let mut replacements = Vec::new();
    let mut refresh = Vec::new();
    for (tool, to) in targets {
        match declaration(&source, &manifest, tool, to) {
            Ok(pin) => {
                if pin.version != to {
                    changes.push(
                        json!({"tool": tool, "from": pin.version, "to": to, "path": pin.path}),
                    );
                    replacements.push((pin.span, to));
                }
                if pin.path == "tools" && !has_locked_version(locked.as_ref(), tool, to) {
                    refresh.push(tool.as_str());
                }
            }
            Err(reason) => blocked.push(format!("{tool}: {reason}")),
        }
    }

    let sha256 = |text: &str| format!("{:x}", Sha256::digest(text.as_bytes()));
    report["before_sha256"] = json!(sha256(&source));
    report["lock_sha256"] = json!(lock.as_ref().map(|(source, _)| sha256(source)));
    report["changes"] = json!(changes);
    report["blocked"] = json!(blocked);
    if !refresh.is_empty() {
        let argv = ["mise", "lock"]
            .into_iter()
            .chain(refresh)
            .collect::<Vec<_>>();
        report["next_argv"] = json!(argv);
    }
    if replacements.is_empty() {
        report["after_sha256"] = report["before_sha256"].clone();
        return Ok(Edit {
            report,
            replacement: None,
        });
    }

    let mut destination = source;
    replacements.sort_unstable_by_key(|(span, _)| std::cmp::Reverse(span.start));
    for (span, version) in replacements {
        destination.replace_range(span, version);
    }
    report["after_sha256"] = json!(sha256(&destination));
    Ok(Edit {
        report,
        replacement: Some((destination, permissions)),
    })
}

struct Pin<'a> {
    version: &'a str,
    path: &'static str,
    span: Range<usize>,
}

fn declaration<'a>(
    source: &str,
    manifest: &'a Document<&str>,
    tool: &str,
    target: &str,
) -> Result<Pin<'a>, &'static str> {
    if !tool
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        || !tool
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-.:/@".contains(&byte))
    {
        return Err("unsupported Mise tool name");
    }
    let godot = matches!(tool, "godot" | "github:godotengine/godot");
    if !exact_version(target, godot) {
        return Err("target version must be an exact version");
    }
    let tools = table(manifest.get("tools"))?;
    let entry = tools.and_then(|tools| tools.get(tool));
    if tool == "godot"
        && entry.is_some()
        && table(manifest.get("env"))?.is_some_and(|env| env.contains_key("GODOT_VERSION"))
    {
        return Err("ambiguous Godot tool and environment declarations");
    }
    let (entry, path) = match entry {
        Some(entry) => (entry, "tools"),
        None if tool == "godot" => {
            let entry = table(manifest.get("env"))?
                .and_then(|env| env.get("GODOT_VERSION"))
                .ok_or("no existing Mise version declaration")?;
            (entry, "env.GODOT_VERSION")
        }
        None => return Err("no existing Mise version declaration"),
    };
    let options = entry.as_table_like();
    let value = options
        .and_then(|options| options.get("version"))
        .unwrap_or(entry)
        .as_value()
        .and_then(TomlValue::as_str)
        .filter(|value| exact_version(value, godot))
        .ok_or("existing version must be an exact string")?;
    if path == "env.GODOT_VERSION" && options.is_some() {
        return Err("existing environment version must be a string");
    }

    if path == "env.GODOT_VERSION"
        && value != target
        && table(manifest.get("env"))?.is_some_and(|env| {
            [
                "GODOT_EXPECTED_VERSION",
                "GODOT_BINARY_CHECKSUM",
                "GODOT_TEMPLATES_CHECKSUM",
            ]
            .iter()
            .any(|key| env.contains_key(key))
        })
    {
        return Err("review GODOT_VERSION with its expected version and download checksums");
    }

    if value != target
        && options.is_some_and(|options| {
            options.iter().any(|(key, _)| {
                let key = key.to_ascii_lowercase();
                ["checksum", "sha256", "sha512", "digest"]
                    .iter()
                    .any(|marker| key.contains(marker))
            })
        })
    {
        return Err("an attached tool checksum needs manual review");
    }

    if value != target
        && options.is_some_and(|options| {
            options.iter().any(|(key, option)| {
                key != "version"
                    && option
                        .span()
                        .and_then(|span| source.get(span))
                        .is_some_and(|raw| raw.contains(value))
            })
        })
    {
        return Err("a tool option contains the current version and needs manual review");
    }

    let span = options
        .and_then(|options| options.get("version"))
        .unwrap_or(entry)
        .span()
        .ok_or("missing version source location")?;
    let token = source
        .get(span.clone())
        .ok_or("invalid version source location")?;
    let quotes = token.as_bytes();
    if !matches!(quotes.first(), Some(b'"' | b'\''))
        || quotes.last() != quotes.first()
        || token.get(1..token.len().saturating_sub(1)) != Some(value)
    {
        return Err("existing version must use a simple quoted string");
    }
    Ok(Pin {
        version: value,
        path,
        span: span.start + 1..span.end - 1,
    })
}

fn exact_version(version: &str, godot: bool) -> bool {
    let version = version.strip_prefix('v').unwrap_or(version);
    semver::Version::parse(version).is_ok()
        || (godot
            && version.strip_suffix("-stable").is_some_and(|release| {
                let numeric =
                    |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
                release
                    .split_once('.')
                    .is_some_and(|(major, minor)| numeric(major) && numeric(minor))
            }))
}

fn table(item: Option<&Item>) -> Result<Option<&dyn TableLike>, &'static str> {
    item.map(|item| item.as_table_like().ok_or("expected a Mise table"))
        .transpose()
}

fn has_locked_version(lock: Option<&Document<&str>>, tool: &str, target: &str) -> bool {
    let entries = lock
        .and_then(|lock| lock.get("tools"))
        .and_then(Item::as_table_like)
        .and_then(|tools| tools.get(tool));
    let matches = |entry: &dyn TableLike| {
        entry.get("version").and_then(Item::as_str) == Some(target)
            && entry.get("specifiers").is_none_or(|specifiers| {
                specifiers.as_array().is_some_and(|values| {
                    values
                        .iter()
                        .any(|specifier| specifier.as_str() == Some(target))
                })
            })
    };
    entries.is_some_and(|entries| {
        if let Some(entries) = entries.as_array_of_tables() {
            entries.len() == 1 && entries.iter().all(|entry| matches(entry))
        } else {
            entries.as_table_like().is_some_and(matches)
        }
    })
}

fn parse<'a>(source: &'a str, name: &str) -> Result<Document<&'a str>, String> {
    Document::parse(source).map_err(|_| format!("Cannot parse {name} as TOML"))
}

fn read(root: &Path, name: &str) -> Result<Option<(String, Permissions)>, String> {
    let path = root.join(name);
    let read_error = |error: io::Error| format!("Cannot read {name}: {error}");
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(read_error(error)),
        Ok(metadata) if !metadata.is_file() => {
            return Err(format!("Expected a regular {name} file"));
        }
        Ok(_) => {}
    }

    let file = crate::regular_file::open(&path, SIZE_LIMIT).map_err(read_error)?;
    let permissions = file.metadata().map_err(read_error)?.permissions();
    let mut source = String::new();
    file.take(SIZE_LIMIT + 1)
        .read_to_string(&mut source)
        .map_err(read_error)?;
    if source.len() as u64 > SIZE_LIMIT {
        return Err(format!("Expected {name} no larger than {SIZE_LIMIT} bytes"));
    }
    Ok(Some((source, permissions)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, version)| (name.to_string(), version.to_string()))
            .collect()
    }

    #[test]
    fn changes_only_version_tokens_and_preserves_the_lockfile() {
        let root = tempfile::tempdir().unwrap();
        let source = "# project\r\n[tools]\r\nnode  =   '22.0.0' # keep\r\n\"aqua:koalaman/shellcheck\" = { version = \"1.2.3\", bin = \"tool\" }\r\n[tools.bun]\r\nversion = \"1.2.3\"\r\n";
        let expected = source.replace("22.0.0", "22.1.0").replace("1.2.3", "1.4.0");
        let lock = "[[tools.node]]\nversion = '22.0.0'\nspecifiers = ['22.0.0']\n";
        let manifest_path = root.path().join("mise.toml");
        fs::write(&manifest_path, source).unwrap();
        fs::write(root.path().join("mise.lock"), lock).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&manifest_path, Permissions::from_mode(0o640)).unwrap();
        }
        let requested = targets(&[
            ("node", "22.1.0"),
            ("aqua:koalaman/shellcheck", "1.4.0"),
            ("bun", "1.4.0"),
        ]);
        let plan = preview(root.path(), &requested).unwrap();
        assert_eq!(plan["changes"].as_array().unwrap().len(), 3);
        assert_eq!(
            plan["next_argv"],
            json!(["mise", "lock", "aqua:koalaman/shellcheck", "bun", "node"])
        );
        assert_eq!(fs::read_to_string(&manifest_path).unwrap(), source);
        apply(root.path(), &requested, &plan).unwrap();
        assert_eq!(fs::read_to_string(&manifest_path).unwrap(), expected);
        assert_eq!(
            fs::read_to_string(root.path().join("mise.lock")).unwrap(),
            lock
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&manifest_path).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
        assert!(apply(root.path(), &requested, &plan).is_err());
    }

    #[test]
    fn refuses_dynamic_and_coupled_declarations() {
        let root = tempfile::tempdir().unwrap();
        let source = "[tools]\nnode = ['22.0.0']\nbun = 'latest'\n'github:godotengine/godot' = { version = '4.7.2-stable', asset_pattern = 'Godot_v4.7.2-stable_linux.zip' }\n";
        fs::write(root.path().join("mise.toml"), source).unwrap();
        let requested = targets(&[
            ("node", "22.1.0"),
            ("bun", "1.4.0"),
            ("github:godotengine/godot", "4.7.3-stable"),
        ]);
        let plan = preview(root.path(), &requested).unwrap();
        assert_eq!(plan["blocked"].as_array().unwrap().len(), 3);
        assert!(apply(root.path(), &requested, &plan).is_err());
        assert_eq!(
            fs::read_to_string(root.path().join("mise.toml")).unwrap(),
            source
        );
    }

    #[test]
    fn supports_the_godot_environment_pin_without_a_lock_entry() {
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join("mise.toml");
        fs::write(&manifest, "[env]\nGODOT_VERSION = '4.7.1-stable'\n").unwrap();
        let requested = targets(&[("godot", "4.7.2-stable")]);
        let plan = preview(root.path(), &requested).unwrap();
        assert_eq!(plan["next_argv"], json!([]));
        assert_eq!(plan["changes"][0]["path"], "env.GODOT_VERSION");
        apply(root.path(), &requested, &plan).unwrap();
        assert_eq!(
            fs::read_to_string(manifest).unwrap(),
            "[env]\nGODOT_VERSION = '4.7.2-stable'\n"
        );
    }

    #[test]
    fn blocks_godot_environment_edits_with_coupled_download_inputs() {
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join("mise.toml");
        for key in [
            "GODOT_EXPECTED_VERSION",
            "GODOT_BINARY_CHECKSUM",
            "GODOT_TEMPLATES_CHECKSUM",
        ] {
            let source = format!("[env]\nGODOT_VERSION = '4.7.2'\n{key} = 'fixture'\n");
            fs::write(&manifest, &source).unwrap();

            let unchanged = targets(&[("godot", "4.7.2")]);
            let unchanged = preview(root.path(), &unchanged).unwrap();
            assert_eq!(unchanged["blocked"], json!([]));
            assert_eq!(unchanged["changes"], json!([]));

            let requested = targets(&[("godot", "4.7.3")]);
            let reviewed = preview(root.path(), &requested).unwrap();
            assert_eq!(reviewed["changes"], json!([]));
            let reason = reviewed["blocked"][0].as_str().unwrap();
            assert!(reason.contains("GODOT_VERSION"));
            assert!(apply(root.path(), &requested, &reviewed).is_err());
            assert_eq!(fs::read_to_string(&manifest).unwrap(), source);
        }
    }

    #[test]
    fn plans_godot_tool_and_environment_pins_separately() {
        let root = tempfile::tempdir().unwrap();
        let source = "[tools]\n'github:godotengine/godot' = '4.7-stable'\n[env]\nGODOT_VERSION = '4.7-stable'\n";
        fs::write(root.path().join("mise.toml"), source).unwrap();
        let requested = targets(&[
            ("godot", "4.7.2-stable"),
            ("github:godotengine/godot", "4.7.2-stable"),
        ]);
        let plan = preview(root.path(), &requested).unwrap();
        assert_eq!(plan["changes"].as_array().unwrap().len(), 2);
        assert_eq!(
            plan["next_argv"],
            json!(["mise", "lock", "github:godotengine/godot"])
        );
        apply(root.path(), &requested, &plan).unwrap();
        assert_eq!(
            fs::read_to_string(root.path().join("mise.toml")).unwrap(),
            source.replace("4.7-stable", "4.7.2-stable")
        );
    }

    #[test]
    fn flags_ambiguous_locks_and_blocks_attached_checksums() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("mise.toml"),
            "[tools]\nnode = '22.0.0'\nbun = { version = '1.3.0', checksum = 'sha256:abc' }\n",
        )
        .unwrap();
        fs::write(
            root.path().join("mise.lock"),
            "[[tools.node]]\nversion = '22.0.0'\n[[tools.node]]\nversion = '22.1.0'\n",
        )
        .unwrap();
        let requested = targets(&[("node", "22.1.0"), ("bun", "1.4.0")]);
        let plan = preview(root.path(), &requested).unwrap();
        assert_eq!(plan["next_argv"], json!(["mise", "lock", "node"]));
        assert_eq!(plan["blocked"].as_array().unwrap().len(), 1);
        assert!(plan["blocked"][0].as_str().unwrap().contains("checksum"));
        assert!(apply(root.path(), &requested, &plan).is_err());
    }

    #[test]
    fn rejects_lock_drift_between_plan_and_apply() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("mise.toml"), "[tools]\nnode = '22.0.0'\n").unwrap();
        let requested = targets(&[("node", "22.1.0")]);
        let plan = preview(root.path(), &requested).unwrap();
        let lock = "[[tools.node]]\nversion = '22.1.0'\nspecifiers = ['22.1.0']\n";
        fs::write(root.path().join("mise.lock"), lock).unwrap();
        assert!(apply(root.path(), &requested, &plan).is_err());
        let refreshed = preview(root.path(), &requested).unwrap();
        assert_eq!(refreshed["next_argv"], json!([]));
        apply(root.path(), &requested, &refreshed).unwrap();
        let converged = preview(root.path(), &requested).unwrap();
        assert_eq!(converged["changes"], json!([]));
        assert_eq!(converged["before_sha256"], converged["after_sha256"]);
        assert_eq!(converged["next_argv"], json!([]));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_linked_manifests_and_lockfiles() {
        let root = tempfile::tempdir().unwrap();
        let source = "[tools]\nnode = '22.0.0'\n";
        let manifest = root.path().join("mise.toml");
        let outside = root.path().join("outside");
        fs::write(&outside, source).unwrap();
        let requested = targets(&[("node", "22.1.0")]);
        std::os::unix::fs::symlink(&outside, &manifest).unwrap();
        assert!(preview(root.path(), &requested).is_err());
        fs::remove_file(&manifest).unwrap();
        fs::write(&manifest, source).unwrap();

        let plan = preview(root.path(), &requested).unwrap();
        std::os::unix::fs::symlink(&outside, root.path().join("mise.lock")).unwrap();
        assert!(apply(root.path(), &requested, &plan).is_err());
        assert_eq!(fs::read_to_string(&manifest).unwrap(), source);
        assert_eq!(fs::read_to_string(&outside).unwrap(), source);
    }
}
