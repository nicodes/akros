use super::{Issue, revision};
use std::io;
use std::path::Path;
use std::process::{Command, Output};

fn git(path: &Path) -> Command {
    let mut git = Command::new("git");
    git.current_dir(path)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.ignorestat=false",
            "-c",
            "core.trustctime=true",
            "-c",
            "core.checkstat=default",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    git
}

fn error(message: impl Into<String>) -> Issue {
    Issue::checkout(
        "checkout_state_unavailable",
        "inspect_checkout",
        message.into(),
    )
}

fn output(result: io::Result<Output>, message: &str) -> Result<Vec<u8>, Issue> {
    let result = result.map_err(|e| error(format!("{message}: {e}")))?;
    if !result.status.success() {
        return Err(error(message));
    }
    Ok(result.stdout)
}

fn status_without_filters(path: &Path) -> Result<Vec<u8>, Issue> {
    let filters = git(path)
        .args([
            "config",
            "--null",
            "--name-only",
            "--get-regexp",
            r"^filter\..*\.(clean|process|required)$",
        ])
        .output()
        .map_err(|e| error(format!("Could not read Git filter names: {e}")))?;
    if !filters.status.success() && filters.status.code() != Some(1) {
        return Err(error("Could not read Git filter names"));
    }
    let mut git = git(path);
    // Keep status read-only even when checkout attributes select an external clean filter.
    for key in filters
        .stdout
        .split(|&b| b == 0)
        .filter(|key| !key.is_empty())
    {
        let key = std::str::from_utf8(key).map_err(|_| error("Invalid Git filter name"))?;
        if key.contains('=') {
            return Err(error("Invalid Git filter name"));
        }
        let value = if key.ends_with(".required") {
            "false"
        } else {
            ""
        };
        git.args(["-c", &format!("{key}={value}")]);
    }
    output(
        git.args([
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ])
        .output(),
        "Could not read Git worktree status",
    )
}

pub(super) fn worktree_status(path: &Path) -> Result<Vec<u8>, Issue> {
    let root = output(
        git(path)
            .args(["rev-parse", "--show-prefix", "--is-inside-work-tree"])
            .output(),
        "Could not identify Git worktree root",
    )?;
    if !matches!(root.as_slice(), b"\ntrue\n" | b"\r\ntrue\r\n") {
        return Err(error("Expected the root of a Git worktree"));
    }
    let index = output(
        git(path).args(["ls-files", "-v", "--stage", "-z"]).output(),
        "Could not read Git index",
    )?;
    for entry in index.split(|&b| b == 0).filter(|entry| !entry.is_empty()) {
        // Git can suppress status information for these locally marked index entries.
        if entry
            .first()
            .is_some_and(|b| *b == b'S' || b.is_ascii_lowercase())
        {
            return Err(error(
                "Git index contains skip-worktree or assume-unchanged entries",
            ));
        }
        // A nested worktree can have its own Git configuration, including external filters.
        if entry.get(2..9) == Some(b"160000 ") {
            return Err(error(
                "Git submodules require independent checkout verification",
            ));
        }
    }
    status_without_filters(path)
}

pub(super) fn clean(path: &Path) -> Result<(), Issue> {
    if !worktree_status(path)?.is_empty() {
        return Err(Issue::checkout(
            "dirty_checkout",
            "use_clean_checkout",
            "Git worktree contains staged, unstaged, or untracked changes".into(),
        ));
    }
    Ok(())
}

pub(super) fn issue(path: &Path, source: &str) -> Option<Issue> {
    if let Err(issue) = clean(path) {
        return Some(issue);
    }
    match revision(path) {
        Ok(current) if current == source => None,
        _ => Some(Issue::checkout(
            "source_changed",
            "retry_verification",
            "Git revision changed during verification".into(),
        )),
    }
}
