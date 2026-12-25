use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {:?}", output);
    String::from_utf8(output.stdout).unwrap().trim().into()
}

struct Fixture {
    dir: tempfile::TempDir,
    common: String,
    base: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("Cargo.lock"), "common\n").unwrap();
        fs::write(repo.join("old-Dockerfile"), "fixture\n").unwrap();
        fs::write(repo.join("notes.md"), "common\n").unwrap();
        let common = Self::commit(&repo);
        fs::write(repo.join("Cargo.lock"), "main only\n").unwrap();
        let base = Self::commit(&repo);
        Self { dir, common, base }
    }

    fn repo(&self) -> std::path::PathBuf {
        self.dir.path().join("repo")
    }

    fn commit(repo: &Path) -> String {
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-qm", "Fixture change"]);
        git(repo, &["rev-parse", "HEAD"])
    }

    fn merge(&self, edit: impl FnOnce(&Path), resolve: impl FnOnce(&Path)) -> String {
        let repo = self.repo();
        git(&repo, &["checkout", "-qB", "feature", &self.common]);
        edit(&repo);
        let head = Self::commit(&repo);
        git(&repo, &["checkout", "-qB", "check", &self.base]);
        git(&repo, &["merge", "-q", "--no-ff", "--no-commit", &head]);
        resolve(&repo);
        Self::commit(&repo);
        self.event(&self.base, &head);
        head
    }

    fn event(&self, base: &str, head: &str) {
        fs::write(
            self.dir.path().join("event.json"),
            json!({"pull_request":{"base":{"sha":base},"head":{"sha":head}}}).to_string(),
        )
        .unwrap();
    }

    fn command(&self, repo: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_akros"));
        command
            .current_dir(repo)
            .env("GITHUB_EVENT_NAME", "pull_request")
            .env("GITHUB_EVENT_PATH", self.dir.path().join("event.json"))
            .args(["changed-paths", "--format", "json", "--"]);
        command
    }

    fn result(&self, patterns: &[&str]) -> Value {
        answer(self.command(&self.repo()).args(patterns))
    }
}

fn answer(command: &mut Command) -> Value {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn ignores_changes_on_main_and_matches_both_comparisons() {
    let fixture = Fixture::new();
    fixture.merge(
        |repo| {
            fs::write(repo.join("notes.md"), "feature\n").unwrap();
            fs::create_dir(repo.join("nested")).unwrap();
            fs::write(repo.join("nested/Cargo.lock"), "feature\n").unwrap();
            fs::write(repo.join("nested/worker-Dockerfile.dev"), "feature\n").unwrap();
            fs::write(repo.join(" path with spaces"), "feature\n").unwrap();
        },
        |repo| fs::write(repo.join("merge-only.txt"), "merge\n").unwrap(),
    );
    assert_eq!(
        fixture.result(&["Cargo.lock", "*Dockerfile*"]),
        json!({"version":1,"changed":false,"reason":"no matching paths","path":null})
    );
    for (pattern, expected) in [
        ("**/*Dockerfile*", "nested/worker-Dockerfile.dev"),
        ("nested/**", "nested/Cargo.lock"),
        ("merge-only.txt", "merge-only.txt"),
        (" path with spaces", " path with spaces"),
    ] {
        assert_eq!(
            fixture.result(&[pattern]),
            json!({"version":1,"changed":true,"reason":"matched path","path":expected})
        );
    }
    assert_eq!(
        answer(
            fixture
                .command(&fixture.repo().join("nested"))
                .arg("notes.md")
        )["path"],
        "notes.md"
    );
    let output = Command::new(env!("CARGO_BIN_EXE_akros"))
        .current_dir(fixture.repo())
        .env("GITHUB_EVENT_NAME", "pull_request")
        .env("GITHUB_EVENT_PATH", fixture.dir.path().join("event.json"))
        .args(["changed-paths", "nested/**"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "yes, changed: matched path \"nested/Cargo.lock\"\n"
    );
}

#[test]
fn matches_both_names_of_a_rename_and_deleted_paths() {
    let fixture = Fixture::new();
    fixture.merge(
        |repo| {
            fs::rename(repo.join("old-Dockerfile"), repo.join("renamed.txt")).unwrap();
            fs::remove_file(repo.join("notes.md")).unwrap();
        },
        |_| {},
    );
    for path in ["old-Dockerfile", "renamed.txt", "notes.md"] {
        assert_eq!(fixture.result(&[path])["path"], path);
    }
}

#[test]
fn uncertain_events_and_checkouts_report_changed() {
    let fixture = Fixture::new();
    let repo = fixture.repo();
    let head = fixture.merge(
        |repo| fs::write(repo.join("notes.md"), "feature\n").unwrap(),
        |_| {},
    );
    for event in [
        "push",
        "workflow_dispatch",
        "merge_group",
        "pull_request_target",
    ] {
        let value = answer(
            fixture
                .command(&repo)
                .env("GITHUB_EVENT_NAME", event)
                .arg("never"),
        );
        assert_eq!(value["changed"], true);
        assert_eq!(value["path"], Value::Null);
        assert_eq!(
            value["reason"],
            format!("event {event:?} is not pull_request")
        );
    }
    assert_eq!(
        answer(
            fixture
                .command(&repo)
                .env_remove("GITHUB_EVENT_NAME")
                .arg("never")
        )["reason"],
        "missing GitHub event"
    );
    assert_eq!(
        answer(fixture.command(fixture.dir.path()).arg("never"))["reason"],
        "pull request event or Git comparison unavailable"
    );
    let shallow = fixture.dir.path().join("shallow");
    git(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "clone",
            "-q",
            "--no-local",
            "--depth=1",
            ".",
            shallow.to_str().unwrap(),
        ],
    );
    assert_eq!(
        answer(fixture.command(&shallow).arg("never"))["reason"],
        "shallow Git history"
    );
    fixture.event("not a revision", &head);
    assert_eq!(
        fixture.result(&["never"])["reason"],
        "missing pull request revisions"
    );
    fixture.event(&head, &fixture.base);
    assert_eq!(
        fixture.result(&["never"])["reason"],
        "checkout does not match the pull request merge"
    );
    fixture.event(&fixture.base, &head);
    git(&repo, &["checkout", "-q", &head]);
    assert_eq!(
        fixture.result(&["never"])["reason"],
        "checkout does not match the pull request merge"
    );
    fs::remove_file(fixture.dir.path().join("event.json")).unwrap();
    assert_eq!(
        fixture.result(&["never"])["reason"],
        "pull request event or Git comparison unavailable"
    );
}

#[test]
fn a_crisscross_history_has_no_unique_merge_base() {
    let fixture = Fixture::new();
    let repo = fixture.repo();
    let tree = git(&repo, &["rev-parse", "HEAD^{tree}"]);
    let other = git(
        &repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &fixture.common,
            "-m",
            "Other side",
        ],
    );
    let base = git(
        &repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &fixture.base,
            "-p",
            &other,
            "-m",
            "First merge",
        ],
    );
    let head = git(
        &repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &other,
            "-p",
            &fixture.base,
            "-m",
            "Second merge",
        ],
    );
    let merge = git(
        &repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &base,
            "-p",
            &head,
            "-m",
            "Pull request",
        ],
    );
    git(&repo, &["checkout", "-q", &merge]);
    fixture.event(&base, &head);
    assert_eq!(
        fixture.result(&["never"]),
        json!({"version":1,"changed":true,"reason":"no unique merge base","path":null})
    );
}

#[test]
fn rejects_missing_and_invalid_globs() {
    let fixture = Fixture::new();
    for patterns in [&[][..], &["["][..], &["/absolute"][..], &["../outside"][..]] {
        let output = fixture
            .command(&fixture.repo())
            .args(patterns)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(64), "{output:?}");
        assert!(output.stdout.is_empty());
    }
}
