use akros_check::{DeliveryCause, Finding, Severity, check, find_root};
use akros_config::Rule;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Repository(PathBuf);

impl Repository {
    fn new() -> Self {
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("akros-check-{}-{sequence}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let repository = Self(root);
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&repository.0)
                .status()
                .unwrap()
                .success()
        );
        repository.write("akros.toml", "version = 1\nstack = \"rust-cli\"\n");
        repository.write("tests/behavior.txt", "Example behavior fixture\n");
        repository.write(".akros/action.yml", PIN);
        repository.write("mise.toml", MISE);
        repository.write("mise.lock", LOCK);
        repository.write(".github/dependabot.yml", DEPENDABOT);
        repository.write(".github/workflows/ci.yml", CI);
        repository.write(".github/workflows/release.yml", RELEASE);
        repository.write(".github/workflows/merge.yml", MERGE);
        repository
    }

    fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn findings(&self) -> Vec<Finding> {
        check(&self.0).unwrap()
    }
}

impl Drop for Repository {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn r_check_all_valid_rust_cli_configuration() {
    let repo = Repository::new();
    let findings = repo.findings();
    assert!(findings.is_empty(), "{findings:#?}");
    assert_eq!(find_root(&repo.0.join("tests")), Some(repo.0.as_path()));
    assert_eq!(find_root(Path::new("/")), None);
}

#[test]
fn r_check_requires_bun_updates_for_nested_lockfiles() {
    let repo = Repository::new();
    repo.write("app/bun.lock", "{}\n");
    repo.write("app/package.json", "{}\n");
    assert!(repo.findings().iter().any(|finding| {
        finding.rule == Rule::Dependabot && finding.message.contains("bun ecosystem")
    }));

    repo.write(
        ".github/dependabot.yml",
        format!(
            "{DEPENDABOT}\n  - package-ecosystem: bun\n    directory: /app\n    schedule:\n      interval: weekly\n"
        ),
    );
    assert!(repo.findings().is_empty());
}

const PYPI_DIR: &str = ".mise/locks/pipx-example-cli/1.2.3";
const PYPI_UV_LOCK: &str = "version = 1\n";
const PYPI_PROJECT: &str = r#"[project]
name = "mise-pypi-tool-environment"
version = "0.0.0"
requires-python = ">=3.8"
dependencies = ["example-cli==1.2.3"]
"#;

fn mise_pypi_repository() -> Repository {
    use akros_config::sha256;

    let repo = Repository::new();
    repo.write(
        "mise.toml",
        MISE.replace("[tools]", "[tools]\n\"pipx:example-cli\" = \"1.2.3\""),
    );
    let digest = sha256::digest(PYPI_UV_LOCK);
    repo.write(
        "mise.lock",
        format!(
            r#"{LOCK}
[[tools."pipx:example-cli"]]
version = "1.2.3"
backend = "pipx:example-cli"
uv = {{ path = "{PYPI_DIR}", digest = "sha256:{digest}" }}
"#
        ),
    );
    repo.write(&format!("{PYPI_DIR}/pyproject.toml"), PYPI_PROJECT);
    repo.write(&format!("{PYPI_DIR}/uv.lock"), PYPI_UV_LOCK);
    repo
}

fn dependency_finding(repo: &Repository, message: &str) -> bool {
    repo.findings()
        .iter()
        .any(|finding| finding.rule == Rule::DependabotPaths && finding.message.contains(message))
}

#[test]
fn mise_pypi_lock_owns_only_its_verified_sidecar() {
    let repo = mise_pypi_repository();
    assert!(repo.findings().is_empty());
    repo.write("project/uv.lock", PYPI_UV_LOCK);
    repo.write("project/pyproject.toml", "[project]\nname = 'example'\n");
    assert!(dependency_finding(&repo, "found 0"));
    repo.write(
        ".github/dependabot.yml",
        format!("{DEPENDABOT}\n  - package-ecosystem: uv\n    directory: /project\n"),
    );
    assert!(repo.findings().is_empty());
}

#[test]
fn mise_pypi_lock_reports_overlapping_dependabot_coverage() {
    let repo = mise_pypi_repository();
    repo.write(
        ".github/dependabot.yml",
        format!("{DEPENDABOT}\n  - package-ecosystem: uv\n    directories: [/.mise/locks/**]\n"),
    );
    assert!(dependency_finding(&repo, "Mise owns this lockfile"));
}

#[test]
fn mise_pypi_lock_reports_tampered_or_missing_sidecar() {
    let repo = mise_pypi_repository();
    let lock = format!("{PYPI_DIR}/uv.lock");
    repo.write(&lock, "version = 2\n");
    assert!(dependency_finding(&repo, "SHA-256 does not match"));
    fs::remove_file(repo.0.join(lock)).unwrap();
    assert!(dependency_finding(
        &repo,
        "expected a repository-owned uv.lock"
    ));
}

#[test]
fn mise_pypi_lock_reports_missing_claim_pin_or_matching_project() {
    let repo = mise_pypi_repository();
    repo.write(
        &format!("{PYPI_DIR}/pyproject.toml"),
        PYPI_PROJECT.replace("==1.2.3", "==2.0.0"),
    );
    assert!(dependency_finding(&repo, "does not match the pinned tool"));
    repo.write("mise.toml", MISE);
    assert!(dependency_finding(&repo, "exact tool pin"));
    repo.write("mise.lock", LOCK);
    assert!(dependency_finding(&repo, "no matching Mise lock entry"));
}

#[test]
fn mise_pypi_lock_reports_unsafe_or_duplicate_claims() {
    let repo = mise_pypi_repository();
    let lock = fs::read_to_string(repo.0.join("mise.lock")).unwrap();
    repo.write("mise.lock", lock.replace(PYPI_DIR, "../alternate"));
    assert!(dependency_finding(&repo, "default uv sidecar path"));
    let claim = lock.strip_prefix(LOCK).unwrap();
    repo.write("mise.lock", format!("{lock}{claim}"));
    assert!(dependency_finding(&repo, "expected one matching"));
}

#[cfg(unix)]
#[test]
fn mise_pypi_lock_reports_symlinked_sidecar() {
    let repo = mise_pypi_repository();
    let directory = repo.0.join(PYPI_DIR);
    fs::rename(&directory, repo.0.join("sidecar")).unwrap();
    std::os::unix::fs::symlink(repo.0.join("sidecar"), directory).unwrap();
    assert!(dependency_finding(&repo, "without symlinks"));
}

#[test]
fn repository_rules_warn_about_dispatch_inputs_and_missing_dependency_directories() {
    let repo = Repository::new();
    repo.write("crates/api/Cargo.toml", "[workspace]\n");
    repo.write("crates/api/Cargo.lock", "version = 4\n");
    repo.write(
        ".github/dependabot.yml",
        format!("{DEPENDABOT}\n  - package-ecosystem: cargo\n    directory: /api\n"),
    );
    repo.write(
        ".github/workflows/ci.yml",
        CI.replace("    inputs: {source: {type: string}}\n", ""),
    );
    let findings = repo.findings();
    assert_eq!(findings.len(), 3);
    assert!(
        findings
            .iter()
            .all(|finding| finding.severity == Severity::Warning)
    );
    assert!(
        findings
            .iter()
            .any(|finding| finding.rule == Rule::Dispatch)
    );
    let missing = findings
        .iter()
        .find(|finding| finding.message.contains("/api has no manifest"))
        .unwrap();
    assert!(
        missing
            .annotation()
            .starts_with("::warning file=.github/dependabot.yml,line=1,title=C-DEPS-PATHS::")
    );
    assert!(missing.to_string().contains("(fix: "));

    repo.write(".github/workflows/ci.yml", CI);
    repo.write(
        ".github/dependabot.yml",
        format!("{DEPENDABOT}\n  - package-ecosystem: cargo\n    directories: [/crates/*]\n"),
    );
    assert!(repo.findings().is_empty());
}

#[test]
fn repository_policy_reports_action_pins_and_the_whole_secrets_context() {
    let repo = Repository::new();
    repo.write(
        ".github/actions/example/action.yml",
        "runs:\n  using: composite\n  steps:\n    - uses: NiCoDeS/Akros/actions/app@main\n",
    );
    repo.write(
        ".github/workflows/release.yml",
        RELEASE.replace(
            "permissions: {}",
            "permissions: {}\nenv:\n  CONTEXT: ${{ toJSON(secrets) }}",
        ),
    );
    let findings = repo.findings();
    assert!(findings.iter().any(|finding| finding.rule == Rule::Secrets));
    for rule in [Rule::NoReuse, Rule::Sha] {
        assert!(findings.iter().any(|finding| {
            finding.rule == rule && finding.path == ".github/actions/example/action.yml"
        }));
    }
}

#[test]
fn github_owned_actions_accept_immutable_pins_and_major_tags() {
    let repo = Repository::new();
    let path = ".github/actions/example/action.yml";
    let sha = "0123456789abcdef0123456789abcdef01234567";
    for (owner, reference, allowed) in [
        ("actions", sha, true),
        ("github", sha, true),
        ("example", sha, true),
        ("actions", "v4", true),
        ("github", "v4", true),
        ("actions", &sha[..39], false),
        ("actions", "v4.0", false),
        ("github", "main", false),
        ("example", "v4", false),
    ] {
        repo.write(
            path,
            format!(
                "runs:\n  using: composite\n  steps:\n    - uses: {owner}/example@{reference}\n"
            ),
        );
        let rejected = repo
            .findings()
            .iter()
            .any(|finding| finding.rule == Rule::Sha && finding.path == path);
        assert_eq!(!rejected, allowed, "{owner}/example@{reference}");
    }
}

#[test]
fn repository_policy_preserves_hard_invariants_through_exemptions() {
    let repo = Repository::new();
    repo.write(
        "akros.toml",
        r#"version = 1
stack = "rust-cli"
[[check.allow]]
rule = "C-STRUCT"
path = ".github/workflows/release.yml"
reason = "Publication test fixture."
[[check.allow]]
rule = "C-PERMS"
path = ".github/workflows/ci.yml"
job = "test"
reason = "Permission test fixture."
[[check.allow]]
rule = "C-NOBUILD"
path = "mise.toml"
task = "test"
reason = "Task test fixture."
"#,
    );
    repo.write(".github/workflows/release.yml", "name: [");
    repo.write(
        ".github/workflows/ci.yml",
        CI.replace("contents: read", "contents: write"),
    );
    repo.write(
        "mise.toml",
        MISE.replace("run_auto_install = false", "run_auto_install = true"),
    );
    let findings = repo.findings();
    for rule in [Rule::Parse, Rule::Permissions, Rule::NoBuild] {
        assert!(findings.iter().any(|finding| finding.rule == rule));
    }
}

#[test]
fn repository_policy_compares_mise_versions_with_the_lock() {
    let repo = Repository::new();
    repo.write("mise.lock", LOCK.replace("2.83.0", "2.82.0"));
    let findings = repo.findings();
    assert!(
        findings
            .iter()
            .any(|finding| { finding.rule == Rule::MiseVersion && finding.message.contains("gh") })
    );
}

#[test]
fn repository_policy_follows_actual_mise_task_invocations() {
    let repo = Repository::new();
    repo.write(
        "mise.toml",
        MISE.replace(
            r#"depends = ["test:lint", "test:unit", "test:security"]"#,
            "depends_post = ['test:unit', 'test:security']\nrun = [{task = 'test:lint'}, {task = 'build'}]",
        ),
    );
    let findings = repo.findings();
    assert!(
        findings.iter().any(|finding| finding.rule == Rule::NoBuild),
        "{findings:?}"
    );
    assert!(!findings.iter().any(|finding| finding.rule == Rule::Tasks));
}

#[test]
fn repository_policy_warns_when_merge_does_not_watch_required_checks() {
    let repo = Repository::new();
    repo.write(
        "akros.toml",
        "version = 1\nstack = 'rust-cli'\n[merge]\nrequired_checks = ['Documents']\n",
    );
    repo.write(
        ".github/workflows/documents.yml",
        "name: docs\non: pull_request\npermissions: {}\njobs:\n  docs:\n    name: Documents\n    permissions: {}\n    runs-on: ubuntu-24.04\n    steps: [{run: 'test -f README.md'}]\n",
    );
    assert!(
        repo.findings()
            .iter()
            .any(|finding| finding.rule == Rule::MergeChecks)
    );
}

#[test]
fn r_check_requires_reviewed_readme_and_rejects_other_tracked_docs() {
    use akros_config::sha256;

    let repo = Repository::new();
    let body = b"<!-- Generated from private documentation source. -->\n\n# Product usage\n";
    let digest = sha256::digest(body);
    repo.write("README.md", body);
    repo.write(
        ".github/readme-source.toml",
        format!("version = 1\nsha256 = \"{digest}\"\n"),
    );
    repo.write("docs/untracked.mdown", "An untracked document\n");
    assert!(
        Command::new("git")
            .args(["add", "README.md", ".github/readme-source.toml"])
            .current_dir(&repo.0)
            .status()
            .unwrap()
            .success()
    );
    assert!(repo.findings().is_empty());

    repo.write("README.md", "# Edited public usage\n");
    assert!(
        Command::new("git")
            .args(["add", "docs/untracked.mdown"])
            .current_dir(&repo.0)
            .status()
            .unwrap()
            .success()
    );
    let findings = repo.findings();
    for path in ["README.md", "docs/untracked.mdown"] {
        assert!(
            findings
                .iter()
                .any(|finding| finding.rule == Rule::Documentation && finding.path == path),
            "{findings:#?}"
        );
    }
}

#[test]
fn r_check_reports_independent_faults() {
    let repo = Repository::new();
    repo.write(
        "mise.toml",
        MISE.replace("echo 'mise run test'", "curl example.invalid")
            .replace("cargo test --locked", "cargo build --locked"),
    );
    repo.write(
        ".github/workflows/ci.yml",
        CI.replace("persist-credentials: false", "persist-credentials: true")
            .replace("contents: read", "contents: write")
            .replace("ubuntu-24.04", "unknown-runner"),
    );
    repo.write(
        ".github/dependabot.yml",
        DEPENDABOT.replace("/.akros", "/actions"),
    );
    repo.write("Dockerfile", "FROM postgres:18\n");
    repo.write(
        "README.md",
        format!("Former dependency {}/{}\n", "nicodes", "tools"),
    );
    let findings = repo.findings();
    for rule in [
        Rule::Help,
        Rule::NoBuild,
        Rule::Checkout,
        Rule::Permissions,
        Rule::Runners,
        Rule::Dependabot,
        Rule::Images,
        Rule::Zero,
    ] {
        assert!(
            findings.iter().any(|finding| finding.rule == rule),
            "missing {rule:?} in {findings:#?}"
        );
    }
}

#[test]
fn r_check_workflow_rejects_untrusted_triggers_and_refs() {
    let repo = Repository::new();
    repo.write(
        ".github/workflows/merge.yml",
        MERGE.replace(
            "persist-credentials: false",
            "persist-credentials: false\n          ref: ${{ github.event.workflow_run.head_sha }}",
        ),
    );
    repo.write(
        ".github/workflows/extra.yml",
        r#"
name: extra
on: pull_request_target
permissions: {}
jobs:
  reusable:
    permissions: {}
    uses: nicodes/akros/.github/workflows/ci.yml@main
    secrets: inherit
"#,
    );
    let findings = repo.findings();
    for rule in [
        Rule::Refs,
        Rule::PullRequestTarget,
        Rule::NoReuse,
        Rule::Secrets,
        Rule::Sha,
    ] {
        assert!(
            findings.iter().any(|finding| finding.rule == rule),
            "missing {rule:?} in {findings:#?}"
        );
    }
}

const CONFIGURATION_CALLER: &str = r#"name: Configuration
on: push
permissions: {}
jobs:
  configuration:
    permissions: {contents: read}
    uses: nicodes/akros/.github/workflows/check-configuration.yml@0123456789abcdef0123456789abcdef01234567
"#;

#[test]
fn configuration_workflow_accepts_a_commit_pinned_job_call() {
    let repo = Repository::new();
    let path = ".github/workflows/configuration.yml";
    repo.write(path, CONFIGURATION_CALLER);
    let findings = repo.findings();
    assert!(findings.is_empty(), "{findings:#?}");

    repo.write(
        path,
        CONFIGURATION_CALLER.replace("on: push", "on: pull_request_target"),
    );
    let findings = repo.findings();
    assert!(
        findings
            .iter()
            .any(|finding| finding.rule == Rule::PullRequestTarget && finding.path == path),
        "{findings:#?}"
    );
}

#[test]
fn configuration_workflow_rejects_other_akros_references() {
    let repo = Repository::new();
    let path = ".github/workflows/configuration.yml";
    for changed in [
        CONFIGURATION_CALLER.replace(".github/workflows/check-configuration.yml", "actions/app"),
        CONFIGURATION_CALLER.replace("check-configuration.yml", "deploy.yml"),
        CONFIGURATION_CALLER.replace("0123456789abcdef0123456789abcdef01234567", "main"),
        CONFIGURATION_CALLER.replace("0123456789abcdef0123456789abcdef01234567", "01234567"),
        CONFIGURATION_CALLER.replace(
            "0123456789abcdef0123456789abcdef01234567",
            "${{ inputs.ref }}",
        ),
        CONFIGURATION_CALLER.replace("    uses:", "    steps:\n      - uses:"),
        format!(
            "{CONFIGURATION_CALLER}    with:\n      deployment:\n        uses: nicodes/akros/.github/workflows/deploy.yml@0123456789abcdef0123456789abcdef01234567\n"
        ),
    ] {
        repo.write(path, &changed);
        let findings = repo.findings();
        assert!(
            findings
                .iter()
                .any(|finding| finding.rule == Rule::NoReuse && finding.path == path),
            "{changed}\n{findings:#?}"
        );
    }

    let path = ".github/actions/example/action.yml";
    repo.write(
        path,
        r#"name: Example
description: Synthetic configuration fixture
runs:
  using: composite
  steps:
    - uses: nicodes/akros/.github/workflows/check-configuration.yml@0123456789abcdef0123456789abcdef01234567
"#,
    );
    let findings = repo.findings();
    assert!(
        findings
            .iter()
            .any(|finding| finding.rule == Rule::NoReuse && finding.path == path),
        "{findings:#?}"
    );
}

#[test]
fn configuration_workflow_requires_read_permissions_even_with_an_exemption() {
    let repo = Repository::new();
    let path = ".github/workflows/configuration.yml";
    repo.write(
        "akros.toml",
        format!(
            "version = 1\nstack = \"rust-cli\"\n[[check.allow]]\nrule = \"C-PERMS\"\npath = \"{path}\"\nreason = \"Permission test fixture.\"\n"
        ),
    );
    for changed in [
        CONFIGURATION_CALLER.replace("    permissions: {contents: read}\n", ""),
        CONFIGURATION_CALLER.replace("{contents: read}", "{}"),
        CONFIGURATION_CALLER.replace("{contents: read}", "read-all"),
        CONFIGURATION_CALLER.replace("{contents: read}", "write-all"),
        CONFIGURATION_CALLER.replace("{contents: read}", "{contents: write}"),
        CONFIGURATION_CALLER.replace("{contents: read}", "{contents: read, actions: write}"),
    ] {
        repo.write(path, &changed);
        let findings = repo.findings();
        assert!(
            findings
                .iter()
                .any(|finding| { finding.rule == Rule::Permissions && finding.path == path }),
            "{changed}\n{findings:#?}"
        );
    }
}

#[test]
fn configuration_workflow_does_not_accept_secrets_from_a_reusable_caller() {
    let repo = Repository::new();
    let path = ".github/workflows/configuration.yml";
    let caller = CONFIGURATION_CALLER.replace("on: push", "on: workflow_call");
    for extra in [
        "    secrets: inherit\n",
        "    secrets:\n      KEY: ${{ secrets.FIXTURE_KEY }}\n",
        "    with:\n      runner: ${{ secrets.FIXTURE_RUNNER }}\n",
        "    if: ${{ secrets.FIXTURE_KEY != '' }}\n",
    ] {
        repo.write(path, format!("{caller}{extra}"));
        let findings = repo.findings();
        assert!(
            findings
                .iter()
                .any(|finding| finding.rule == Rule::Secrets && finding.path == path),
            "{extra}\n{findings:#?}"
        );
    }
}

#[test]
fn r_check_recognizes_exact_delivery_delegation() {
    let repo = Repository::new();
    let pin = "13d3902afee594cac69f8a7a5a61980a6e2894a3";
    let deploy = format!(
        "on:\n  push:\n  workflow_dispatch:\n    inputs: {{source: {{type: string}}}}\n\
         permissions: {{}}\n\
         jobs:\n  publish:\n    permissions: {{packages: write}}\n    \
         uses: nicodes/komizo/.github/workflows/publish-packet.yml@{pin}\n    \
         with: {{komizo-ref: {pin}}}\n"
    );
    let path = ".github/workflows/deploy.yml";
    repo.write(path, &deploy);
    assert!(repo.findings().is_empty());

    let protected = deploy.replace("publish-packet.yml", "deploy-packet.yml");
    repo.write(path, &protected);
    assert!(repo.findings().is_empty());
    for duplicate in [
        "    concurrency: deploy-production\n",
        "    concurrency:\n      group: DEPLOY-PRODUCTION\n      cancel-in-progress: false\n",
    ] {
        repo.write(path, format!("{protected}{duplicate}"));
        assert!(
            repo.findings()
                .iter()
                .any(|finding| finding.rule == Rule::Structure)
        );
    }

    for (changed, cause) in [
        (
            deploy.replace("publish-packet.yml", "operations-packet.yml"),
            "operations-packet.yml, which belongs in ops.yml",
        ),
        (
            deploy.replace(&format!("@{pin}"), "@main"),
            "to a full commit SHA, not main",
        ),
        (
            deploy.replace(&format!("komizo-ref: {pin}"), "komizo-ref: main"),
            "komizo-ref main in job publish must equal the pinned workflow commit",
        ),
        (
            deploy.replace("  push:\n", "  push:\n  pull_request:\n"),
            "Remove the pull_request trigger",
        ),
    ] {
        repo.write(path, changed);
        let findings = repo.findings();
        let delivery: Vec<_> = findings
            .iter()
            .filter(|finding| {
                finding.path == path && matches!(finding.rule, Rule::Structure | Rule::Checkout)
            })
            .collect();
        assert_eq!(delivery.len(), 1, "{findings:#?}");
        assert_eq!(delivery[0].rule, Rule::Structure);
        assert!(delivery[0].message.contains(cause), "{findings:#?}");
        assert!(
            !findings
                .iter()
                .any(|finding| finding.rule == Rule::Checkout),
            "{findings:#?}"
        );
    }

    repo.write(path, format!("{deploy}    secrets: inherit\n"));
    assert!(
        repo.findings()
            .iter()
            .any(|finding| finding.rule == Rule::Secrets)
    );
}

#[test]
fn r_check_requires_current_komizo_delivery_workflows() {
    let repo = Repository::new();
    let pin = "13d3902afee594cac69f8a7a5a61980a6e2894a3";
    let path = ".github/workflows/deploy.yml";
    {
        let provider = "nicodes/komizo";
        let deploy = format!(
            "on:\n  push:\n  workflow_dispatch:\n    inputs: {{source: {{type: string}}}}\n\
             permissions: {{}}\n\
             jobs:\n  publish:\n    permissions: {{packages: write}}\n    \
             uses: {provider}/.github/workflows/deploy-packet.yml@{pin}\n    \
             with: {{komizo-ref: {pin}}}\n"
        );
        repo.write(path, &deploy);
        assert!(repo.findings().is_empty(), "{provider}");
        repo.write(path, deploy.replace(provider, "nicodes/komizo-actions"));
        assert!(!repo.findings().is_empty());
        repo.write(
            path,
            format!("{deploy}    concurrency: deploy-production\n"),
        );
        assert!(
            repo.findings()
                .iter()
                .any(|finding| finding.rule == Rule::Structure),
            "{provider}"
        );
        repo.write(path, deploy.replace(&format!("@{pin}"), "@main"));
        assert!(
            repo.findings()
                .iter()
                .any(|finding| finding.rule == Rule::Structure
                    && finding.message.contains("full commit SHA")),
            "{provider}"
        );
    }
}

const STALE_DEPLOY: &str = "on:
  push:
  workflow_dispatch:
    inputs: {source: {type: string}}
permissions: {}
jobs:
  publish:
    permissions: {packages: write}
    uses: nicodes/komizo/.github/workflows/deploy-packet.yml@f9aaa401b16055648cd2c92c620af7376b91e190
    with:
      komizo-ref: 13d3902afee594cac69f8a7a5a61980a6e2894a3
";

#[test]
fn r_check_explains_a_stale_komizo_ref_at_its_line() {
    let repo = Repository::new();
    let path = ".github/workflows/deploy.yml";
    repo.write(path, STALE_DEPLOY);
    let findings = repo.findings();
    assert_eq!(findings.len(), 1, "{findings:#?}");
    let finding = &findings[0];
    assert_eq!(finding.rule, Rule::Structure);
    assert_eq!(finding.line, 11);
    assert_eq!(
        finding.message,
        "komizo-ref 13d3902afee594cac69f8a7a5a61980a6e2894a3 in job publish must equal the pinned workflow commit f9aaa401b16055648cd2c92c620af7376b91e190. Run akros fix delivery-refs"
    );
    assert!(finding.fix().starts_with("Run akros fix delivery-refs"));
    assert_eq!(finding.json()["fix"], finding.fix());
    assert!(finding.to_string().contains(&format!("{path}:11:")));
}

#[test]
fn r_check_keeps_a_stale_komizo_ref_failing_through_a_structure_exemption() {
    let repo = Repository::new();
    let path = ".github/workflows/deploy.yml";
    repo.write(
        "akros.toml",
        format!(
            "version = 1\nstack = \"rust-cli\"\n[[check.allow]]\nrule = \"C-STRUCT\"\npath = \"{path}\"\nreason = \"Exemption fixture.\"\n"
        ),
    );
    repo.write(path, STALE_DEPLOY);
    let findings = repo.findings();
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert_eq!(findings[0].rule, Rule::Checkout);
    assert_eq!(findings[0].severity, Severity::Error);
    assert!(findings[0].message.starts_with("komizo-ref "));
}

const NEW: &str = "f9aaa401b16055648cd2c92c620af7376b91e190";
const OLD: &str = "13d3902afee594cac69f8a7a5a61980a6e2894a3";

fn delivery(jobs: &str) -> String {
    format!(
        "on:\n  push:\n  workflow_dispatch:\n    inputs: {{source: {{type: string}}}}\npermissions: {{}}\njobs:\n{jobs}"
    )
}

fn delivery_job(name: &str, uses: &str, with: &str) -> String {
    format!("  {name}:\n    permissions: {{packages: write}}\n    uses: {uses}\n{with}")
}

fn komizo(provider: &str, pin: &str) -> String {
    format!("nicodes/komizo/.github/workflows/{provider}@{pin}")
}

/// Causes about the duplicated `komizo-ref`: the fix changes a stale one and refuses the rest.
const REFERENCE_CAUSES: &[DeliveryCause] = &[
    DeliveryCause::StaleRef,
    DeliveryCause::MissingRef,
    DeliveryCause::NonLiteralRef,
    DeliveryCause::Pin,
];

/// Causes outside the fix's scope: an unknown or misplaced provider workflow, a provider path in
/// another letter case, `runs-on` on a delegated job, and a trigger the route does not allow.
const OUT_OF_SCOPE: &[DeliveryCause] = &[
    DeliveryCause::Route,
    DeliveryCause::Case,
    DeliveryCause::RunsOn,
    DeliveryCause::Trigger,
];

fn delivery_findings(repo: &Repository) -> Vec<Finding> {
    repo.findings()
        .into_iter()
        .filter(|finding| finding.delivery_cause().is_some())
        .collect()
}

fn names_fix(finding: &Finding) -> bool {
    finding.fix().contains("akros fix") || finding.message.ends_with("Run akros fix delivery-refs")
}

/// Whenever `akros fix delivery-refs --check` would exit 0, `akros check` reports no
/// delivery-reference finding, and after a successful fix it reports none.
#[test]
fn fix_and_check_agree_on_delivery_references() {
    let call =
        |pin: &str, with: &str| delivery_job("publish", &komizo("deploy-packet.yml", pin), with);
    let block = |value: &str| format!("    with:\n      komizo-ref: {value}\n");
    let fixtures = [
        call(NEW, &block(OLD)),
        call(NEW, &block(&format!("\"{OLD}\" # was {OLD}"))),
        call(NEW, &block(NEW)),
        call(NEW, ""),
        call(NEW, &block("'${{ inputs.ref }}'")),
        call(NEW, &block("12345")),
        call(NEW, &block("null")),
        call("main", &block(OLD)),
        call(NEW, &block(OLD)).replace("nicodes/komizo", "NICODES/komizo"),
        format!(
            "{}{}",
            call(NEW, &block(NEW)),
            delivery_job(
                "attest",
                &komizo("attest-packet-private.yml", OLD),
                &block(OLD)
            )
        ),
        // Forms the fix refuses, so the check must give the manual step.
        call(NEW, &format!("    with:\n      \"komizo-ref\": {OLD}\n")),
        call(
            NEW,
            &format!("    with:\n      komizo-ref:\n        '{OLD}'\n"),
        ),
        call(NEW, &block("*pin"))
            .replace("  publish:", &format!("  publish:\n    x-pin: &pin {OLD}")),
        call(NEW, &block(&format!("&pin {OLD}"))),
        call(NEW, "    with:\n      <<: *with\n").replace(
            "  publish:",
            &format!("  publish:\n    x-with: &with {{komizo-ref: {OLD}}}"),
        ),
        call(NEW, &block(&format!("|-\n        {OLD}"))),
        call(NEW, &block(&format!(">-\n        {OLD}"))),
        call(NEW, &format!("    with:\n      komizo-ref:\t{OLD}\n")),
        call(
            NEW,
            &format!("    with: {{komizo-ref: {OLD}}} # was {OLD}\n"),
        ),
        delivery_job("publish", &komizo("deploy-packets.yml", NEW), &block(OLD)),
        format!(
            "{}  smoke:\n    runs-on: ubuntu-24.04\n    permissions: {{contents: read}}\n    steps:\n      - uses: actions/checkout@v7\n        with: {{repository: nicodes/komizo, ref: {OLD}, persist-credentials: false}}\n      - run: echo \"x # komizo-ref: {OLD}\n",
            call(NEW, &block(NEW))
        ),
    ];
    let path = ".github/workflows/deploy.yml";
    let pinned = block(NEW);
    let mut sources: Vec<String> = fixtures.iter().map(|jobs| delivery(jobs)).collect();
    sources.push(delivery(&format!(
        "{}    runs-on: ubuntu-24.04\n",
        call(NEW, &pinned)
    )));
    sources.push(
        delivery(&call(NEW, &pinned))
            .replace("  push:\n", "  push:\n  schedule: [{cron: '0 0 * * *'}]\n"),
    );
    let reference = |finding: &Finding| {
        finding
            .delivery_cause()
            .is_some_and(|cause| REFERENCE_CAUSES.contains(&cause))
    };
    let mut seen = Vec::new();
    let mut fixed = 0;
    let mut refused = 0;
    for source in sources {
        let repo = Repository::new();
        repo.write(path, &source);
        let plan = akros_check::delivery_refs::plan(&repo.0).unwrap();
        let aligned = plan.refusals.is_empty() && plan.changes.is_empty();
        let findings = delivery_findings(&repo);
        let before: Vec<_> = findings
            .iter()
            .filter(|finding| reference(finding))
            .collect();
        for finding in &findings {
            let cause = finding.delivery_cause().unwrap();
            seen.push(cause);
            if OUT_OF_SCOPE.contains(&cause) {
                assert!(!names_fix(finding), "{finding:#?}");
            }
            if names_fix(finding) {
                assert_eq!(cause, DeliveryCause::StaleRef);
            }
        }
        if aligned {
            assert!(before.is_empty(), "{source}\n{before:#?}");
        }
        if plan.refusals.is_empty() {
            fixed += usize::from(!plan.changes.is_empty());
            let outcome = plan.apply(&repo.0);
            assert!(outcome.failure.is_none(), "{outcome:?}");
            let after: Vec<_> = delivery_findings(&repo)
                .into_iter()
                .filter(reference)
                .collect();
            assert!(after.is_empty(), "{source}\n{after:#?}");
            // Only the reference values changed.
            let rewritten = fs::read_to_string(repo.0.join(path)).unwrap();
            assert_eq!(rewritten.len(), source.len());
            for (old, new) in source.lines().zip(rewritten.lines()) {
                assert!(
                    old == new || old.replacen(OLD, NEW, 1) == new,
                    "{old} -> {new}"
                );
            }
        } else {
            refused += 1;
            for finding in &before {
                assert!(!names_fix(finding), "{finding:#?}");
            }
        }
        for finding in &before {
            if names_fix(finding) {
                assert!(
                    plan.refusals.is_empty() && !plan.changes.is_empty(),
                    "{source}"
                );
            }
        }
    }
    assert_eq!((fixed, refused), (2, 16));
    // The fixtures exercise every cause, so the property cannot hold vacuously.
    for cause in REFERENCE_CAUSES.iter().chain(OUT_OF_SCOPE) {
        assert!(seen.contains(cause), "no fixture produced {cause:?}");
    }
}

fn stale_jobs(count: usize, padding: usize) -> String {
    let jobs: String = (0..count)
        .map(|job| {
            delivery_job(
                &format!("job{job}"),
                &komizo("deploy-packet.yml", NEW),
                &format!("    with:\n      komizo-ref: {OLD}\n"),
            )
        })
        .collect();
    format!("{}{}", delivery(&jobs), "# padding\n".repeat(padding))
}

/// A pull request must not be able to make the check slow: the check plans the fix hint once
/// per run, with one parse per value to change, at most `MAX_TARGETS` of them per file.
#[test]
fn r_check_bounds_the_cost_of_the_fix_hint() {
    use akros_check::delivery_refs::{MAX_TARGETS, parses_on_this_thread, plan};
    let repo = Repository::new();
    let path = ".github/workflows/deploy.yml";
    repo.write(path, stale_jobs(MAX_TARGETS, 0));
    let before = parses_on_this_thread();
    let findings = delivery_findings(&repo);
    assert_eq!(parses_on_this_thread() - before, MAX_TARGETS + 2);
    assert_eq!(findings.len(), MAX_TARGETS);
    assert!(
        findings
            .iter()
            .all(|finding| finding.message.ends_with("Run akros fix delivery-refs"))
    );
    let before = parses_on_this_thread();
    assert_eq!(plan(&repo.0).unwrap().changes.len(), MAX_TARGETS);
    assert_eq!(parses_on_this_thread() - before, MAX_TARGETS + 2);

    // One more value than the fix changes in a file: one parse, and the manual step.
    repo.write(path, stale_jobs(MAX_TARGETS + 1, 0));
    let before = parses_on_this_thread();
    let findings = delivery_findings(&repo);
    assert_eq!(parses_on_this_thread() - before, 1);
    assert_eq!(findings.len(), MAX_TARGETS + 1);
    assert!(
        findings.iter().all(|finding| {
            finding.message.ends_with(&format!(
            ". Set it to {NEW} by hand, because akros fix delivery-refs cannot align this workflow"
        ))
        }),
        "{findings:#?}"
    );

    // Above the hint budget the check gives the manual step without planning at all.
    repo.write(path, stale_jobs(40, 30_000));
    let before = parses_on_this_thread();
    let findings = delivery_findings(&repo);
    assert_eq!(parses_on_this_thread(), before);
    assert_eq!(findings.len(), 40);
    assert!(
        findings[0]
            .message
            .ends_with(&format!(". Set it to {NEW} by hand")),
        "{findings:#?}"
    );
    assert!(findings.iter().all(|finding| !names_fix(finding)));
}

/// The budget is decided from the sizes of all compared workflows before any is planned, so a
/// large later file stops the planning of an earlier one.
#[test]
fn r_check_plans_nothing_when_a_later_workflow_exceeds_the_hint_budget() {
    use akros_check::delivery_refs::{MAX_TARGETS, parses_on_this_thread};
    let repo = Repository::new();
    // deploy.yml is planned before ops.yml, and alone it is well under the budget.
    repo.write(".github/workflows/deploy.yml", stale_jobs(MAX_TARGETS, 0));
    repo.write(
        ".github/workflows/ops.yml",
        format!(
            "on: {{schedule: [{{cron: '0 0 * * *'}}]}}\npermissions: {{}}\njobs:\n{}{}",
            delivery_job(
                "operate",
                &komizo("operations-packet.yml", NEW),
                &format!("    with:\n      komizo-ref: {NEW}\n")
            ),
            "# padding\n".repeat(27_000)
        ),
    );
    let before = parses_on_this_thread();
    let findings: Vec<_> = delivery_findings(&repo)
        .into_iter()
        .filter(|finding| finding.delivery_cause() == Some(DeliveryCause::StaleRef))
        .collect();
    assert_eq!(parses_on_this_thread(), before);
    assert_eq!(findings.len(), MAX_TARGETS);
    assert!(
        findings.iter().all(|finding| finding
            .message
            .ends_with(&format!(". Set it to {NEW} by hand"))),
        "{findings:#?}"
    );
}

/// The hint stays true when another workflow would make the fix refuse.
#[test]
fn r_check_names_the_workflow_that_blocks_the_fix() {
    let repo = Repository::new();
    repo.write(".github/workflows/deploy.yml", stale_jobs(1, 0));
    repo.write(
        ".github/workflows/ops.yml",
        format!(
            "on: {{schedule: [{{cron: '0 0 * * *'}}]}}\npermissions: {{}}\njobs:\n{}",
            delivery_job("operate", &komizo("operations-packet.yml", NEW), "")
        ),
    );
    let findings: Vec<_> = delivery_findings(&repo)
        .into_iter()
        .filter(|finding| finding.delivery_cause() == Some(DeliveryCause::StaleRef))
        .collect();
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert!(
        findings[0].message.ends_with(&format!(
            ". Set it to {NEW} by hand, or resolve the refusal in .github/workflows/ops.yml and run akros fix delivery-refs"
        )),
        "{findings:#?}"
    );
    assert!(!names_fix(&findings[0]));
}

#[test]
fn r_check_gives_a_manual_step_when_the_fix_cannot_align_the_workflow() {
    let repo = Repository::new();
    let path = ".github/workflows/deploy.yml";
    repo.write(
        path,
        delivery(&format!(
            "{}{}",
            delivery_job(
                "publish",
                &komizo("deploy-packet.yml", NEW),
                &format!("    with: {{komizo-ref: {OLD}}}\n")
            ),
            delivery_job(
                "attest",
                &komizo("attest-packet-private.yml", OLD),
                &format!("    with: {{komizo-ref: {OLD}}}\n")
            ),
        )),
    );
    let findings = repo.findings();
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert!(
        findings[0].message.ends_with(&format!(
            ". Set it to {NEW} by hand, because akros fix delivery-refs cannot align this workflow"
        )),
        "{findings:#?}"
    );
    assert!(!findings[0].fix().contains("akros fix"));
}

#[test]
fn r_check_points_each_delegation_cause_at_its_line() {
    let repo = Repository::new();
    let path = ".github/workflows/deploy.yml";
    let pinned = format!("    with: {{komizo-ref: {NEW}}}\n");
    for (source, line, cause) in [
        (
            delivery(&format!(
                "{}    runs-on: ubuntu-24.04\n",
                delivery_job("publish", &komizo("deploy-packet.yml", NEW), &pinned)
            )),
            11,
            "Remove runs-on from job publish",
        ),
        (
            delivery(&delivery_job(
                "publish",
                &komizo("deploy-packet.yml", NEW),
                &pinned,
            ))
            .replace("  push:\n", "  push:\n  schedule: [{cron: '0 0 * * *'}]\n"),
            10,
            "Remove the schedule trigger",
        ),
        (
            delivery(&delivery_job(
                "publish",
                &komizo("deploy-packets.yml", NEW),
                &pinned,
            )),
            9,
            "unknown Komizo provider workflow deploy-packets.yml",
        ),
    ] {
        repo.write(path, &source);
        let findings: Vec<_> = repo
            .findings()
            .into_iter()
            .filter(|finding| finding.message.contains(cause))
            .collect();
        assert_eq!(findings.len(), 1, "{source}");
        assert_eq!(findings[0].line, line, "{source}");
    }
}

/// The queued preview caller from the Komizo README section "Queued pull request previews",
/// copied verbatim from nicodes/komizo main at 588ec39e28774d6b208f32c15dd94ddbd41bf357, the
/// commit whose `accept-packet-preview.yml` and `actions/scripts/packet_preview.py` the queued
/// caller rules follow.
const QUEUED_PREVIEW: &str = r#"concurrency:
  group: ${{ github.event_name == 'workflow_dispatch' && format('komizo-preview-pr-{0}', inputs.pr) || format('komizo-preview-run-{0}', github.run_id) }}
  cancel-in-progress: false

name: Preview
'on':
  issue_comment:
    types: [created]
  workflow_run:
    workflows: [Preview signal]
    types: [completed]
  workflow_dispatch:
    inputs:
      action:
        type: choice
        options: [up, down]
        default: up
      pr:
        type: string
        default: ''
      expected-head:
        type: string
        default: ''

permissions: {}

jobs:
  accept:
    if: github.event_name == 'issue_comment' && github.event.issue.pull_request && startsWith(github.event.comment.body, '/preview')
    permissions:
      actions: write
      contents: read
      issues: write
      pull-requests: read
    uses: nicodes/komizo/.github/workflows/accept-packet-preview.yml@0123456789abcdef0123456789abcdef01234567
    with:
      komizo-ref: 0123456789abcdef0123456789abcdef01234567
      application: mailroom

  dispatch:
    if: github.event_name == 'workflow_run' && github.event.workflow_run.conclusion == 'success'
    permissions:
      actions: write
      contents: read
      pull-requests: read
    uses: nicodes/komizo/.github/workflows/dispatch-packet-preview.yml@0123456789abcdef0123456789abcdef01234567
    with:
      komizo-ref: 0123456789abcdef0123456789abcdef01234567

  plan:
    if: github.ref == 'refs/heads/main' && github.event_name == 'workflow_dispatch' && inputs.pr != ''
    runs-on: ubuntu-24.04
    permissions:
      actions: read
      contents: read
      pull-requests: read
    outputs:
      action: ${{ steps.select.outputs.action }}
      enabled: ${{ steps.select.outputs.enabled }}
      head: ${{ steps.select.outputs.head }}
      plan: ${{ steps.select.outputs.plan }}
      pr: ${{ steps.select.outputs.pr }}
    steps:
      - uses: actions/checkout@v7
        with:
          repository: nicodes/komizo
          ref: 0123456789abcdef0123456789abcdef01234567
          persist-credentials: false
          path: _packet_actions
      - id: select
        env:
          GH_TOKEN: ${{ github.token }}
        run: python3 -I -B _packet_actions/actions/scripts/packet_preview.py mailroom --queued

  # The build, attest, publish and apply jobs follow unchanged.
"#;

const QUEUE_BLOCK: &str = "concurrency:\n  group: ${{ github.event_name == 'workflow_dispatch' && format('komizo-preview-pr-{0}', inputs.pr) || format('komizo-preview-run-{0}', github.run_id) }}\n  cancel-in-progress: false\n";

const PREVIEW_PATH: &str = ".github/workflows/preview.yml";

const ACCEPT_JOB: &str = "  accept:
    if: github.event_name == 'issue_comment' && github.event.issue.pull_request && startsWith(github.event.comment.body, '/preview')
    permissions:
      actions: write
      contents: read
      issues: write
      pull-requests: read
    uses: nicodes/komizo/.github/workflows/accept-packet-preview.yml@0123456789abcdef0123456789abcdef01234567
    with:
      komizo-ref: 0123456789abcdef0123456789abcdef01234567
      application: mailroom

";

/// The same caller before the queue: no queue block, no accept job, and a plan job that also
/// runs for comments.
fn unqueued_preview() -> String {
    let old = QUEUED_PREVIEW
        .replacen(&format!("{QUEUE_BLOCK}\n"), "", 1)
        .replacen(ACCEPT_JOB, "", 1)
        .replacen(
            "github.event_name == 'workflow_dispatch' && inputs.pr != ''",
            "(github.event_name == 'issue_comment' || inputs.pr != '')",
            1,
        )
        .replacen(" --queued", "", 1);
    assert!(!old.contains("concurrency") && !old.contains("accept"));
    old
}

/// Findings as rule, line and message, in the order they are reported.
fn summary(repo: &Repository) -> Vec<(Rule, usize, String)> {
    repo.findings()
        .into_iter()
        .map(|finding| (finding.rule, finding.line, finding.message))
        .collect()
}

/// The README example omits the build, attest, publish and apply jobs, and its plan job runs
/// Komizo's script without the local Akros action. That is the only finding, and the caller
/// before the queue has it too.
fn plan_without_akros() -> (Rule, usize, String) {
    (
        Rule::Structure,
        1,
        "Set up plan with the local ./.akros action".to_owned(),
    )
}

#[test]
fn r_check_accepts_the_queued_preview_caller_from_the_komizo_readme() {
    assert!(QUEUED_PREVIEW.starts_with(QUEUE_BLOCK));
    assert!(QUEUED_PREVIEW.contains(ACCEPT_JOB));
    let repo = Repository::new();
    repo.write(PREVIEW_PATH, QUEUED_PREVIEW);
    assert_eq!(summary(&repo), [plan_without_akros()]);
    // With the plan job in Akros's own shape, the caller passes with no findings at all.
    repo.write(
        PREVIEW_PATH,
        QUEUED_PREVIEW.replace(
            "          path: _packet_actions\n",
            "          path: _packet_actions\n      - uses: ./.akros\n        with: {task: setup}\n",
        ),
    );
    assert_eq!(summary(&repo), []);
}

#[test]
fn r_check_reports_an_unqueued_preview_caller_as_before() {
    let repo = Repository::new();
    repo.write(PREVIEW_PATH, unqueued_preview());
    assert_eq!(summary(&repo), [plan_without_akros()]);
    // An old caller that grants a write scope outside the earlier set keeps that finding.
    repo.write(
        PREVIEW_PATH,
        unqueued_preview().replacen("      actions: write\n", "      issues: write\n", 1),
    );
    assert_eq!(
        summary(&repo),
        [
            (
                Rule::Permissions,
                1,
                "Declare least-privilege permissions for dispatch".to_owned()
            ),
            plan_without_akros(),
        ]
    );
    // The queue block alone is a harmless first migration step, so it asks for nothing.
    repo.write(
        PREVIEW_PATH,
        format!("{QUEUE_BLOCK}\n{}", unqueued_preview()),
    );
    assert_eq!(summary(&repo), [plan_without_akros()]);
    // A tab or carriage return is no concern of the queue check without an accept job.
    repo.write(
        PREVIEW_PATH,
        unqueued_preview()
            .replacen("name: Preview\n", "# a\tcomment\nname: Preview\n", 1)
            .replace('\n', "\r\n"),
    );
    assert_eq!(summary(&repo), [plan_without_akros()]);
    // Nor is the plan job's shape or a read of the action input.
    repo.write(
        PREVIEW_PATH,
        unqueued_preview().replacen(
            "          GH_TOKEN: ${{ github.token }}\n",
            "          GH_TOKEN: ${{ github.token }}\n          ACTION: ${{ inputs.action }}\n",
            1,
        ),
    );
    assert_eq!(summary(&repo), [plan_without_akros()]);
}

#[test]
fn r_check_requires_the_komizo_queue_block_for_the_preview_acceptor() {
    let repo = Repository::new();
    for (source, rule, line, message) in [
        (
            QUEUED_PREVIEW.replacen(QUEUE_BLOCK, "", 1),
            Rule::PreviewQueue,
            2,
            "Open preview.yml with the queue block",
        ),
        (
            QUEUED_PREVIEW.replacen("cancel-in-progress: false", "cancel-in-progress: true", 1),
            Rule::PreviewQueue,
            1,
            "Open preview.yml with the queue block",
        ),
        (
            format!("run-name: Preview\n{QUEUED_PREVIEW}"),
            Rule::PreviewQueue,
            1,
            "Open preview.yml with the queue block",
        ),
        (
            QUEUED_PREVIEW.replacen(QUEUE_BLOCK, &format!("{QUEUE_BLOCK}  queue: true\n"), 1),
            Rule::PreviewQueue,
            4,
            "Remove this line from the concurrency block",
        ),
        (
            format!("\u{feff}{QUEUED_PREVIEW}"),
            Rule::PreviewBytes,
            1,
            "Remove a byte-order mark from preview.yml",
        ),
        (
            QUEUED_PREVIEW.replace('\n', "\r\n"),
            Rule::PreviewBytes,
            1,
            "Remove carriage returns from preview.yml",
        ),
        (
            QUEUED_PREVIEW.replacen("name: Preview\n", "name: Preview\t# tab\n", 1),
            Rule::PreviewBytes,
            5,
            "Remove tabs from preview.yml",
        ),
        (
            QUEUED_PREVIEW.replacen("name: Preview\n", "# Preview\u{2028}\nname: Preview\n", 1),
            Rule::PreviewBytes,
            5,
            "Remove the character U+2028 from preview.yml",
        ),
    ] {
        repo.write(PREVIEW_PATH, &source);
        let findings = repo.findings();
        let new: Vec<_> = findings
            .iter()
            .filter(|finding| matches!(finding.rule, Rule::PreviewQueue | Rule::PreviewBytes))
            .collect();
        assert_eq!(new.len(), 1, "{source}\n{findings:#?}");
        let finding = new[0];
        assert_eq!((finding.rule, finding.line), (rule, line), "{finding:#?}");
        assert_eq!(finding.severity, Severity::Warning);
        assert!(finding.message.starts_with(message), "{finding:#?}");
        assert!(
            finding
                .message
                .contains("Job accept calls accept-packet-preview.yml, and Komizo refuses"),
            "{finding:#?}"
        );
        assert!(finding.fix().contains("Queued pull request previews"));
        // Nothing else about the caller changes.
        assert_eq!(findings.len(), 2, "{findings:#?}");
    }
    let opening = {
        repo.write(PREVIEW_PATH, QUEUED_PREVIEW.replacen(QUEUE_BLOCK, "", 1));
        rule_findings(&repo, Rule::PreviewQueue).remove(0).message
    };
    for line in QUEUE_BLOCK.lines() {
        assert!(
            opening.contains(&format!("\"{}\"", line.trim_start())),
            "{opening}"
        );
    }
}

#[test]
fn r_check_limits_the_preview_acceptor_to_its_own_permissions() {
    let repo = Repository::new();
    let accept = |permissions: &str| {
        QUEUED_PREVIEW.replacen(
            "      actions: write\n      contents: read\n      issues: write\n      pull-requests: read\n    uses: nicodes/komizo/.github/workflows/accept",
            &format!("{permissions}    uses: nicodes/komizo/.github/workflows/accept"),
            1,
        )
    };
    assert_ne!(accept(""), QUEUED_PREVIEW);
    for broader in [
        "      actions: write\n      contents: write\n      issues: write\n      pull-requests: read\n",
        "      actions: write\n      contents: read\n      issues: write\n      pull-requests: write\n",
        "      actions: write\n      contents: read\n      issues: write\n      pull-requests: read\n      packages: write\n",
        "      actions: write\n      contents: read\n      issues: write\n      pull-requests: read\n      checks: read\n",
    ] {
        repo.write(PREVIEW_PATH, accept(broader));
        assert_eq!(
            summary(&repo),
            [
                (
                    Rule::Permissions,
                    1,
                    "Declare least-privilege permissions for accept".to_owned()
                ),
                plan_without_akros(),
            ],
            "{broader}"
        );
    }
    repo.write(
        PREVIEW_PATH,
        accept("      actions: write\n      issues: write\n"),
    );
    assert_eq!(summary(&repo), [plan_without_akros()]);
    // The same grant on another preview job is still reported.
    repo.write(
        PREVIEW_PATH,
        QUEUED_PREVIEW.replacen(
            "      actions: write\n      contents: read\n      pull-requests: read\n    uses: nicodes/komizo/.github/workflows/dispatch",
            "      actions: write\n      contents: read\n      issues: write\n      pull-requests: read\n    uses: nicodes/komizo/.github/workflows/dispatch",
            1,
        ),
    );
    assert_eq!(
        rule_findings(&repo, Rule::Permissions)
            .into_iter()
            .map(|finding| finding.message)
            .collect::<Vec<_>>(),
        ["Declare least-privilege permissions for dispatch"]
    );
}

/// The one-based line of the first line of `source` at or after `anchor` that contains `text`.
fn line_after(source: &str, anchor: &str, text: &str) -> usize {
    let at = source.find(anchor).unwrap();
    source[..at].lines().count()
        + source[at..]
            .lines()
            .position(|line| line.contains(text))
            .unwrap()
        + 1
}

fn line_of(source: &str, text: &str) -> usize {
    line_after(source, "", text)
}

const PLAN_IF: &str = "github.ref == 'refs/heads/main' && github.event_name == 'workflow_dispatch' && inputs.pr != ''";
const TOKEN_ENV: &str = "          GH_TOKEN: ${{ github.token }}\n";
const SCRIPT: &str = "_packet_actions/actions/scripts/packet_preview.py mailroom --queued";
const REPORT_ENV: &str = "          ACTION: ${{ needs.plan.outputs.action }}\n";

/// The README caller with a later job that reads the plan's action, as Komizo requires.
fn queued_with_apply() -> String {
    format!(
        "{QUEUED_PREVIEW}
  apply:
    needs: plan
    if: needs.plan.outputs.enabled == 'true'
    runs-on: ubuntu-24.04
    permissions:
      contents: read
    steps:
      - uses: actions/checkout@v7
        with:
          persist-credentials: false
      - uses: ./.akros
        with:
          task: setup
      - name: Report
        env:
{REPORT_ENV}        run: echo \"$ACTION\"
"
    )
}

#[test]
fn r_check_requires_the_rest_of_the_queued_caller_contract() {
    let repo = Repository::new();
    let base = queued_with_apply();
    assert!(base.contains(PLAN_IF) && base.contains(TOKEN_ENV) && base.contains(SCRIPT));
    repo.write(PREVIEW_PATH, &base);
    assert_eq!(summary(&repo), [plan_without_akros()]);
    let plan_if = |condition: &str| base.replacen(PLAN_IF, condition, 1);
    let script = |text: &str| base.replacen(SCRIPT, text, 1);
    let report_env = |line: &str| base.replacen(REPORT_ENV, &format!("          {line}\n"), 1);
    let condition_line = line_of(&base, PLAN_IF);
    let run_line = line_of(&base, SCRIPT);
    let apply_steps = line_after(&base, "  apply:", "    steps:");
    let not_dispatch_only = "Run job plan only for manual dispatches: make github.event_name == 'workflow_dispatch' a top-level && term of its if";
    let queued = "Pass --queued to actions/scripts/packet_preview.py in job plan, as in run: python3 -I -B _packet_actions/actions/scripts/packet_preview.py <application> --queued";
    let read = "Read needs.plan.outputs.action instead of inputs.action in job apply";
    for (source, rule, line, message) in [
        (
            plan_if("github.ref == 'refs/heads/main' && inputs.pr != ''"),
            Rule::PreviewPlan,
            condition_line,
            not_dispatch_only,
        ),
        (
            plan_if("github.ref == 'refs/heads/main' || github.event_name == 'workflow_dispatch'"),
            Rule::PreviewPlan,
            condition_line,
            not_dispatch_only,
        ),
        (
            plan_if("github.ref == 'refs/heads/main' && (inputs.pr != '' || github.event_name == 'workflow_dispatch')"),
            Rule::PreviewPlan,
            condition_line,
            not_dispatch_only,
        ),
        (
            plan_if("github.ref == 'refs/heads/main' && !(github.event_name == 'workflow_dispatch' && inputs.pr == '')"),
            Rule::PreviewPlan,
            condition_line,
            not_dispatch_only,
        ),
        (
            plan_if("contains('github.event_name == ''workflow_dispatch''', github.event_name)"),
            Rule::PreviewPlan,
            condition_line,
            not_dispatch_only,
        ),
        (
            script("_packet_actions/actions/scripts/packet_preview.py mailroom"),
            Rule::PreviewPlan,
            run_line,
            queued,
        ),
        (
            script("\"_packet_actions/actions/scripts/packet_preview.py\" mailroom"),
            Rule::PreviewPlan,
            run_line,
            queued,
        ),
        (
            script("'_packet_actions/actions/scripts/packet_preview.py' mailroom"),
            Rule::PreviewPlan,
            run_line,
            queued,
        ),
        (
            base.replacen(
                SCRIPT,
                &format!("{SCRIPT}\n      - run: python3 _packet_actions/actions/scripts/packet_preview.py mailroom"),
                1,
            ),
            Rule::PreviewPlan,
            run_line,
            queued,
        ),
        (
            script("_packet_actions/actions/scripts/select_preview.py mailroom --queued"),
            Rule::PreviewPlan,
            line_of(&base, "accept-packet-preview.yml@"),
            "No job in preview.yml runs Komizo's preview selection with --queued. Job accept queues each /preview comment as a dispatch, so add a plan job",
        ),
        (
            report_env("ACTION: ${{ inputs.action }}"),
            Rule::PreviewAction,
            apply_steps,
            read,
        ),
        (
            report_env("ACTION: ${{ github.event.inputs['ACTION'] }}"),
            Rule::PreviewAction,
            apply_steps,
            read,
        ),
        (
            base.replacen(
                "      - name: Report\n",
                "      - name: Report\n        if: inputs.action == 'down'\n",
                1,
            ),
            Rule::PreviewAction,
            apply_steps,
            read,
        ),
        (
            base.replacen(
                "    if: needs.plan.outputs.enabled == 'true'\n",
                "    if: needs.plan.outputs.enabled == 'true' && inputs.action == 'up'\n",
                1,
            ),
            Rule::PreviewAction,
            line_after(&base, "  apply:", "    if:"),
            read,
        ),
        (
            base.replacen(
                "permissions: {}\n",
                "permissions: {}\n\nenv:\n  PR: ${{ inputs.pr }}\n  ACTION: ${{ inputs.action }}\n",
                1,
            ),
            Rule::PreviewAction,
            line_of(&base, "permissions: {}") + 4,
            "Remove the read of inputs.action from the top-level env of preview.yml, which every job sees, and read needs.plan.outputs.action in the jobs that need it",
        ),
    ] {
        repo.write(PREVIEW_PATH, &source);
        let findings = repo.findings();
        let new: Vec<_> = findings
            .iter()
            .filter(|finding| matches!(finding.rule, Rule::PreviewPlan | Rule::PreviewAction))
            .collect();
        assert_eq!(new.len(), 1, "{source}\n{findings:#?}");
        let finding = new[0];
        assert_eq!((finding.rule, finding.line), (rule, line), "{finding:#?}");
        assert_eq!(finding.severity, Severity::Warning);
        assert!(finding.message.starts_with(message), "{finding:#?}");
        assert!(finding.message.contains("Job accept queues"), "{finding:#?}");
        assert!(finding.fix().contains("Queued pull request previews"));
        assert_eq!(findings.len(), 2, "{findings:#?}");
    }
    // Correct callers: nested conjunctions, other script spellings, and reads the contract allows.
    for source in [
        plan_if(
            "github.ref == 'refs/heads/main' && (github.event_name == 'workflow_dispatch' && inputs.pr != '')",
        ),
        plan_if(
            "(github.ref == 'refs/heads/main' && (inputs.pr != '' && github.event_name == 'workflow_dispatch'))",
        ),
        script("\"_packet_actions/actions/scripts/packet_preview.py\" mailroom '--queued'"),
        script(
            "_packet_actions/actions/scripts/packet_preview.py \\\n            mailroom --queued",
        ),
        base.replacen(
            "python3 -I -B _packet_actions/actions/scripts/packet_preview.py",
            "cd _packet_actions/actions/scripts && python3 -I -B packet_preview.py",
            1,
        ),
        // The selection job itself may read the input it selects from.
        base.replacen(
            TOKEN_ENV,
            &format!("{TOKEN_ENV}          ACTION: ${{{{ inputs.action }}}}\n"),
            1,
        ),
        base.replacen(
            "  plan:\n",
            "  # Later jobs read needs.plan.outputs.action, never inputs.action.\n  plan:\n",
            1,
        ),
        base.replacen(
            "name: Preview\n",
            "name: Preview\nrun-name: Preview ${{ inputs.action }} ${{ inputs.pr }}\n",
            1,
        ),
        base.replacen(
            "permissions: {}\n",
            "permissions: {}\n\nenv:\n  PR: ${{ inputs.pr }}\n",
            1,
        ),
        report_env("NOTE: inputs.action is not read here"),
    ] {
        repo.write(PREVIEW_PATH, &source);
        assert_eq!(summary(&repo), [plan_without_akros()], "{source}");
    }
}

#[test]
fn r_check_keeps_the_preview_acceptor_in_preview_yml() {
    let repo = Repository::new();
    let job = ACCEPT_JOB
        .replace("issues: write", "packages: write")
        .replace("      actions: write\n", "");
    repo.write(".github/workflows/deploy.yml", delivery(&job));
    let findings = delivery_findings(&repo);
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert_eq!(findings[0].delivery_cause(), Some(DeliveryCause::Route));
    assert!(
        findings[0]
            .message
            .contains("accept-packet-preview.yml, which belongs in preview.yml, not deploy.yml"),
        "{findings:#?}"
    );
    assert!(rule_findings(&repo, Rule::PreviewQueue).is_empty());
}

#[test]
fn fix_delivery_refs_aligns_the_preview_acceptor() {
    let repo = Repository::new();
    let pin = "0123456789abcdef0123456789abcdef01234567";
    // Dependabot moved both reusable workflow pins; the plan job's checkout is not compared.
    let stale = QUEUED_PREVIEW.replace(&format!(".yml@{pin}"), &format!(".yml@{NEW}"));
    assert_eq!(stale.matches(NEW).count(), 2);
    repo.write(PREVIEW_PATH, &stale);
    let findings = delivery_findings(&repo);
    assert_eq!(
        findings
            .iter()
            .map(|finding| finding.message.as_str())
            .collect::<Vec<_>>(),
        ["accept", "dispatch"].map(|job| format!(
            "komizo-ref {pin} in job {job} must equal the pinned workflow commit {NEW}. Run akros fix delivery-refs"
        )),
        "{findings:#?}"
    );
    let plan = akros_check::delivery_refs::plan(&repo.0).unwrap();
    assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
    assert_eq!(plan.changes.len(), 2);
    assert!(plan.apply(&repo.0).failure.is_none());
    let fixed = fs::read_to_string(repo.0.join(PREVIEW_PATH)).unwrap();
    assert_eq!(
        fixed,
        stale.replace(&format!("komizo-ref: {pin}"), &format!("komizo-ref: {NEW}"))
    );
    assert!(delivery_findings(&repo).is_empty());
    assert_eq!(summary(&repo), [plan_without_akros()]);
}

const REUSABLE: &str = r#"name: Deliver
'on':
  workflow_call:
    inputs:
      provider-ref: {type: string, required: true}
    secrets:
      DEPLOY_KEY: {required: true}
permissions: {}
jobs:
  deliver:
    name: Deliver
    runs-on: ubuntu-24.04
    permissions:
      contents: read
      id-token: write
    steps:
      - name: Check out the provider
        uses: actions/checkout@v7
        with:
          repository: nicodes/komizo
          ref: ${{ inputs.provider-ref }}
          persist-credentials: false
          path: _provider
      - name: Submit
        env:
          KEY: ${{ secrets.DEPLOY_KEY }}
        run: python3 _provider/submit.py
"#;

#[test]
fn r_check_allows_published_reusable_workflows_to_use_caller_secrets_and_their_own_source() {
    let repo = Repository::new();
    let path = ".github/workflows/deliver.yml";
    repo.write(path, REUSABLE);
    let findings = repo.findings();
    assert!(findings.is_empty(), "{findings:#?}");

    for (changed, rule) in [
        (
            REUSABLE.replace("ref: ${{ inputs.provider-ref }}", "ref: main"),
            Rule::Refs,
        ),
        (
            REUSABLE.replace(
                "repository: nicodes/komizo",
                "repository: ${{ inputs.provider-ref }}",
            ),
            Rule::Refs,
        ),
        (
            REUSABLE.replace("${{ secrets.DEPLOY_KEY }}", "${{ toJSON(secrets) }}"),
            Rule::Secrets,
        ),
        (
            REUSABLE.replace(
                "'on':\n  workflow_call:",
                "'on':\n  pull_request:\n  workflow_call:",
            ),
            Rule::Secrets,
        ),
    ] {
        repo.write(path, changed);
        assert!(
            repo.findings().iter().any(|finding| finding.rule == rule),
            "missing {rule:?}"
        );
    }
}

#[test]
fn r_check_runner_exemption_applies_only_to_the_given_path() {
    let repo = Repository::new();
    repo.write(
        "akros.toml",
        r#"version = 1
stack = "rust-cli"
[[check.allow]]
rule = "C-RUNNERS"
path = ".github/workflows/ci.yml"
reason = "Test the path scope"
"#,
    );
    for (name, workflow) in [("ci", CI), ("release", RELEASE)] {
        repo.write(
            &format!(".github/workflows/{name}.yml"),
            workflow.replace("ubuntu-24.04", "custom-runner"),
        );
    }
    let findings = repo.findings();
    let paths = findings
        .iter()
        .filter(|finding| finding.rule == Rule::Runners)
        .map(|finding| finding.path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(paths, [".github/workflows/release.yml"]);
}

#[test]
fn r_check_draft_guard_cannot_be_bypassed_by_an_always_true_condition() {
    let repo = Repository::new();
    repo.write(
        ".github/workflows/ci.yml",
        CI.replace("draft != true", "draft != true || true"),
    );
    assert!(
        repo.findings()
            .iter()
            .any(|finding| finding.rule == Rule::Structure)
    );
}

#[test]
fn r_check_refuses_a_test_job_that_a_ready_pull_request_can_skip() {
    let ready = "github.event.pull_request.draft != true";
    let narrow = format!(
        "{ready} && (github.event_name != 'pull_request' || github.event.action == 'ready_for_review' || github.event.action == 'labeled' && github.event.label.name == 'full-validation')"
    );
    let repo = Repository::new();
    repo.write(
        "akros.toml",
        "version = 2\n[[recipes]]\nname = 'github-actions'\npath = '.'\n",
    );
    for (ci, repair) in [
        (CI.to_owned(), ready.to_owned()),
        (
            trusted_shape(),
            format!("${{{{ !({TRUSTED}) && {ready} }}}}"),
        ),
    ] {
        repo.write(".github/workflows/ci.yml", ci.replace(ready, &narrow));
        let messages: Vec<_> = rule_findings(&repo, Rule::Structure)
            .into_iter()
            .map(|finding| finding.message)
            .collect();
        assert_eq!(
            messages,
            [format!(
                "Run test on every event of a ready pull request and skip it on drafts. Write if: {repair}"
            )]
        );
        repo.write(".github/workflows/ci.yml", ci);
        let findings = rule_findings(&repo, Rule::Structure);
        assert!(findings.is_empty(), "{findings:?}");
    }
}

#[test]
fn r_check_accepts_native_markdown_with_a_reviewed_exact_product_inventory() {
    use akros_config::sha256;

    let repo = Repository::new();
    let body = b"<!-- Generated from private documentation source. -->\n\n# Product usage\n";
    let digest = sha256::digest(body);
    repo.write("README.md", body);
    repo.write(".agents/skills/check/SKILL.md", "# Native skill\n");
    repo.write("docs/other.md", "# Private documentation\n");
    repo.write(
        ".github/readme-source.toml",
        format!(
            "version = 1\nsha256 = '{digest}'\nproduct_markdown = ['.agents/skills/check/SKILL.md']\n"
        ),
    );
    assert!(
        Command::new("git")
            .args(["add", "."])
            .current_dir(&repo.0)
            .status()
            .unwrap()
            .success()
    );
    let findings = repo.findings();
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].path, "docs/other.md");
    assert_eq!(findings[0].rule, Rule::Documentation);
}

#[test]
fn r_check_accepts_runner_free_draft_skips_for_source_free_ci_aggregation() {
    let repo = Repository::new();
    let aggregate = r#"
  result:
    name: ${{ github.event.pull_request.draft == true && 'Draft - Required' || 'Required' }}
    if: always() && github.event.pull_request.draft != true
    needs: [test]
    permissions: {}
    runs-on: ubuntu-24.04
    steps:
      - env:
          RESULT: ${{ needs.test.result }}
        run: test "$RESULT" = success
"#;
    repo.write(".github/workflows/ci.yml", format!("{CI}{aggregate}"));
    repo.write(
        ".github/workflows/release.yml",
        format!(
            "{RELEASE}\n  verify:\n    uses: ./.github/workflows/ci.yml\n    permissions: {{contents: read}}\n"
        ),
    );
    assert!(repo.findings().is_empty(), "{:?}", repo.findings());
    let write = aggregate.replace("permissions: {}", "permissions: { contents: write }");
    repo.write(".github/workflows/ci.yml", format!("{CI}{write}"));
    assert!(
        repo.findings()
            .iter()
            .any(|finding| finding.rule == Rule::Checkout)
    );
    let always = aggregate.replace(
        "always() && github.event.pull_request.draft != true",
        "always()",
    );
    repo.write(".github/workflows/ci.yml", format!("{CI}{always}"));
    assert!(
        repo.findings()
            .iter()
            .any(|finding| finding.rule == Rule::Structure)
    );
}

const TRUSTED: &str = "github.ref == 'refs/heads/main' && (github.event_name == 'push' || github.event_name == 'workflow_dispatch' && inputs.head == '')";

const TWIN: &str = r#"
  test-main:
    name: Main - Test
    if: github.ref == 'refs/heads/main' && (github.event_name == 'push' || github.event_name == 'workflow_dispatch' && inputs.head == '')
    cache-mode: write
    permissions: {contents: read}
    runs-on: *runs-on
    steps: *steps
"#;

/// The CI fixture with its test job excluded from the trusted run and the trusted twin added.
fn trusted_shape() -> String {
    let excluded = CI
        .replace(
            "    if: github.event.pull_request.draft != true\n",
            &format!(
                "    if: ${{{{ !({TRUSTED}) && github.event.pull_request.draft != true }}}}\n"
            ),
        )
        .replace(
            "    runs-on: ubuntu-24.04\n    steps:\n",
            "    runs-on: &runs-on ubuntu-24.04\n    steps: &steps\n",
        );
    format!("{excluded}{TWIN}")
}

fn rule_findings(repo: &Repository, rule: Rule) -> Vec<Finding> {
    repo.findings()
        .into_iter()
        .filter(|finding| finding.rule == rule)
        .collect()
}

#[test]
fn ci_cache_mode_lets_only_the_trusted_run_save() {
    let repo = Repository::new();
    let shape = trusted_shape();
    repo.write(".github/workflows/ci.yml", &shape);
    let findings = repo.findings();
    assert!(findings.is_empty(), "{findings:#?}");

    // Repositories enrolled before cache-mode let every job on main write caches.
    let open = shape.replace("cache-mode: read\n", "");
    repo.write(".github/workflows/ci.yml", &open);
    let [finding] = rule_findings(&repo, Rule::CacheMode).try_into().unwrap();
    assert_eq!(finding.severity, Severity::Warning);
    assert_eq!(finding.path, ".github/workflows/ci.yml");
    assert_eq!(
        finding.message,
        format!(
            "Set cache-mode: read at the top of ci.yml so test cannot save caches. To save \
             caches, copy the job as <job>-main with if: {TRUSTED} and cache-mode: write"
        )
    );

    // A widened guard is not the trusted run, so its write access is reported.
    for guard in [
        "github.ref == 'refs/heads/main'",
        "github.event_name == 'push' || github.event_name == 'workflow_dispatch'",
        &format!("{TRUSTED} || true"),
        &TRUSTED.replace("inputs.head == ''", "true"),
    ] {
        repo.write(
            ".github/workflows/ci.yml",
            shape.replace(
                &format!("    if: {TRUSTED}\n"),
                &format!("    if: {guard}\n"),
            ),
        );
        let findings = rule_findings(&repo, Rule::CacheMode);
        assert_eq!(findings.len(), 1, "{guard}: {findings:#?}");
        assert!(
            findings[0]
                .message
                .starts_with("Remove cache-mode: write from test-main"),
            "{guard}"
        );
    }
    for mode in ["write", "write-only"] {
        let widened = shape.replacen(
            "    permissions: {contents: read}\n",
            &format!("    cache-mode: {mode}\n    permissions: {{contents: read}}\n"),
            1,
        );
        repo.write(".github/workflows/ci.yml", widened);
        let [finding] = rule_findings(&repo, Rule::CacheMode).try_into().unwrap();
        assert_eq!(
            finding.message,
            format!(
                "Remove cache-mode: {mode} from test, or make test the trusted-run copy of a \
                 job, limited to if: {TRUSTED}"
            )
        );
    }

    // Each finding names its job, so a repository can exempt one job.
    repo.write(".github/workflows/ci.yml", &open);
    repo.write(
        "akros.toml",
        r#"version = 1
stack = "rust-cli"

[[check.allow]]
rule = "C-CACHE-MODE"
path = ".github/workflows/ci.yml"
job = "test"
reason = "Example exemption"
"#,
    );
    assert!(rule_findings(&repo, Rule::CacheMode).is_empty());
}

#[test]
fn ci_exclusion_requires_an_exact_trusted_twin() {
    let repo = Repository::new();
    let shape = trusted_shape();
    let structure = |repo: &Repository| {
        rule_findings(repo, Rule::Structure)
            .into_iter()
            .map(|finding| {
                assert_eq!(finding.severity, Severity::Error);
                finding.message
            })
            .collect::<Vec<_>>()
    };

    // A half-applied migration tests nothing on main.
    repo.write(".github/workflows/ci.yml", shape.replace(TWIN, "\n"));
    assert_eq!(
        structure(&repo),
        [format!(
            "Add test-main, a copy of test with if: {TRUSTED}. Without it, test does not run on main"
        )]
    );

    // A twin without the exclusion runs beside the job it copies.
    let unexcluded = format!(
        "{}{TWIN}",
        CI.replace(
            "    runs-on: ubuntu-24.04\n    steps:\n",
            "    runs-on: &runs-on ubuntu-24.04\n    steps: &steps\n",
        )
    );
    repo.write(".github/workflows/ci.yml", unexcluded);
    assert_eq!(
        structure(&repo),
        [format!(
            "Name the trusted-run job test-main after the job it copies, as <job>-main, and start \
             that job's condition with !({TRUSTED}) &&"
        )]
    );

    // The twin must copy every key but its own.
    for (change, key) in [
        ("    runs-on: *runs-on\n", "runs-on"),
        ("    steps: *steps\n", "steps"),
    ] {
        let replacement = if key == "steps" {
            "    steps:\n      - uses: actions/checkout@v7\n        with:\n          persist-credentials: false\n      - uses: ./.akros\n"
        } else {
            "    runs-on: ubuntu-22.04\n"
        };
        repo.write(
            ".github/workflows/ci.yml",
            shape.replace(change, replacement),
        );
        assert_eq!(
            structure(&repo),
            [format!(
                "Make test-main an exact copy of test: {key} differs. Only if, name, cache-mode \
                 and permissions may differ, and needs names the -main copy of each excluded job"
            )]
        );
    }
    repo.write(
        ".github/workflows/ci.yml",
        shape.replace(
            "    cache-mode: write\n",
            "    cache-mode: write\n    timeout-minutes: 10\n",
        ),
    );
    assert!(structure(&repo)[0].contains(": timeout-minutes differs."));

    // A skipped twin named like a pull request check could satisfy that required check.
    repo.write(
        ".github/workflows/ci.yml",
        shape.replace("    name: Main - Test\n", "    name: Test\n"),
    );
    assert_eq!(
        structure(&repo),
        [
            "Give test-main a literal name that no other check uses, such as Main - Test, so a \
          skipped test-main never satisfies a required check"
        ]
    );

    // The draft guard still follows the exclusion, and an always-true tail does not pass.
    repo.write(
        ".github/workflows/ci.yml",
        shape.replace(
            "github.event.pull_request.draft != true }}",
            "github.event.pull_request.draft != true || true }}",
        ),
    );
    assert!(
        structure(&repo)
            .iter()
            .any(|message| message.starts_with("Run test on every event of a ready pull request"))
    );
}

#[test]
fn ci_jobs_after_an_excluded_job_still_run_on_main() {
    let repo = Repository::new();
    let shape = trusted_shape();
    let structure = |repo: &Repository| {
        rule_findings(repo, Rule::Structure)
            .into_iter()
            .map(|finding| finding.message)
            .collect::<Vec<_>>()
    };
    let follower = r#"
  lint:
    name: ${{ github.event.pull_request.draft == true && 'Draft - Lint' || 'Lint' }}
    if: github.event.pull_request.draft != true
    needs: test
    permissions: {contents: read}
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v7
        with:
          persist-credentials: false
      - uses: ./.akros
"#;
    repo.write(".github/workflows/ci.yml", format!("{shape}{follower}"));
    assert_eq!(
        structure(&repo),
        [
            "Exclude lint from the trusted run like test and add lint-main that needs test-main. \
          Trusted runs skip test, so lint would not run on main"
        ]
    );

    // A follower may itself be excluded and copied, needing the copy of its dependency.
    let paired = follower
        .replace(
            "    if: github.event.pull_request.draft != true\n",
            &format!(
                "    if: ${{{{ !({TRUSTED}) && github.event.pull_request.draft != true }}}}\n"
            ),
        )
        .replace(
            "    runs-on: ubuntu-24.04\n    steps:\n",
            "    runs-on: ubuntu-24.04\n    steps: &lint\n",
        );
    let twin = format!(
        "\n  lint-main:\n    name: Main - Lint\n    if: {TRUSTED}\n    needs: test-main\n    permissions: {{contents: read}}\n    runs-on: ubuntu-24.04\n    steps: *lint\n"
    );
    repo.write(".github/workflows/ci.yml", format!("{shape}{paired}{twin}"));
    let findings = repo.findings();
    assert!(findings.is_empty(), "{findings:#?}");
    repo.write(
        ".github/workflows/ci.yml",
        format!(
            "{shape}{paired}{}",
            twin.replace("needs: test-main", "needs: test")
        ),
    );
    assert!(structure(&repo)[0].contains(": needs differs."));

    // An aggregate that needs both and accepts whichever ran keeps main passing.
    let aggregate = r#"
  result:
    name: ${{ github.event.pull_request.draft == true && 'Draft - Required' || 'Required' }}
    if: always() && github.event.pull_request.draft != true
    needs: [test, test-main]
    permissions: {}
    runs-on: ubuntu-24.04
    steps:
      - env:
          RESULT: ${{ needs.test.result == 'skipped' && needs.test-main.result || needs.test.result }}
        run: test "$RESULT" = success
"#;
    repo.write(".github/workflows/ci.yml", format!("{shape}{aggregate}"));
    let findings = repo.findings();
    assert!(findings.is_empty(), "{findings:#?}");
    let expected = "Make result need both test and test-main, run with always(), and read \
                    their results only as ${{ needs.test.result == 'skipped' && \
                    needs.test-main.result || needs.test.result }}";
    for broken in [
        aggregate.replace("needs: [test, test-main]", "needs: [test]"),
        aggregate.replace(
            "${{ needs.test.result == 'skipped' && needs.test-main.result || needs.test.result }}",
            "${{ needs.test.result }}",
        ),
        // Requiring both results fails every run, because one of the two is always skipped.
        aggregate.replace(
            "        run: test \"$RESULT\" = success\n",
            "        run: test \"$RESULT\" = success\n      - run: test '${{ needs.test.result }}' = success && test '${{ needs.test-main.result }}' = success\n",
        ),
        aggregate.replace(
            "        run: test \"$RESULT\" = success\n",
            "        run: test \"$RESULT\" = success\n      - run: echo '${{ toJSON(needs) }}'\n",
        ),
    ] {
        repo.write(".github/workflows/ci.yml", format!("{shape}{broken}"));
        assert_eq!(structure(&repo), [expected]);
    }
}

#[test]
fn ci_copies_cannot_read_excluded_jobs_through_needs() {
    let repo = Repository::new();
    let changes = format!(
        r#"
  changes:
    name: ${{{{ github.event.pull_request.draft == true && 'Draft - Changes' || 'Changes' }}}}
    if: ${{{{ !({TRUSTED}) && github.event.pull_request.draft != true }}}}
    permissions: {{contents: read}}
    runs-on: ubuntu-24.04
    outputs: {{rust: 'true'}}
    steps: &changes
      - uses: actions/checkout@v7
        with:
          persist-credentials: false
      - uses: ./.akros

  changes-main:
    name: Main - Changes
    if: {TRUSTED}
    permissions: {{contents: read}}
    runs-on: ubuntu-24.04
    outputs: {{rust: 'true'}}
    steps: *changes
"#
    );
    let shape = trusted_shape()
        .replace(
            "    permissions: {contents: read}\n    runs-on: &runs-on",
            "    needs: changes\n    permissions: {contents: read}\n    runs-on: &runs-on",
        )
        .replace(
            "    runs-on: *runs-on\n",
            "    needs: changes-main\n    runs-on: *runs-on\n",
        );
    let workflow = |step: &str| {
        format!(
            "{}{changes}",
            shape.replace("      - run: mise run test\n", step)
        )
    };
    repo.write(
        ".github/workflows/ci.yml",
        workflow("      - run: mise run test\n"),
    );
    let findings = repo.findings();
    assert!(findings.is_empty(), "{findings:#?}");

    // The copy would read needs.changes, which it does not need, and skip the tests.
    for (step, need) in [
        (
            "      - if: needs.changes.outputs.rust == 'true'\n        run: mise run test\n",
            "needs.changes",
        ),
        (
            "      - if: ${{ needs['changes'].outputs.rust == 'true' }}\n        run: mise run test\n",
            "needs.changes",
        ),
        (
            "      - env:\n          RUST: ${{ needs.changes.outputs.rust }}\n        run: mise run test\n",
            "needs.changes",
        ),
        (
            "      - if: contains(needs.*.result, 'success')\n        run: mise run test\n",
            "the needs context in a form Akros cannot resolve",
        ),
        (
            "      - run: echo '${{ toJSON(needs) }}' && mise run test\n",
            "the needs context in a form Akros cannot resolve",
        ),
        (
            "      - run: echo '${{ needs.changes.outputs.rust ~ 1 }}' && mise run test\n",
            "the needs context in a form Akros cannot resolve",
        ),
    ] {
        repo.write(".github/workflows/ci.yml", workflow(step));
        let messages: Vec<_> = rule_findings(&repo, Rule::Structure)
            .into_iter()
            .map(|finding| finding.message)
            .collect();
        assert_eq!(
            messages,
            [format!(
                "test-main cannot copy test: test.steps reads {need}, which the copy does not \
                 have, so anything guarded by it is skipped or empty on trusted runs. Stop \
                 reading excluded jobs through needs in shared keys, or keep test unexcluded \
                 with cache-mode: read and remove test-main"
            )],
            "{step}"
        );
    }
}

#[test]
fn ci_needs_must_name_job_ids_exactly() {
    let repo = Repository::new();
    let shape = trusted_shape();
    let structure = |repo: &Repository| {
        let mut messages: Vec<_> = rule_findings(repo, Rule::Structure)
            .into_iter()
            .map(|finding| {
                assert_eq!(finding.severity, Severity::Error);
                finding.message
            })
            .collect();
        messages.sort();
        messages
    };
    let exactly = |id: &str, job: &str, written: &str| {
        format!("Write needs: {id} in {job} exactly as the job id, not {written}")
    };

    // GitHub resolves needs without regard to case, so needs: Changes still waits on the
    // excluded changes job. Without the finding, test-main would never run on main.
    let changes = format!(
        r#"
  changes:
    name: ${{{{ github.event.pull_request.draft == true && 'Draft - Changes' || 'Changes' }}}}
    if: ${{{{ !({TRUSTED}) && github.event.pull_request.draft != true }}}}
    permissions: {{contents: read}}
    runs-on: ubuntu-24.04
    steps: &changes
      - uses: actions/checkout@v7
        with:
          persist-credentials: false
      - uses: ./.akros

  changes-main:
    name: Main - Changes
    if: {TRUSTED}
    permissions: {{contents: read}}
    runs-on: ubuntu-24.04
    steps: *changes
"#
    );
    let needing = |test: &str, twin: &str| {
        let workflow = shape
            .replace(
                "    permissions: {contents: read}\n    runs-on: &runs-on",
                &format!(
                    "    needs: {test}\n    permissions: {{contents: read}}\n    runs-on: &runs-on"
                ),
            )
            .replace(
                "    runs-on: *runs-on\n",
                &format!("    needs: {twin}\n    runs-on: *runs-on\n"),
            );
        format!("{workflow}{changes}")
    };
    repo.write(
        ".github/workflows/ci.yml",
        needing("changes", "changes-main"),
    );
    let findings = repo.findings();
    assert!(findings.is_empty(), "{findings:#?}");
    let unmapped = "Make test-main an exact copy of test: needs differs. Only if, name, cache-mode \
                    and permissions may differ, and needs names the -main copy of each excluded job";
    for (test, twin) in [("Changes", "Changes"), ("[Changes]", "[Changes]")] {
        repo.write(".github/workflows/ci.yml", needing(test, twin));
        assert_eq!(
            structure(&repo),
            [
                unmapped.to_owned(),
                exactly("changes", "test", "Changes"),
                exactly("changes", "test-main", "Changes"),
            ],
            "{test}"
        );
    }
    // A case variant of the right job is still asked to be written exactly.
    for (test, twin) in [("CHANGES", "Changes-Main"), ("[changes]", "[Changes-main]")] {
        repo.write(".github/workflows/ci.yml", needing(test, twin));
        let mut expected = vec![exactly("changes-main", "test-main", "Changes-main")];
        if test == "CHANGES" {
            expected = vec![
                exactly("changes", "test", "CHANGES"),
                exactly("changes-main", "test-main", "Changes-Main"),
            ];
        }
        expected.sort();
        assert_eq!(structure(&repo), expected, "{test}");
    }

    // A follower that needs Test still waits on the excluded test job.
    let follower = r#"
  lint:
    name: ${{ github.event.pull_request.draft == true && 'Draft - Lint' || 'Lint' }}
    if: github.event.pull_request.draft != true
    needs: test
    permissions: {contents: read}
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v7
        with:
          persist-credentials: false
      - uses: ./.akros
"#;
    for needs in ["needs: Test", "needs: [Test]"] {
        repo.write(
            ".github/workflows/ci.yml",
            format!("{shape}{}", follower.replace("needs: test", needs)),
        );
        assert_eq!(
            structure(&repo),
            [
                "Exclude lint from the trusted run like test and add lint-main that needs \
                 test-main. Trusted runs skip test, so lint would not run on main"
                    .to_owned(),
                exactly("test", "lint", "Test"),
            ],
            "{needs}"
        );
    }

    // An aggregate that writes either job in another case still pairs them.
    let aggregate = r#"
  result:
    name: ${{ github.event.pull_request.draft == true && 'Draft - Required' || 'Required' }}
    if: always() && github.event.pull_request.draft != true
    needs: [test, test-main]
    permissions: {}
    runs-on: ubuntu-24.04
    steps:
      - env:
          RESULT: ${{ needs.test.result == 'skipped' && needs.test-main.result || needs.test.result }}
        run: test "$RESULT" = success
"#;
    for (needs, written, id) in [
        ("needs: [Test, test-main]", "Test", "test"),
        ("needs: [test, Test-Main]", "Test-Main", "test-main"),
    ] {
        repo.write(
            ".github/workflows/ci.yml",
            format!(
                "{shape}{}",
                aggregate.replace("needs: [test, test-main]", needs)
            ),
        );
        assert_eq!(
            structure(&repo),
            [exactly(id, "result", written)],
            "{needs}"
        );
    }
    // Without the copy, the aggregate is still told to need it.
    repo.write(
        ".github/workflows/ci.yml",
        format!(
            "{shape}{}",
            aggregate.replace("needs: [test, test-main]", "needs: [Test]")
        ),
    );
    assert_eq!(
        structure(&repo),
        [
            "Make result need both test and test-main, run with always(), and read their \
             results only as ${{ needs.test.result == 'skipped' && needs.test-main.result || \
             needs.test.result }}"
                .to_owned(),
            exactly("test", "result", "Test"),
        ]
    );

    // Two job ids that differ only in case are ambiguous.
    let twin = TWIN.replace("  test-main:", "  Test-Main:");
    repo.write(".github/workflows/ci.yml", format!("{shape}{twin}"));
    assert!(
        structure(&repo).contains(
            &"Rename Test-Main or test-main: GitHub matches job ids without regard to case, \
              so these two are ambiguous"
                .to_owned()
        ),
        "{:#?}",
        structure(&repo)
    );
}

#[test]
fn r_check_requires_real_tasks_pin_inputs_tools_and_workflows() {
    let repo = Repository::new();
    repo.write(
        "mise.toml",
        MISE.replace("description = \"Check code\"", "")
            .replace("gh = \"2.83.0\"\n", "")
            .replace("run = \"akros check\"", "run = \"true\""),
    );
    repo.write(
        ".akros/action.yml",
        PIN.replace("        subject-path: ${{ inputs.subject-path }}\n", ""),
    );
    repo.write("mise.lock", "[[tools.gh]]\nversion = '2.83.0'\n");
    fs::remove_file(repo.0.join(".github/workflows/release.yml")).unwrap();
    let findings = repo.findings();
    for rule in [
        Rule::Tasks,
        Rule::NoEmpty,
        Rule::Pin,
        Rule::Mise,
        Rule::Structure,
    ] {
        assert!(
            findings.iter().any(|finding| finding.rule == rule),
            "missing {rule:?} in {findings:#?}"
        );
    }
}

#[test]
fn a_second_version_of_akros_is_a_warning_that_names_both() {
    for second in ["0.0.1", "0.8.0"] {
        let repo = Repository::new();
        assert!(repo.findings().is_empty());
        let entry = format!("[tools]\n\"github:nicodes/akros\" = \"{second}\"\n");
        repo.write("mise.toml", MISE.replace("[tools]\n", &entry));
        // The entry needs no lock, so its half removal is not a new error.
        let locked = format!("{LOCK}[[tools.\"github:nicodes/akros\"]]\nversion = \"{second}\"\n");
        for (lock, paths) in [
            (LOCK, &["mise.toml"][..]),
            (&locked, &["mise.toml", "mise.lock"]),
        ] {
            repo.write("mise.lock", lock);
            let findings = repo.findings();
            let found: Vec<_> = findings.iter().map(|finding| &finding.path).collect();
            assert_eq!(found, paths, "{findings:#?}");
            for finding in findings {
                assert_eq!(finding.rule, Rule::MiseVersion);
                assert_eq!(finding.severity, Severity::Warning);
                assert_eq!(
                    finding.message,
                    format!(
                        "Delete the entry github:nicodes/akros {second}. Only .akros/action.yml \
                         selects the version of Akros, now 0.0.1"
                    )
                );
            }
        }
    }
}

const PIN: &str = r#"name: example
inputs:
  task: {}
  cache: {}
  subject-path: {}
runs:
  using: composite
  steps:
    - uses: nicodes/akros/actions/app@0123456789abcdef0123456789abcdef01234567  # v0.0.1
      with:
        task: ${{ inputs.task }}
        cache: ${{ inputs.cache }}
        subject-path: ${{ inputs.subject-path }}
"#;

const MISE: &str = r#"[tools]
gh = "2.83.0"
[settings]
task.run_auto_install = false
[tasks.help]
description = "List implemented commands"
run = "echo 'mise run test'"
[tasks.setup]
description = "Prepare dependencies"
run = "mise install"
[tasks.build]
description = "Build product"
run = "cargo build --locked"
[tasks.test]
description = "Run test groups"
depends = ["test:lint", "test:unit", "test:security"]
[tasks."test:lint"]
description = "Check code"
run = "akros check"
[tasks."test:unit"]
description = "Run isolated behavior tests"
run = "cargo test --locked"
[tasks."test:security"]
description = "Run applicable security checks"
run = "cargo audit"
"#;

const LOCK: &str = r#"[[tools.gh]]
version = "2.83.0"
"#;

const DEPENDABOT: &str = r#"version: 2
updates:
  - package-ecosystem: github-actions
    directories: [/, /.akros]
    schedule: {interval: daily}
    cooldown: {exclude: ["nicodes/akros*"]}
    groups:
      akros: {patterns: ["nicodes/akros*"]}
"#;

const CI: &str = r#"name: ci
on:
  pull_request:
    types: [opened, synchronize, reopened, ready_for_review]
  push: {branches: [main]}
  workflow_dispatch:
    inputs: {source: {type: string}}
permissions: {}
cache-mode: read
jobs:
  test:
    name: ${{ github.event.pull_request.draft == true && 'Draft - Test' || 'Test' }}
    if: github.event.pull_request.draft != true
    permissions: {contents: read}
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v7
        with:
          persist-credentials: false
      - uses: ./.akros
      - run: mise run test
"#;

#[test]
fn r_check_deploy_can_replace_push_ci_only_with_a_required_full_test_job() {
    let repo = Repository::new();
    let ci_path = ".github/workflows/ci.yml";
    let deploy_path = ".github/workflows/deploy.yml";
    let ci = CI.replace("  push: {branches: [main]}\n", "");
    repo.write(ci_path, &ci);
    let config = "version = 1\nstack = 'godot-game'\ndelivery = 'komizo'\n";
    assert!(repo.findings().iter().any(|finding| {
        finding.path == ci_path && finding.message.contains("Configure delivery")
    }));
    repo.write("akros.toml", config);
    assert!(repo.findings().iter().any(|finding| {
        finding.path == ci_path && finding.message.contains("readable deploy.yml")
    }));
    let pin = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let notification_owner = "example-org";
    let deploy = format!(
        r#"name: Deploy example
on:
  push: {{branches: [main]}}
  workflow_dispatch:
    inputs: {{source: {{type: string}}}}
permissions: {{}}
jobs:
  build-test:
    if: github.ref == 'refs/heads/main' && (inputs.source == '' || inputs.source == github.sha)
    permissions: {{contents: read}}
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v7
        with: {{persist-credentials: false}}
      - name: Record source
        run: |
          printf 'SOURCE_COMMIT=%s\n' "$(git rev-parse --verify HEAD)" >> "$GITHUB_ENV"
      - uses: ./.akros
      - run: mise run setup
      - run: mise run build
      - uses: actions/upload-artifact@v7
        with: {{name: build, path: build/}}
      - name: Test all tasks
        timeout-minutes: 8
        env: {{GH_TOKEN: '${{{{ github.token }}}}'}}
        run: mise run test
      - if: always()
        uses: actions/upload-artifact@v7
        with: {{name: logs, path: logs/}}
      - if: failure()
        uses: actions/upload-artifact@v7
        with: {{name: failure, path: failure/}}
  extra-test:
    needs: build-test
    permissions: {{contents: read}}
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v7
        with: {{persist-credentials: false}}
      - uses: ./.akros
      - run: mise run test:extra
  attest:
    needs: extra-test
    permissions: {{attestations: write}}
    uses: nicodes/komizo/.github/workflows/attest-packet-private.yml@{pin}
    with: {{komizo-ref: {pin}}}
  publish:
    needs: [build-test, attest]
    permissions: {{packages: write}}
    uses: nicodes/komizo/.github/workflows/publish-packet.yml@{pin}
    with: {{komizo-ref: {pin}}}
  deploy:
    needs: publish
    permissions: {{}}
    uses: nicodes/komizo/.github/workflows/deploy-packet.yml@{pin}
    with: {{komizo-ref: {pin}}}
  notify:
    needs: deploy
    if: ${{{{ !cancelled() && (needs.deploy.result == 'success' || contains(needs.*.result, 'failure')) }}}}
    environment: {{name: production, deployment: false}}
    permissions: {{contents: read}}
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v7
        with: {{persist-credentials: false}}
      - uses: ./.akros
      - uses: {notification_owner}/notify-example@{pin}
        with:
          webhook: ${{{{ secrets.EXAMPLE_WEBHOOK }}}}
  report:
    needs: [build-test, attest, publish, deploy]
    if: ${{{{ failure() && !cancelled() }}}}
    permissions: {{contents: read, issues: write}}
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v7
        with: {{persist-credentials: false}}
      - uses: ./.akros
      - run: bash scripts/report.sh
"#
    );
    repo.write(deploy_path, &deploy);
    assert!(repo.findings().iter().any(|finding| {
        finding.path == MERGE_PATH && finding.message.contains("Watch Deploy example")
    }));
    let merge = MERGE.replace("[ci]", "[ci, Deploy example]");
    for bad in [
        merge.replace("[completed]", "[requested]"),
        merge.replace(
            "types: [completed]",
            "types: [completed]\n    branches: [other]",
        ),
    ] {
        repo.write(MERGE_PATH, bad);
        assert!(repo.findings().iter().any(|finding| {
            finding.path == MERGE_PATH && finding.message.contains("Watch Deploy example")
        }));
    }
    repo.write(MERGE_PATH, &merge);
    let proof_findings = || {
        repo.findings()
            .into_iter()
            .filter(|finding| [ci_path, deploy_path, MERGE_PATH].contains(&finding.path.as_str()))
            .collect::<Vec<_>>()
    };
    assert!(proof_findings().is_empty(), "{:#?}", proof_findings());
    let (checkout, rest) = deploy.split_once("      - name: Record source\n").unwrap();
    let (record_source, tasks) = rest.split_once("      - uses: ./.akros\n").unwrap();
    repo.write(
        deploy_path,
        format!(
            "{checkout}      - uses: ./.akros\n      - name: Record source\n{record_source}{tasks}"
        ),
    );
    assert!(proof_findings().is_empty(), "{:#?}", proof_findings());
    for (old, new, message) in [
        ("mise run test", "mise run test:lint", "runs mise run setup"),
        (
            "        run: mise run test\n",
            "        if: false\n        run: mise run test\n",
            "runs mise run setup",
        ),
        (
            "        run: mise run test\n",
            "        continue-on-error: true\n        run: mise run test\n",
            "runs mise run setup",
        ),
        (
            "  build-test:\n",
            "  build-test:\n    continue-on-error: true\n",
            "runs mise run setup",
        ),
        (
            "permissions: {contents: read}",
            "permissions: {contents: write}",
            "runs mise run setup",
        ),
        (
            "github.ref == 'refs/heads/main' && (inputs.source == '' || inputs.source == github.sha)",
            "github.ref == 'refs/heads/main'",
            "runs mise run setup",
        ),
        (
            "env: {GH_TOKEN: '${{ github.token }}'}",
            "env: {MISE_TASK_SKIP_DEPENDS: 'true'}",
            "runs mise run setup",
        ),
        (
            "    needs: [build-test, attest]\n",
            "",
            "jobs: deploy, notify, publish.",
        ),
        ("    needs: extra-test\n", "", "jobs: attest."),
        (
            "    needs: [build-test, attest]\n",
            "    needs: [build-test, attest]\n    if: always()\n",
            "jobs: deploy, notify, publish.",
        ),
        (
            "    needs: publish\n",
            "    needs: publish\n    if: ${{ !cancelled() }}\n",
            "jobs: deploy, notify.",
        ),
        (
            "{name: production, deployment: false}",
            "{name: production}",
            "jobs: notify.",
        ),
        (
            "branches: [main]",
            "branches: [other]",
            "every push to main",
        ),
        (
            "branches: [main]",
            "branches: [main], paths: [src/**]",
            "every push to main",
        ),
    ] {
        assert!(deploy.contains(old), "fixture missing {old}");
        repo.write(deploy_path, deploy.replacen(old, new, 1));
        assert!(
            proof_findings().iter().any(|finding| {
                finding.severity == Severity::Error && finding.message.contains(message)
            }),
            "{old} -> {new}: {:#?}",
            proof_findings()
        );
    }
    for scope in ["packages", "contents", "id-token"] {
        let permissions = if scope == "contents" {
            "{contents: write}".to_string()
        } else {
            format!("{{contents: read, {scope}: write}}")
        };
        repo.write(
            deploy_path,
            deploy.replace("{contents: read, issues: write}", &permissions),
        );
        assert!(
            proof_findings().iter().any(|finding| {
                finding.rule == Rule::Structure && finding.message.contains("jobs: report.")
            }),
            "{scope}: {:#?}",
            proof_findings()
        );
    }
    let (delivery_jobs, _) = deploy.split_once("  report:\n").unwrap();
    for invalid in [
        format!(
            "{delivery_jobs}  report:\n    needs: deploy\n    if: failure()\n    permissions: {{contents: read}}\n    uses: nicodes/komizo/.github/workflows/deploy-packet.yml@{pin}\n    with: {{komizo-ref: {pin}}}\n"
        ),
        deploy
            .replace(
                "    needs: [build-test, attest, publish, deploy]\n",
                "    needs: build-test\n",
            )
            .replace(
                "    needs: [build-test, attest]\n",
                "    needs: [build-test, attest, report]\n",
            ),
    ] {
        repo.write(deploy_path, invalid);
        assert!(
            proof_findings().iter().any(|finding| {
                finding.rule == Rule::Structure && finding.message.contains("jobs: report.")
            }),
            "{:#?}",
            proof_findings()
        );
    }
    repo.write(ci_path, CI);
    repo.write(MERGE_PATH, MERGE);
    repo.write(
        deploy_path,
        deploy
            .replace("mise run test", "mise run test:lint")
            .replace("{contents: read, issues: write}", "{contents: read}"),
    );
    assert!(proof_findings().is_empty(), "{:#?}", proof_findings());
}

#[test]
fn r_check_komizo_notification_requires_a_terminal_deploy_job_at_the_delivery_pin() {
    let repo = Repository::new();
    let pin = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let config = "version = 1\nstack = 'godot-game'\ndelivery = 'komizo'\n";
    let path = akros_config::proof::DEPLOY;
    let deploy = format!(
        r#"name: Deploy example
on:
  push: {{branches: [main]}}
  workflow_dispatch: {{inputs: {{source: {{type: string}}}}}}
permissions: {{}}
jobs:
  build-test:
    name: Build and test example
    if: github.ref == 'refs/heads/main' && (inputs.source == '' || inputs.source == github.sha)
    runs-on: ubuntu-24.04
    permissions: {{contents: read}}
    steps:
      - uses: actions/checkout@v7
        with: {{persist-credentials: false}}
      - uses: ./.akros
      - run: mise run setup
      - run: mise run build
      - run: mise run test
    outputs: {{packet: '${{{{ steps.packet.outputs.artifact-id }}}}'}}
  attest:
    needs: build-test
    permissions: {{contents: read, id-token: write}}
    uses: nicodes/komizo/.github/workflows/attest-packet-private.yml@{pin}
    with:
      komizo-ref: {pin}
      packet-artifact-id: ${{{{ needs.build-test.outputs.packet }}}}
  publish:
    needs: [build-test, attest]
    permissions: {{contents: read, packages: write}}
    uses: nicodes/komizo/.github/workflows/publish-packet.yml@{pin}
    with:
      komizo-ref: {pin}
      packet-artifact-id: ${{{{ needs.build-test.outputs.packet }}}}
      proof-artifact-id: ${{{{ needs.attest.outputs.proof-artifact-id }}}}
  deploy:
    needs: publish
    permissions: {{contents: read, id-token: write}}
    uses: nicodes/komizo/.github/workflows/deploy-packet.yml@{pin}
    with:
      komizo-ref: {pin}
      publication-artifact-id: ${{{{ needs.publish.outputs.publication-artifact-id }}}}
      environment: Production
  notify:
    name: Report example delivery
    needs: [build-test, publish, deploy]
    if: ${{{{ !cancelled() && (needs.deploy.result == 'success' || contains(needs.*.result, 'failure')) }}}}
    permissions: {{contents: read}}
    uses: nicodes/komizo/.github/workflows/notify.yml@{pin}
    with:
      komizo-ref: {pin}
      validation: ${{{{ needs.build-test.result }}}}
      publication: ${{{{ needs.publish.result }}}}
      deployment: ${{{{ needs.deploy.result }}}}
      revision: ${{{{ github.sha }}}}
      environment: Production
      deployment-url: https://app.example.invalid/
      notify-runner: ubuntu-24.04
    secrets:
      DISCORD_WEBHOOK_URL: ${{{{ secrets.DISCORD_WEBHOOK_URL }}}}
"#
    );
    let (upstream, notification) = deploy.split_once("  notify:\n").unwrap();
    repo.write("akros.toml", config);
    repo.write(MERGE_PATH, MERGE.replace("[ci]", "[ci, Deploy example]"));
    let deploy_findings = || {
        repo.findings()
            .into_iter()
            .filter(|finding| [path, MERGE_PATH].contains(&finding.path.as_str()))
            .collect::<Vec<_>>()
    };
    repo.write(path, &deploy);
    assert!(deploy_findings().is_empty(), "{:#?}", deploy_findings());
    repo.write(
        path,
        format!(
            "{upstream}  notify:\n{}",
            notification.replace("environment: Production", "environment: production")
        ),
    );
    assert!(deploy_findings().is_empty(), "{:#?}", deploy_findings());
    let document = akros_config::parse_yaml(path, &deploy).unwrap();
    assert_eq!(
        akros_config::proof::deploy_job(&document).unwrap(),
        "Build and test example"
    );

    let pin_ref = format!("komizo-ref: {pin}");
    let other_ref = format!("komizo-ref: {other}");
    let tagged_pin = format!("notify.yml@{pin}");
    let unknown = format!("unknown-notify.yml@{pin}");
    for (from, to, message) in [
        (tagged_pin.as_str(), "notify.yml@v1", "full commit SHA"),
        (tagged_pin.as_str(), &unknown, "unknown Komizo provider"),
        ("/notify.yml@", "/Notify.yml@", "pin the exact"),
        (
            "[build-test, publish, deploy]",
            "[build-test, deploy]",
            "run after build-test",
        ),
        ("!cancelled() &&", "always() &&", "except on cancellation"),
        (
            "needs.publish.result",
            "needs.deploy.result",
            "three upstream results",
        ),
        (
            "revision: ${{ github.sha }}",
            "revision: ${{ github.ref }}",
            "github.sha",
        ),
        (
            "environment: Production",
            "environment: Preview",
            "existing production environment",
        ),
        (
            "contents: read",
            "contents: write",
            "grant only contents: read",
        ),
        (
            "secrets:\n      DISCORD_WEBHOOK_URL: ${{ secrets.DISCORD_WEBHOOK_URL }}",
            "secrets: inherit",
            "explicitly named optional",
        ),
        (
            "https://app.example.invalid/",
            "https://${{ secrets.EXAMPLE_TOKEN }}",
            "literal runner, timeout and URL",
        ),
        (
            "notify-runner: ubuntu-24.04",
            "notify-runner: example-runner",
            "Use an allowed runner",
        ),
        (pin_ref.as_str(), &other_ref, "use one full Komizo commit"),
    ] {
        assert!(notification.contains(from), "fixture missing {from}");
        repo.write(
            path,
            format!("{upstream}  notify:\n{}", notification.replace(from, to)),
        );
        assert!(
            deploy_findings()
                .iter()
                .any(|finding| finding.severity == Severity::Error
                    && finding.message.contains(message)),
            "{from} -> {to}: {:#?}",
            deploy_findings()
        );
    }
    for (bad, message) in [
        (
            format!("{upstream}  notify:\n{}", notification.replace(pin, other)),
            "use one full Komizo commit",
        ),
        (
            deploy.replacen("needs: publish", "needs: [publish, NOTIFY]", 1),
            "independent of the notification",
        ),
        (
            deploy.replace(
                "needs.publish.outputs.publication-artifact-id",
                "needs.build-test.outputs.packet",
            ),
            "keep the tested packet",
        ),
        (
            deploy.replace(
                "  workflow_dispatch:",
                "  schedule: [{cron: '0 0 * * *'}]\n  workflow_dispatch:",
            ),
            "except on cancellation",
        ),
        (
            deploy.replace("mise run test\n", "mise run test:quick\n"),
            "runs mise run setup",
        ),
        (
            deploy.replace("Build and test example", "Report example delivery / Notify"),
            "distinct from the Deploy proof check",
        ),
    ] {
        repo.write(path, bad);
        assert!(
            deploy_findings()
                .iter()
                .any(|finding| finding.message.contains(message)),
            "{:#?}",
            deploy_findings()
        );
    }

    repo.write(
        akros_config::proof::CI,
        CI.replace("  push: {branches: [main]}\n", ""),
    );
    repo.write(
        path,
        format!(
            "{upstream}  notify:\n{}",
            notification.split_once("    secrets:").unwrap().0
        ),
    );
    assert!(deploy_findings().is_empty(), "{:#?}", deploy_findings());

    let misplaced = ".github/workflows/example.yml";
    repo.write(
        misplaced,
        format!("on: push\npermissions: {{}}\njobs:\n  notify:\n{notification}"),
    );
    assert!(repo.findings().iter().any(|finding| {
        finding.path == misplaced
            && finding.rule == Rule::Structure
            && finding.message.contains("only in deploy.yml")
    }));
}

#[test]
fn r_check_blacksmith_flex_is_only_for_scheduled_or_manual_workflows() {
    let repo = Repository::new();
    repo.write(
        "akros.toml",
        "version = 1\nstack = 'rust-cli'\n[check]\nblacksmith = true\n",
    );
    let nightly = ".github/workflows/nightly.yml";
    let workflow = |events: &str, runner: &str| {
        format!(
            "on: {events}\npermissions: {{}}\njobs:\n  test:\n    permissions: {{}}\n    runs-on: {runner}\n"
        )
    };
    let runner_findings = |path: &str| {
        repo.findings()
            .into_iter()
            .filter(|finding| finding.rule == Rule::Runners && finding.path == path)
            .map(|finding| finding.message)
            .collect::<Vec<_>>()
    };
    let flex = "blacksmith-2vcpu-ubuntu-2404;scheduling=flex";
    repo.write(nightly, workflow("[schedule, workflow_dispatch]", flex));
    assert!(runner_findings(nightly).is_empty());
    repo.write(
        nightly,
        workflow(
            "workflow_dispatch",
            "blacksmith-4vcpu-ubuntu-2204;scheduling=flex",
        ),
    );
    assert_eq!(runner_findings(nightly).len(), 1);
    let ci_path = ".github/workflows/ci.yml";
    repo.write(
        ci_path,
        CI.replace("ubuntu-24.04", "blacksmith-2vcpu-ubuntu-2404"),
    );
    assert!(runner_findings(ci_path).is_empty());
    repo.write(ci_path, CI.replace("ubuntu-24.04", flex));
    assert!(runner_findings(ci_path)[0].contains("24 hours"));

    let deploy_path = ".github/workflows/deploy.yml";
    for (path, events) in [
        (nightly, "[schedule, workflow_dispatch]"),
        (deploy_path, "[push, workflow_dispatch]"),
    ] {
        let matrix = workflow(events, "${{ matrix.runner }}");
        repo.write(path, format!("{matrix}    strategy:\n      matrix:\n        runner: [ubuntu-24.04]\n        include:\n          - runner: blacksmith-4vcpu-ubuntu-2404;scheduling=flex\n"));
    }
    assert!(runner_findings(nightly).is_empty());
    assert!(runner_findings(deploy_path)[0].contains("24 hours"));
    repo.write("akros.toml", "version = 1\nstack = 'rust-cli'\n");
    assert_eq!(runner_findings(nightly).len(), 1);
}

const RELEASE: &str = r#"name: release
on: workflow_dispatch
permissions: {}
jobs:
  release:
    permissions: {contents: read}
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v7
        with:
          persist-credentials: false
      - uses: ./.akros
      - run: mise run build
"#;

const MERGE: &str = r#"name: merge
on:
  workflow_run:
    workflows: [ci]
    types: [completed]
  schedule: [{cron: '17 6 * * *'}]
  workflow_dispatch:
permissions: {}
jobs:
  merge:
    if: >-
      github.event_name != 'workflow_run' ||
      (github.event.workflow_run.conclusion != 'skipped' &&
      contains(fromJSON('["pull_request","push","workflow_dispatch"]'), github.event.workflow_run.event))
    permissions: {contents: write}
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v7
        with:
          persist-credentials: false
      - uses: ./.akros
"#;

const MERGE_CONDITION: &str = r#"      (github.event.workflow_run.conclusion != 'skipped' &&
      contains(fromJSON('["pull_request","push","workflow_dispatch"]'), github.event.workflow_run.event))"#;

#[test]
fn r_check_warns_when_merge_starts_for_skipped_watched_runs() {
    let repo = Repository::new();
    let skipped = |findings: Vec<Finding>| {
        findings
            .into_iter()
            .filter(|finding| finding.rule == Rule::MergeSkipped)
            .collect::<Vec<_>>()
    };
    let path = ".github/workflows/merge.yml";

    // The condition before draft skips were excluded starts a runner for every skipped CI run.
    repo.write(
        path,
        MERGE.replace(
            MERGE_CONDITION,
            r#"      contains(fromJSON('["pull_request","push","workflow_dispatch"]'), github.event.workflow_run.event)"#,
        ),
    );
    let findings = skipped(repo.findings());
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert_eq!(findings[0].severity, Severity::Warning);
    assert_eq!(findings[0].path, path);
    assert_eq!(
        findings[0].message,
        r#"Set the if condition of job merge to github.event_name != 'workflow_run' || (github.event.workflow_run.conclusion != 'skipped' && contains(fromJSON('["pull_request","push","workflow_dispatch"]'), github.event.workflow_run.event)) so a skipped watched run, such as CI for a draft pull request, starts no runner"#
    );

    let unconditional = MERGE.replace(
        &format!("    if: >-\n      github.event_name != 'workflow_run' ||\n{MERGE_CONDITION}\n"),
        "",
    );
    repo.write(path, &unconditional);
    let findings = skipped(repo.findings());
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert!(findings[0].message.contains(
        "job merge to github.event_name != 'workflow_run' || github.event.workflow_run.conclusion != 'skipped' so"
    ));

    repo.write(
        path,
        unconditional.replace(
            "    permissions: {contents: write}",
            "    if: github.repository_owner == 'example'\n    permissions: {contents: write}",
        ),
    );
    let findings = skipped(repo.findings());
    assert!(findings[0].message.contains(
        "(github.event_name != 'workflow_run' || github.event.workflow_run.conclusion != 'skipped') && (github.repository_owner == 'example')"
    ));

    // A job that needs a guarded job is skipped with it, unless a status function runs it anyway.
    let follower = |condition: &str| {
        format!(
            "{MERGE}  report:\n    needs: merge\n{condition}    permissions: {{}}\n    runs-on: ubuntu-24.04\n    steps: [{{run: 'true'}}]\n"
        )
    };
    repo.write(path, follower(""));
    assert!(skipped(repo.findings()).is_empty());
    repo.write(path, follower("    if: always()\n"));
    let findings = skipped(repo.findings());
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert!(findings[0].message.contains("job report to"));

    repo.write(path, MERGE);
    assert!(repo.findings().is_empty());
}

const MERGE_PATH: &str = ".github/workflows/merge.yml";
const EVENT_BRANCH: &str = "github.event_name != 'workflow_run'";
const GUARD: &str = "github.event.workflow_run.conclusion != 'skipped'";

/// A merge.yml with the given trigger block and jobs, each a name and the lines between its name
/// and its permissions.
fn merge_workflow(triggers: &str, jobs: &[(&str, &str)]) -> String {
    let mut workflow = format!("name: merge\non:\n{triggers}permissions: {{}}\njobs:\n");
    for (name, lines) in jobs {
        workflow.push_str(&format!(
            "  {name}:\n{lines}    permissions: {{}}\n    runs-on: ubuntu-24.04\n    steps: [{{run: 'true'}}]\n"
        ));
    }
    workflow
}

const WATCHED: &str = "  workflow_run:\n    workflows: [ci]\n    types: [completed]\n  schedule: [{cron: '17 6 * * *'}]\n";

/// The C-MERGE-SKIPPED findings as job name and printed replacement, if any.
fn merge_skips(repo: &Repository) -> Vec<(String, Option<String>)> {
    repo.findings()
        .into_iter()
        .filter(|finding| finding.rule == Rule::MergeSkipped)
        .map(|finding| {
            assert_eq!(finding.severity, Severity::Warning);
            assert_eq!(finding.path, MERGE_PATH);
            assert_eq!(finding.line, 1);
            if let Some(rest) = finding.message.strip_prefix("Set the if condition of job ") {
                let (job, rest) = rest.split_once(" to ").unwrap();
                let replacement = rest
                    .strip_suffix(" so a skipped watched run, such as CI for a draft pull request, starts no runner")
                    .unwrap();
                (job.to_owned(), Some(replacement.to_owned()))
            } else {
                let job = finding
                    .message
                    .strip_prefix("Write the if condition of job ")
                    .and_then(|rest| rest.split_once(' '))
                    .unwrap()
                    .0;
                assert_eq!(
                    finding.message,
                    format!("Write the if condition of job {job} as an expression that excludes a watched run that concluded skipped, such as CI for a draft pull request, so it starts no runner")
                );
                (job.to_owned(), None)
            }
        })
        .collect()
}

/// The findings for one merge job with the given `if:` value, written as raw YAML.
fn merge_skips_for(repo: &Repository, condition: &str) -> Vec<(String, Option<String>)> {
    repo.write(
        MERGE_PATH,
        merge_workflow(WATCHED, &[("merge", &format!("    if: {condition}\n"))]),
    );
    merge_skips(repo)
}

#[test]
fn r_check_recognises_merge_skip_guards_by_structure() {
    let repo = Repository::new();
    for guarded in [
        format!("\"{GUARD}\""),
        "\"github.event.workflow_run.conclusion!='skipped'\"".to_owned(),
        "\"'skipped' != github.event.workflow_run.conclusion\"".to_owned(),
        "\"github.event.workflow_run.conclusion == 'success'\"".to_owned(),
        format!("\"${{{{ {EVENT_BRANCH} || ({GUARD}) }}}}\""),
        format!("\"{GUARD} || {EVENT_BRANCH}\""),
        format!("\"(({EVENT_BRANCH}) || {GUARD} && github.actor != 'robot')\""),
        format!("\"github.repository_owner == 'example' && ({EVENT_BRANCH} || {GUARD})\""),
        format!(">-\n      {EVENT_BRANCH} ||\n      (github.actor != 'robot' &&\n      {GUARD})"),
        "false".to_owned(),
    ] {
        assert_eq!(merge_skips_for(&repo, &guarded), [], "{guarded}");
    }
}

#[test]
fn r_check_reports_merge_skip_conditions_it_does_not_recognise() {
    let repo = Repository::new();
    let cases = [
        // No condition, or a literal true.
        ("true", format!("{EVENT_BRANCH} || {GUARD}")),
        // A further branch after the guarded one still starts for a skipped run.
        (
            &*format!("\"{EVENT_BRANCH} || {GUARD} || github.actor == 'robot'\""),
            format!("{EVENT_BRANCH} || ({GUARD} && ({GUARD} || github.actor == 'robot'))"),
        ),
        (
            &*format!("\"{EVENT_BRANCH} || !({GUARD})\""),
            format!("{EVENT_BRANCH} || ({GUARD} && !({GUARD}))"),
        ),
        (
            &*format!("\"{EVENT_BRANCH} || (github.actor == 'a' || github.actor == 'b')\""),
            format!("{EVENT_BRANCH} || ({GUARD} && (github.actor == 'a' || github.actor == 'b'))"),
        ),
        (
            &*format!("\"{GUARD} || github.event_name == 'schedule'\""),
            format!("({EVENT_BRANCH} || {GUARD}) && ({GUARD} || github.event_name == 'schedule')"),
        ),
        (
            "\"github.event.workflow_run.conclusion != 'skipped ' && (github.actor  ==  'robot')\"",
            format!(
                "({EVENT_BRANCH} || {GUARD}) && (github.event.workflow_run.conclusion != 'skipped ' && (github.actor == 'robot'))"
            ),
        ),
    ];
    for (condition, expected) in cases {
        assert_eq!(
            merge_skips_for(&repo, condition),
            [("merge".to_owned(), Some(expected.clone()))],
            "{condition}"
        );
        // The printed condition is itself recognised.
        assert_eq!(
            merge_skips_for(&repo, &format!(">-\n      {expected}")),
            [],
            "{expected}"
        );
    }
    // A condition that is neither a boolean nor a readable expression gets no replacement.
    for condition in [
        "1",
        "[true]",
        "\"github.actor ~ 'robot'\"",
        "\"(github.actor\"",
    ] {
        assert_eq!(
            merge_skips_for(&repo, condition),
            [("merge".to_owned(), None)],
            "{condition}"
        );
    }
}

#[test]
fn r_check_merge_skip_followers_inherit_only_without_status_functions() {
    let repo = Repository::new();
    let guarded = format!("    if: \"{EVENT_BRANCH} || {GUARD}\"\n");
    let follower = |needs: &str, condition: &str| {
        repo.write(
            MERGE_PATH,
            merge_workflow(
                WATCHED,
                &[
                    ("merge", &guarded),
                    ("open", ""),
                    ("report", &format!("    needs: {needs}\n{condition}")),
                ],
            ),
        );
        merge_skips(&repo)
            .into_iter()
            .map(|(job, _)| job)
            .collect::<Vec<_>>()
    };
    for condition in [
        "",
        "    if: success()\n",
        "    if: github.actor != 'robot'\n",
    ] {
        assert_eq!(follower("merge", condition), ["open"], "{condition}");
        assert_eq!(
            follower("[open, merge]", condition),
            ["open"],
            "{condition}"
        );
    }
    for condition in [
        "    if: always()\n",
        "    if: always ()\n",
        "    if: failure()\n",
        "    if: cancelled()\n",
        "    if: ${{ !cancelled() }}\n",
        "    if: 1\n",
    ] {
        assert_eq!(
            follower("merge", condition),
            ["open", "report"],
            "{condition}"
        );
    }
    // A follower of an unguarded job is reported with it.
    assert_eq!(follower("open", ""), ["open", "report"]);
    assert_eq!(follower("[open]", ""), ["open", "report"]);
    // A follower of a disabled job never starts either.
    repo.write(
        MERGE_PATH,
        merge_workflow(
            WATCHED,
            &[
                ("disabled", "    if: false\n"),
                ("report", "    needs: disabled\n"),
            ],
        ),
    );
    assert_eq!(merge_skips(&repo), []);
}

#[test]
fn r_check_merge_skips_cover_reusable_jobs_and_only_watched_runs() {
    let repo = Repository::new();
    let reusable = |condition: &str| {
        format!(
            "name: merge\non:\n{WATCHED}permissions: {{}}\njobs:\n  call:\n{condition}    permissions: {{}}\n    uses: ./.github/workflows/reusable.yml\n"
        )
    };
    repo.write(MERGE_PATH, reusable(""));
    assert_eq!(
        merge_skips(&repo),
        [(
            "call".to_owned(),
            Some(format!("{EVENT_BRANCH} || {GUARD}"))
        )]
    );
    repo.write(MERGE_PATH, reusable(&format!("    if: \"{GUARD}\"\n")));
    assert_eq!(merge_skips(&repo), []);

    // Without a workflow_run trigger no skipped run can start a job.
    repo.write(
        MERGE_PATH,
        merge_workflow(
            "  schedule: [{cron: '17 6 * * *'}]\n  workflow_dispatch:\n",
            &[("merge", "")],
        ),
    );
    assert_eq!(merge_skips(&repo), []);
}

#[test]
fn r_check_exempts_merge_skips_for_one_job() {
    let repo = Repository::new();
    repo.write(
        "akros.toml",
        r#"version = 1
stack = "rust-cli"
[[check.allow]]
rule = "C-MERGE-SKIPPED"
path = ".github/workflows/merge.yml"
job = "nightly"
reason = "Starts only on schedule, never for a workflow run."
"#,
    );
    repo.write(
        MERGE_PATH,
        merge_workflow(
            WATCHED,
            &[
                ("nightly", "    if: github.event_name == 'schedule'\n"),
                ("merge", "    if: github.event_name == 'schedule'\n"),
            ],
        ),
    );
    assert_eq!(
        merge_skips(&repo),
        [(
            "merge".to_owned(),
            Some(format!(
                "({EVENT_BRANCH} || {GUARD}) && (github.event_name == 'schedule')"
            ))
        )]
    );
}

#[test]
fn r_check_requires_verification_the_robot_can_dispatch_after_deploy() {
    let repo = Repository::new();
    let path = ".github/workflows/verify-production.yml";
    let verify = |trigger: &str, wait: &str| {
        format!(
            "on:\n  workflow_run:\n    workflows: [Deploy]\n    types: [completed]\n  {trigger}\n\
             permissions: {{}}\njobs:\n  production:\n    runs-on: ubuntu-24.04\n    \
             permissions: {{contents: read, actions: read}}\n    steps:\n      - run: {wait}\n"
        )
    };
    let wait = "gh api repos/$R/actions/workflows/deploy.yml/runs?head_sha=$source_sha";
    let dispatch = "workflow_dispatch:\n    inputs: {source: {type: string}}";
    repo.write(path, verify(dispatch, wait));
    let findings = repo.findings();
    assert!(findings.is_empty(), "{findings:?}");

    repo.write(path, verify("workflow_dispatch:", wait));
    assert!(
        repo.findings()
            .iter()
            .any(|finding| finding.rule == Rule::Dispatch)
    );

    repo.write(path, verify(dispatch, "echo verify"));
    assert!(
        repo.findings()
            .iter()
            .any(|finding| finding.rule == Rule::Structure)
    );
}

#[test]
fn managed_stack_rejects_coordinated_sdk_and_lock_drift() {
    let repo = Repository::new();
    repo.write(
        "akros.toml",
        "version = 1\nstack = \"rust-cli\"\nstack_version = 1\n",
    );
    let tasks = MISE.replace(
        "depends = [\"test:lint\", \"test:unit\", \"test:security\"]",
        "run = \"akros stack test\"",
    );
    for version in ["1.94.0", "1.93.0"] {
        repo.write(
            "mise.toml",
            tasks.replace("[tools]", &format!("[tools]\nrust = \"{version}\"")),
        );
        repo.write(
            "mise.lock",
            format!("{LOCK}\n[[tools.rust]]\nversion = \"{version}\"\n"),
        );
        let findings = repo.findings();
        let report = akros_check::inspect(Some(&repo.0), "v0.4.0", "");
        assert_eq!(
            report["tools"]["rust"]["declared"],
            serde_json::json!([version])
        );
        assert_eq!(
            report["tools"]["rust"]["locked"],
            serde_json::json!([version])
        );
        assert_eq!(
            report["evaluator"]["matches_action_pin"],
            serde_json::Value::Null
        );
        assert_eq!(
            report["findings"],
            serde_json::json!(findings.iter().map(Finding::json).collect::<Vec<_>>())
        );
        if version == "1.94.0" {
            assert!(findings.is_empty(), "{findings:#?}");
            assert_eq!(report["ok"], true);
            assert_eq!(
                akros_check::test_plan(&repo.0).unwrap(),
                ["test:lint", "test:unit", "test:security"]
            );
        } else {
            assert_eq!(report["ok"], false);
            assert_eq!(report["tests"], serde_json::Value::Null);
            assert!(
                findings
                    .iter()
                    .any(|f| f.severity == Severity::Error && f.message.contains("Pin rust"))
            );
            assert!(akros_check::test_plan(&repo.0).is_err());
        }
    }
}

#[test]
fn explicit_sdk_and_custom_tool_requirements_report_all_mismatches() {
    let repo = Repository::new();
    repo.write(
        "akros.toml",
        "version = 1\nstack = 'rust-cli'\ncomponents = ['node', 'bun', 'godot']\n\
         [tool_versions]\n'ubi:example/tool' = '2.4.6'\n",
    );
    let mise = format!(
        "{}\n[env]\nGODOT_VERSION = '4.7.2'\n",
        MISE.replace(
            "[tools]",
            "[tools]\nnode = '24.17.0'\n'ubi:example/tool' = '2.4.6'"
        ),
    );
    repo.write("mise.toml", &mise);
    repo.write(
        "mise.lock",
        format!("{LOCK}\n[[tools.node]]\nversion = '24.17.0'\n"),
    );
    let report = akros_check::inspect(Some(&repo.0), "v0.4.0", "");
    assert_eq!(report["ok"], false);
    let tools = &report["tools"];
    assert_eq!(tools["node"]["expected"], serde_json::json!(["24.18.1"]));
    assert_eq!(tools["bun"]["expected"], serde_json::json!(["1.4.1"]));
    assert_eq!(tools["bun"]["declared"], serde_json::json!([]));
    assert_eq!(tools["bun"]["locked"], serde_json::json!([]));
    assert_eq!(tools["godot"]["expected"], serde_json::json!(["4.7.2"]));
    assert_eq!(tools["godot"]["source"], "mise.toml:env.GODOT_VERSION");
    assert_eq!(
        tools["ubi:example/tool"]["expected"],
        serde_json::json!(["2.4.6"])
    );
    assert!(tools["rust"].is_null());
    let findings = repo.findings();
    for name in ["node", "bun", "ubi:example/tool"] {
        assert!(
            findings.iter().any(|finding| {
                finding.severity == Severity::Error
                    && finding.message.starts_with(&format!("Pin {name}"))
            }),
            "{findings:?}"
        );
    }

    repo.write(
        "mise.toml",
        mise.replace("node = '24.17.0'", "node = '24.18.1'\nbun = '1.4.1'"),
    );
    repo.write(
        "mise.lock",
        format!(
            "{LOCK}\n[[tools.node]]\nversion = '24.18.1'\n[[tools.bun]]\nversion = '1.4.1'\n\
             [[tools.'ubi:example/tool']]\nversion = '2.4.6'\n"
        ),
    );
    assert!(repo.findings().is_empty(), "{:?}", repo.findings());
}

#[test]
fn managed_stack_requires_its_caller_and_includes_optional_groups() {
    let repo = Repository::new();
    repo.write(
        "akros.toml",
        "version = 1\nstack = \"godot-game\"\nstack_version = 1\n",
    );
    let tasks =
        format!("{MISE}\n[env]\nGODOT_VERSION = '4.7.2'\n[tasks.'test:e2e']\nrun = 'run-suite'\n");
    repo.write("mise.toml", &tasks);
    assert!(akros_check::test_plan(&repo.0).is_err());
    let managed = tasks.replace(
        "depends = [\"test:lint\", \"test:unit\", \"test:security\"]",
        "run = 'akros stack test'",
    );
    repo.write("mise.toml", &managed);
    assert_eq!(
        akros_check::test_plan(&repo.0).unwrap(),
        ["test:lint", "test:unit", "test:security", "test:e2e"]
    );
    repo.write("mise.toml", managed.replace("4.7.2", "4.7.1"));
    assert!(akros_check::test_plan(&repo.0).is_err());
    repo.write("mise.toml", managed.replace("test:security", "test:other"));
    assert!(akros_check::test_plan(&repo.0).is_err());
}

#[test]
fn managed_groups_allow_explicit_endpoints_without_omitting_other_tasks() {
    let repo = Repository::new();
    let config = "version = 1\nstack = 'rust-cli'\nstack_version = 1\n[test_order]\n";
    let tasks = MISE
        .replace(
            "depends = [\"test:lint\", \"test:unit\", \"test:security\"]",
            "run = 'akros stack test'",
        )
        .replace("[tools]", "[tools]\nrust = '1.94.0'");
    repo.write(
        "mise.toml",
        format!(
            "{tasks}\n[tasks.'test:extra']\nrun = 'extra'\n[tasks.'test:more']\nrun = 'more'\n"
        ),
    );
    repo.write(
        "mise.lock",
        format!("{LOCK}\n[[tools.rust]]\nversion = '1.94.0'\n"),
    );
    let write = |order: &str| repo.write("akros.toml", format!("{config}{order}\n"));
    write("first = ['test:more', 'test:extra']\nlast = ['test:security', 'test:lint']");
    let report = akros_check::inspect(Some(&repo.0), "v0.4.0", &"f".repeat(40));
    assert_eq!(
        report["tests"],
        serde_json::json!(akros_check::test_plan(&repo.0).unwrap())
    );
    assert_eq!(
        report["commands"]["test:extra"],
        serde_json::json!(["mise", "run", "test:extra"])
    );
    assert_eq!(report["stack"]["delivery"], serde_json::Value::Null);
    assert_eq!(report["evaluator"]["matches_action_pin"], false);
    assert_eq!(
        akros_check::test_plan(&repo.0).unwrap(),
        [
            "test:more",
            "test:extra",
            "test:unit",
            "test:security",
            "test:lint"
        ]
    );
    write("first = ['test:unit']");
    assert_eq!(
        akros_check::test_plan(&repo.0).unwrap(),
        [
            "test:unit",
            "test:lint",
            "test:security",
            "test:extra",
            "test:more"
        ]
    );
    for order in [
        "first = ['test:absent']",
        "last = ['test:unit','test:unit']",
        "first = ['test:lint']\nlast = ['test:lint']",
        "first = ['setup']",
    ] {
        write(order);
        assert!(akros_check::test_plan(&repo.0).is_err());
        assert!(
            repo.findings()
                .iter()
                .any(|f| f.severity == Severity::Error && f.message.contains("test_order"))
        );
    }
    assert!(
        akros_config::Config::parse("version = 1\nstack = 'rust-cli'\n[test_order]\n").is_err()
    );
}
