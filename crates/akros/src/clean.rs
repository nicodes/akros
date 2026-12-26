use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) const USAGE: &str = "Usage: akros clean [--] <PATH>...

Remove generated paths from the Git checkout root. Akros refuses tracked paths,
links and special files. This launcher accepts -- before literal paths only when
it handles cleanup locally. It refuses to pass -- to a different pinned binary.

Through v0.24.0, use only top-level akros help for cleanup help. Older launchers
can treat --help, -h and -- as paths to remove.";

pub(super) fn run(arguments: &[OsString]) -> Result<()> {
    let paths = arguments
        .splitn(2, |argument| argument == "--")
        .flatten()
        .map(|value| value.to_str().ok_or("Cleanup paths must use UTF-8"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    clean(&env::current_dir()?, &paths)
}

fn clean(root: &Path, paths: &[&str]) -> Result<()> {
    if !(1..=128).contains(&paths.len()) {
        return Err("Expected between 1 and 128 generated output paths".into());
    }
    let checkout = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(root)
        .output()?;
    if !checkout.status.success()
        || Path::new(std::str::from_utf8(&checkout.stdout)?.trim_end_matches(['\r', '\n']))
            .canonicalize()?
            != root.canonicalize()?
    {
        return Err("Run cleanup from the Git checkout root".into());
    }

    for path in paths {
        if path.contains(['\\', ':'])
            || path.chars().any(char::is_control)
            || path
                .split('/')
                .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
        {
            return Err(format!("Expected a safe generated output path, found {path}").into());
        }
        for prefix in Path::new(path)
            .ancestors()
            .filter(|prefix| !prefix.as_os_str().is_empty())
        {
            match root.join(prefix).symlink_metadata() {
                Ok(metadata) if metadata.is_file() || metadata.is_dir() => {}
                Ok(_) => {
                    return Err(format!(
                        "Cleanup refuses a link or special file at {}",
                        prefix.display()
                    )
                    .into());
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    let tracked = Command::new("git")
        .args(["--literal-pathspecs", "ls-files", "--cached", "-z", "--"])
        .args(paths)
        .current_dir(root)
        .output()?;
    if !tracked.status.success() {
        return Err("Git could not check the cleanup paths against the index".into());
    }
    if let Some(first) = tracked
        .stdout
        .split(|byte| *byte == 0)
        .find(|path| !path.is_empty())
    {
        return Err(format!(
            "Cleanup would remove tracked source {}",
            String::from_utf8_lossy(first)
        )
        .into());
    }

    for path in paths {
        let destination = root.join(path);
        match destination.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(destination)?,
            Ok(metadata) if metadata.is_file() => fs::remove_file(destination)?,
            Ok(_) => return Err(format!("Cleanup path {path} changed before removal").into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r_contract_clean_checks_every_path_before_removing_outputs() {
        let checkout = tempfile::tempdir().unwrap();
        let root = checkout.path();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        fs::create_dir(root.join("source")).unwrap();
        fs::write(root.join("source/file.txt"), "source").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "source/file.txt"])
                .current_dir(root)
                .status()
                .unwrap()
                .success()
        );
        fs::create_dir(root.join("dist")).unwrap();
        fs::write(root.join("dist/archive.zip"), "output").unwrap();
        assert!(clean(root, &["dist", "source"]).is_err());
        assert!(clean(root, &["dist", ".git"]).is_err());
        assert!(root.join("dist/archive.zip").is_file());
        clean(root, &["dist", "missing"]).unwrap();
        assert!(!root.join("dist").exists());
        assert!(root.join("source/file.txt").is_file());
    }
}
