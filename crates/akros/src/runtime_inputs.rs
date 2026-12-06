use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn run(manifest: &OsStr) -> Result<()> {
    let manifest = manifest
        .to_str()
        .ok_or("Expected a UTF-8 runtime input manifest path")?;
    let count = prepare(&env::current_dir()?, manifest)?;
    println!("Prepared {count} runtime inputs");
    Ok(())
}

fn prepare(root: &Path, manifest: &str) -> Result<usize> {
    let root = root.canonicalize()?;
    let manifest = akros_config::read_toml(&root, manifest)?;
    let declarations = manifest
        .as_table()
        .filter(|table| table.len() == 1)
        .and_then(|table| table.get("sources"))
        .and_then(|sources| sources.as_array())
        .filter(|sources| sources.len() <= 128)
        .ok_or("Declare only an array of up to 128 runtime sources")?;
    let mut targets = BTreeSet::new();
    let mut writes = Vec::new();
    for record in declarations {
        let record = record.as_table().ok_or("Expected a runtime source table")?;
        if record
            .keys()
            .any(|key| !matches!(key.as_str(), "source" | "target" | "symlink"))
        {
            return Err(
                "Runtime source tables only declare a source, target, and optional symlink".into(),
            );
        }
        let source = record
            .get("source")
            .and_then(|path| path.as_str())
            .ok_or("Missing runtime source path")?;
        let target = record
            .get("target")
            .and_then(|path| path.as_str())
            .ok_or("Missing runtime target path")?;
        let original = checkout_path(&root, source)?;
        let destination = checkout_path(&root, target)?;
        if !targets.insert(destination.clone()) || !original.symlink_metadata()?.is_file() {
            return Err("Runtime inputs need regular source files and unique targets".into());
        }
        let input = match record.get("symlink") {
            Some(value) => {
                let link = PathBuf::from(value.as_str().ok_or("Expected a runtime symlink path")?);
                let referenced = destination
                    .parent()
                    .ok_or("Runtime symlink has no parent")?
                    .join(&link)
                    .canonicalize()?;
                if !referenced.starts_with(&root) || !referenced.is_file() {
                    return Err("A runtime symlink must point to a file inside the checkout".into());
                }
                Input::Link(link)
            }
            None => Input::Contents(fs::read(original)?),
        };
        match destination.symlink_metadata() {
            Ok(metadata) => {
                let matches = match input {
                    Input::Contents(contents) => {
                        metadata.is_file() && fs::read(&destination)? == contents
                    }
                    Input::Link(path) => {
                        metadata.is_symlink() && fs::read_link(&destination)? == path
                    }
                };
                if !matches {
                    return Err(
                        format!("Refusing to replace modified runtime input {target}").into(),
                    );
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                writes.push((destination, input))
            }
            Err(error) => return Err(error.into()),
        }
    }
    for (destination, input) in writes {
        let parent = destination
            .parent()
            .ok_or("Runtime input has no parent directory")?;
        fs::create_dir_all(parent)?;
        match input {
            Input::Contents(contents) => {
                let mut file = tempfile::NamedTempFile::new_in(parent)?;
                file.write_all(&contents)?;
                file.persist_noclobber(destination)
                    .map_err(|error| error.error)?;
            }
            Input::Link(source) => {
                #[cfg(unix)]
                std::os::unix::fs::symlink(source, destination)?;
                #[cfg(windows)]
                std::os::windows::fs::symlink_file(source, destination)?;
            }
        }
    }
    Ok(declarations.len())
}

enum Input {
    Contents(Vec<u8>),
    Link(PathBuf),
}

pub(super) fn checkout_path(root: &Path, name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    if name.is_empty()
        || name.contains(['\\', ':'])
        || name.chars().any(char::is_control)
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        || path.components().any(
            |part| matches!(part, Component::Normal(name) if name.eq_ignore_ascii_case(".git")),
        )
    {
        return Err("Source and target paths must stay inside the checkout".into());
    }
    for parent in path
        .ancestors()
        .skip(1)
        .filter(|path| !path.as_os_str().is_empty())
    {
        match root.join(parent).symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err("Checkout path parents must be regular directories".into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(root.join(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r_setup_runtime_inputs_are_repeatable_and_preserve_local_edits() {
        let checkout = tempfile::tempdir().unwrap();
        let root = checkout.path();
        fs::write(root.join("source.prompt"), "source").unwrap();
        fs::write(
            root.join("inputs.toml"),
            "[[sources]]\nsource = 'source.prompt'\ntarget = 'generated/source.md'\n",
        )
        .unwrap();
        assert_eq!(prepare(root, "inputs.toml").unwrap(), 1);
        assert_eq!(prepare(root, "inputs.toml").unwrap(), 1);
        let target = root.join("generated/source.md");
        fs::write(&target, "local edit").unwrap();
        assert!(prepare(root, "inputs.toml").is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "local edit");
    }
}
