use regex::bytes::Regex;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;

const OWNER_EMAIL: &str = "35477151+nicodes@users.noreply.github.com";
const GITHUB_EMAIL: &str = "noreply@github.com";
const DEPENDABOT_EMAIL: &str = "49699333+dependabot[bot]@users.noreply.github.com";
const HISTORICAL_EXCEPTION: &str = "5efa758e48d6769c3d1bdf177e880b6a49a95dc8";
const PUBLIC: &[&str] = &[
    "actions/attest",
    "actions/cache",
    "actions/checkout",
    "actions/download-artifact",
    "actions/setup-python",
    "actions/upload-artifact",
    "aviorstudio/gdam-actions",
    "embarkstudios/cargo-deny",
    "gitleaks/gitleaks",
    "godotengine/godot",
    "godotengine/godot-builds",
    "jdx/mise-action",
    "koalaman/shellcheck",
    "nicodes/akros",
    "nicodes/cookbook",
    "nicodes/komizo",
    "nicodes/komizo-actions",
    "nicodes/tools",
    "rhysd/actionlint",
    "rust-lang/crates.io-index",
    "rustsec/rustsec",
];

#[test]
fn repository_references_and_commit_identities_meet_the_public_policy() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let repository = "([a-z0-9][a-z0-9-]*/[a-z0-9_.-]+)";
    let patterns = [
        format!(r"(?i)(?:api\.github\.com/repos/|github\.com[/:]|\b(?:github|aqua):){repository}"),
        format!(r#"(?im)^\s*(?:-\s*)?uses:\s*['"]?{repository}(?:/[^@\s]+)?@"#),
        r"(?i)\b((?:nicodes|aviorstudio|anser-web|astrylogical|bouldergamedev|kiwidating)/[a-z0-9_.-]+)".to_owned(),
    ]
    .map(|pattern| Regex::new(&pattern).unwrap());
    let merge_header =
        Regex::new(r"^Merge pull request #[0-9]+ from nicodes/[a-zA-Z0-9_./-]+$").unwrap();
    let private_hashes = env::var("AKROS_PRIVATE_REFERENCE_SHA256").unwrap_or_default();
    let private: BTreeSet<_> = private_hashes.split_ascii_whitespace().collect();
    assert!(private.iter().all(|sha| valid_hex(sha, 64)));

    let files = git(
        &root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    );
    let mut violations = Vec::new();
    for path in files
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        let path = String::from_utf8_lossy(path);
        let absolute = root.join(path.as_ref());
        if absolute
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_file())
        {
            inspect(
                &path,
                &fs::read(absolute).unwrap(),
                &patterns,
                &private,
                &mut violations,
            );
        }
    }

    let base = env::var("AKROS_PUBLIC_BASE").unwrap_or_default();
    assert!(base.is_empty() || valid_hex(&base, 40));
    let range = if base.is_empty() || base == "0".repeat(40) {
        "HEAD".to_owned()
    } else {
        format!("{base}..HEAD")
    };
    let head = String::from_utf8(git(&root, &["rev-parse", "HEAD"])).unwrap();
    for revision in String::from_utf8(git(&root, &["rev-list", &range]))
        .unwrap()
        .lines()
    {
        let message = git(&root, &["show", "-s", "--format=%B", revision]);
        let raw = git(&root, &["show", "-s", "--format=%ae%n%ce%n%P", revision]);
        let identity = String::from_utf8(raw).unwrap();
        let mut fields = identity.lines();
        let author = fields.next().unwrap();
        let committer = fields.next().unwrap();
        let parents = fields
            .next()
            .unwrap_or_default()
            .split_ascii_whitespace()
            .count();
        let location = format!("{revision} message");
        let mut lines = message.splitn(2, |byte| *byte == b'\n');
        let prose = if let (Some(header), Some(body)) = (lines.next(), lines.next())
            && committer == GITHUB_EMAIL
            && parents == 2
            && merge_header.is_match(header)
        {
            inspect(&location, header, &[], &private, &mut violations);
            body
        } else {
            &message
        };
        inspect(&location, prose, &patterns, &private, &mut violations);
        let diff = git(
            &root,
            &[
                "show",
                "--format=",
                "--no-ext-diff",
                "--no-renames",
                "--diff-merges=first-parent",
                "-U0",
                revision,
            ],
        );
        for line in diff.split(|byte| *byte == b'\n') {
            if line.starts_with(b"+") && !line.starts_with(b"+++") {
                inspect(
                    &format!("{revision} additions"),
                    &line[1..],
                    &patterns,
                    &private,
                    &mut violations,
                );
            }
        }
        if revision != HISTORICAL_EXCEPTION {
            let synthetic_pull_merge = head.trim() == revision
                && parents == 2
                && env::var("GITHUB_EVENT_NAME").as_deref() == Ok("pull_request")
                && author == GITHUB_EMAIL
                && committer == GITHUB_EMAIL;
            let verified_dependabot = author == DEPENDABOT_EMAIL
                && committer == GITHUB_EMAIL
                && dependabot_signature(revision);
            if !synthetic_pull_merge
                && !verified_dependabot
                && (author != OWNER_EMAIL || !matches!(committer, OWNER_EMAIL | GITHUB_EMAIL))
            {
                violations.push(format!("{revision} must use the approved noreply identity"));
            }
        }
    }
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

fn dependabot_signature(revision: &str) -> bool {
    let path = format!("repos/nicodes/akros/commits/{revision}");
    Gh.request("GET", &path, None).is_ok_and(|response| {
        response["sha"] == revision
            && response["author"]["login"] == "dependabot[bot]"
            && response["committer"]["login"] == "web-flow"
            && response["commit"]["committer"]["email"] == GITHUB_EMAIL
            && response["commit"]["verification"]["verified"] == true
            && response["commit"]["verification"]["reason"] == "valid"
    })
}

fn inspect(
    source: &str,
    bytes: &[u8],
    patterns: &[Regex],
    private: &BTreeSet<&str>,
    violations: &mut Vec<String>,
) {
    if bytes.contains(&0) {
        return;
    }
    let references: BTreeSet<_> = patterns
        .iter()
        .flat_map(|pattern| pattern.captures_iter(bytes))
        .map(|capture| String::from_utf8_lossy(&capture[1]).to_ascii_lowercase())
        .collect();
    if references.iter().any(|reference| {
        !PUBLIC.contains(&reference.trim_end_matches('.').trim_end_matches(".git"))
    }) {
        violations.push(format!(
            "{source} contains a repository reference outside the public allowlist"
        ));
    }
    if !private.is_empty()
        && bytes
            .split(|byte| !byte.is_ascii_alphanumeric() && !matches!(byte, b'-' | b'_'))
            .filter(|word| !word.is_empty())
            .any(|word| {
                private
                    .contains(format!("{:x}", Sha256::digest(word.to_ascii_lowercase())).as_str())
            })
    {
        violations.push(format!("{source} contains a private identifier"));
    }
}

fn valid_hex(value: &str, width: usize) -> bool {
    value.len() == width
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {} failed", args[0]);
    output.stdout
}
use akros_merge::{Gh, GitHub};
