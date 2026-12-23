//! Gives the source scanner only the files that Git tracks, or that are new and not ignored.
//!
//! The scanner takes one folder, and its path rules start at the root of the repository. So the
//! files get the same paths in a temporary folder, as hard links where that is possible.

use std::{
    collections::BTreeSet,
    env,
    error::Error,
    ffi::OsString,
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::TempDir;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// The scanner reads these also if Git ignores them.
const SETTINGS: [&str; 2] = [".gitleaks.toml", ".gitleaksignore"];

/// The folder with the files, inside the temporary folder.
pub(super) const FILES: &str = "files";

/// Every doubt is an error, because a scan that reads no files also finds nothing.
pub(super) fn copy(root: &Path) -> Result<TempDir> {
    let mut files = BTreeSet::new();
    list(root, Path::new(""), &mut files)?;
    if files.is_empty() {
        return Err(format!("Git knows no files in {}", root.display()).into());
    }
    for name in SETTINGS {
        if root.join(name).is_file() {
            files.insert(name.into());
        }
    }
    let folder = tempfile::Builder::new().prefix("akros-scan-").tempdir()?;
    for file in &files {
        let to = folder.path().join(FILES).join(file);
        fs::create_dir_all(to.parent().ok_or("A file has no folder")?)?;
        link(&root.join(file), &to)
            .map_err(|error| format!("Cannot read {}: {error}", file.display()))?;
    }
    Ok(folder)
}

/// Adds the files of the checkout in `root/folder`, with paths that start at `root`.
fn list(root: &Path, folder: &Path, files: &mut BTreeSet<PathBuf>) -> Result<()> {
    let checkout = root.join(folder);
    let mut git = Command::new("git");
    git.args(["-c", "core.fsmonitor=false", "ls-files", "-z"])
        .args(["--cached", "--others", "--exclude-standard"])
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(&checkout);
    // A Git hook sets these for the outer repository.
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
        git.env_remove(name);
    }
    let output = git.stderr(Stdio::inherit()).output()?;
    if !output.status.success() {
        return Err(format!("Git cannot list the files in {}", checkout.display()).into());
    }
    for name in output.stdout.split(|byte| *byte == 0) {
        if name.is_empty() {
            continue;
        }
        let path = folder.join(name_of(name)?);
        let Some(kind) = kind(root, &path)? else {
            continue;
        };
        if !kind.is_dir() {
            files.insert(path);
        } else if root.join(&path).join(".git").exists() {
            // Git names only the folder of a submodule or of another repository inside this one.
            list(root, &path, files)?;
        } else {
            walk(root, &path, files)?;
        }
    }
    Ok(())
}

/// Adds everything in a folder that Git names but cannot list, such as a submodule without `.git`.
fn walk(root: &Path, folder: &Path, files: &mut BTreeSet<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(root.join(folder))? {
        let entry = entry?;
        let path = folder.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(root, &path, files)?;
        } else if kind.is_file() {
            files.insert(path);
        }
    }
    Ok(())
}

/// The type of a file or folder in the working tree. `None` for a deleted file and for a symbolic
/// link: Git stores only the target of a link, and the target can be outside of the repository.
fn kind(root: &Path, path: &Path) -> io::Result<Option<fs::FileType>> {
    let mut part = root.to_owned();
    let mut kind = None;
    for name in path {
        part.push(name);
        match fs::symlink_metadata(&part) {
            Ok(meta) if meta.is_symlink() => return Ok(None),
            Ok(meta) => kind = Some(meta.file_type()),
            Err(error) if gone(&error) => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(kind)
}

fn link(from: &Path, to: &Path) -> io::Result<()> {
    match fs::hard_link(from, to).or_else(|_| copy_new(from, to)) {
        // Another program deleted the file after Git listed it.
        Err(error) if gone(&error) && !from.exists() => Ok(()),
        // Two names in Git can be one file where case does not count.
        Err(error)
            if error.kind() == ErrorKind::AlreadyExists && fs::read(from)? == fs::read(to)? =>
        {
            Ok(())
        }
        result => result,
    }
}

/// Never writes to an existing file, because that can be a hard link to a file of the repository.
fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    let mut source = fs::File::open(from)?;
    io::copy(&mut source, &mut fs::File::create_new(to)?).map(drop)
}

fn gone(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

#[cfg(unix)]
fn name_of(bytes: &[u8]) -> Result<OsString> {
    use std::os::unix::ffi::OsStrExt;
    Ok(std::ffi::OsStr::from_bytes(bytes).to_owned())
}

#[cfg(not(unix))]
fn name_of(bytes: &[u8]) -> Result<OsString> {
    Ok(std::str::from_utf8(bytes)?.into())
}

/// The program to start in another folder. A shim of Mise chooses the version from the folder it
/// starts in, so ask Mise for the program that belongs to `root`.
pub(super) fn program(root: &Path, name: &str) -> Result<PathBuf> {
    let file = format!("{name}{}", env::consts::EXE_SUFFIX);
    let found = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|folder| root.join(folder).join(&file))
        .find(|path| path.is_file())
        .ok_or_else(|| {
            format!("{name} is not on PATH. Pin it in mise.toml and run mise install")
        })?;
    let mise = found.canonicalize()?;
    if mise.file_stem().is_none_or(|stem| stem != "mise") {
        return Ok(found);
    }
    let output = Command::new(mise)
        .args(["which", name])
        .current_dir(root)
        .stderr(Stdio::inherit())
        .output()?;
    if !output.status.success() {
        return Err(format!("Mise has no {name} for {}", root.display()).into());
    }
    Ok(String::from_utf8(output.stdout)?.trim_end().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(root: &Path, arguments: &[&str]) {
        let status = Command::new("git")
            .args(arguments)
            .current_dir(root)
            .status();
        assert!(status.unwrap().success());
    }

    #[test]
    fn a_folder_that_git_does_not_know_is_an_error() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("file.txt"), "text").unwrap();
        let error = copy(root.path()).unwrap_err().to_string();
        assert!(
            error.starts_with("Git cannot list the files in "),
            "{error}"
        );

        git(root.path(), &["init", "-q"]);
        assert!(copy(root.path()).is_ok());

        // Git lists nothing in an ignored folder, and it reports no error.
        let app = root.path().join("ignored");
        fs::create_dir(&app).unwrap();
        fs::write(app.join("file.txt"), "text").unwrap();
        fs::write(root.path().join(".gitignore"), "ignored/\n").unwrap();
        let error = copy(&app).unwrap_err().to_string();
        assert!(error.starts_with("Git knows no files in "), "{error}");
    }

    #[test]
    fn the_copy_never_changes_a_file_of_the_repository() {
        let root = tempfile::tempdir().unwrap();
        let [first, second, link_to_first] =
            ["first", "second", "link"].map(|name| root.path().join(name));
        fs::write(&first, "first").unwrap();
        fs::write(&second, "second").unwrap();
        link(&first, &link_to_first).unwrap();
        link(&first, &link_to_first).unwrap();
        assert!(link(&second, &link_to_first).is_err());
        assert_eq!(fs::read_to_string(&first).unwrap(), "first");
        link(&root.path().join("gone"), &root.path().join("new")).unwrap();
    }
}
