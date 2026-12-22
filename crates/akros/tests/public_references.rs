use akros_config::sha256;
use regex::bytes::Regex;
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
    let patterns = reference_patterns();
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
    let event_name = env::var("GITHUB_EVENT_NAME").ok();
    let event = env::var_os("GITHUB_EVENT_PATH")
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let checkout = Checkout {
        head: head.trim(),
        event_name: event_name.as_deref(),
        event: event.as_ref(),
    };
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
        let parent_list: Vec<_> = fields
            .next()
            .unwrap_or_default()
            .split_ascii_whitespace()
            .collect();
        let parents = parent_list.len();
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
        let verified_dependabot = verified_dependabot(revision, author, committer, parents, || {
            github_commit(revision)
        });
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
        inspect_commit(
            revision,
            prose,
            &diff,
            verified_dependabot,
            &patterns,
            &private,
            &mut violations,
        );
        if revision != HISTORICAL_EXCEPTION {
            let synthetic_pull_merge = checkout.head == revision
                && parents == 2
                && checkout.event_name == Some("pull_request")
                && author == GITHUB_EMAIL
                && committer == GITHUB_EMAIL;
            if !synthetic_pull_merge
                && !verified_dependabot
                && !dependabot_pull_merge(
                    revision,
                    author,
                    committer,
                    &parent_list,
                    &checkout,
                    || github_commit(revision),
                )
                && (author != OWNER_EMAIL || !matches!(committer, OWNER_EMAIL | GITHUB_EMAIL))
            {
                violations.push(format!("{revision} must use the approved noreply identity"));
            }
        }
    }
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

fn reference_patterns() -> [Regex; 3] {
    let repository = "([a-z0-9][a-z0-9-]*/[a-z0-9_.-]+)";
    [
        format!(r"(?i)(?:api\.github\.com/repos/|github\.com[/:]|\b(?:github|aqua):){repository}"),
        format!(r#"(?im)^\s*(?:-\s*)?uses:\s*['"]?{repository}(?:/[^@\s]+)?@"#),
        r"(?i)\b((?:nicodes|aviorstudio|anser-web|astrylogical|bouldergamedev|kiwidating)/[a-z0-9_.-]+)".to_owned(),
    ]
    .map(|pattern| Regex::new(&pattern).unwrap())
}

/// Checks one commit's message prose and added lines. Dependabot's message links the upstream
/// project, so a verified Dependabot commit skips only the allowlist on that prose. Private
/// identifiers are still rejected there, and every added line is checked.
///
/// Residual: whoever squash-merges a Dependabot pull request can edit the squash message, and the
/// messages of any commits a person added to that branch are folded into it. That text is exempt
/// from the allowlist on main, so a reference outside the allowlist there goes undetected. The
/// private identifier check still applies to it.
fn inspect_commit(
    revision: &str,
    prose: &[u8],
    diff: &[u8],
    verified_dependabot: bool,
    patterns: &[Regex],
    private: &BTreeSet<&str>,
    violations: &mut Vec<String>,
) {
    let message_patterns = if verified_dependabot { &[] } else { patterns };
    let location = format!("{revision} message");
    inspect(&location, prose, message_patterns, private, violations);
    for line in diff.split(|byte| *byte == b'\n') {
        if line.starts_with(b"+") && !line.starts_with(b"+++") {
            inspect(
                &format!("{revision} additions"),
                &line[1..],
                patterns,
                private,
                violations,
            );
        }
    }
}

/// Decides whether a commit is Dependabot's own, from local facts and the GitHub commit API
/// response (None when the lookup failed, which fails closed). The lookup runs only once the local
/// facts match.
///
/// GitHub derives the reported `author.login` and `committer.login` from the same two emails that
/// are checked locally, so they add no independent evidence. The safety rests on the signature:
/// verified with reason valid means GitHub itself signed this exact commit carrying Dependabot's
/// author email. GitHub does that for Dependabot's own commits and for squash merges of a pull
/// request Dependabot opened. Merge commits are authored by the person merging and are checked as
/// theirs, while the Dependabot commit they bring in qualifies on its own.
///
/// Merge Dependabot pull requests with a squash or a merge commit, never with a rebase merge.
/// GitHub re-commits rebased commits as the person merging and does not sign them, so they fail
/// both the message and identity checks on main, and stay in the history every later run reads.
fn verified_dependabot(
    revision: &str,
    author: &str,
    committer: &str,
    parents: usize,
    commit: impl FnOnce() -> Option<Value>,
) -> bool {
    parents == 1
        && author == DEPENDABOT_EMAIL
        && committer == GITHUB_EMAIL
        && commit().is_some_and(|response| {
            response["sha"] == revision
                && response["author"]["login"] == "dependabot[bot]"
                && response["committer"]["login"] == "web-flow"
                && response["commit"]["author"]["email"] == DEPENDABOT_EMAIL
                && response["commit"]["committer"]["email"] == GITHUB_EMAIL
                && response["commit"]["verification"]["verified"] == true
                && response["commit"]["verification"]["reason"] == "valid"
        })
}

/// What Actions checked out: the head revision, the event name and the event payload (None when
/// absent or unreadable).
struct Checkout<'a> {
    head: &'a str,
    event_name: Option<&'a str>,
    event: Option<&'a Value>,
}

/// Decides whether a commit is the merge commit GitHub builds to test a pull request Dependabot
/// opened. GitHub authors that commit with the pull request author's email, so for Dependabot it
/// carries Dependabot's email and fits neither the owner rule nor `verified_dependabot`.
///
/// It qualifies only as the checked-out head of a `pull_request` run, with exactly two parents,
/// whose second parent is the pull request head in the event payload, on a pull request the
/// payload says Dependabot opened, and only when the commit API confirms GitHub signed this exact
/// commit with Dependabot's author email. The lookup runs only once the local facts match, and a
/// failed lookup or missing field fails closed. Its message gets no allowlist relaxation and its
/// first-parent diff, the whole pull request, is checked like any other.
fn dependabot_pull_merge(
    revision: &str,
    author: &str,
    committer: &str,
    parents: &[&str],
    checkout: &Checkout,
    commit: impl FnOnce() -> Option<Value>,
) -> bool {
    let ([_, pull_head], Some(event)) = (parents, checkout.event) else {
        return false;
    };
    checkout.head == revision
        && checkout.event_name == Some("pull_request")
        && author == DEPENDABOT_EMAIL
        && committer == GITHUB_EMAIL
        && event["pull_request"]["user"]["login"] == "dependabot[bot]"
        && event["pull_request"]["head"]["sha"] == *pull_head
        && commit().is_some_and(|response| {
            response["sha"] == revision
                && response["author"]["login"] == "dependabot[bot]"
                && response["committer"]["login"] == "web-flow"
                && response["commit"]["author"]["email"] == DEPENDABOT_EMAIL
                && response["commit"]["committer"]["email"] == GITHUB_EMAIL
                && response["commit"]["verification"]["verified"] == true
                && response["commit"]["verification"]["reason"] == "valid"
        })
}

fn github_commit(revision: &str) -> Option<Value> {
    Gh.request(
        "GET",
        &format!("repos/nicodes/akros/commits/{revision}"),
        None,
    )
    .ok()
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
            .any(|word| private.contains(sha256::digest(word.to_ascii_lowercase()).as_str()))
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
use serde_json::{Value, json};

mod commit_policy {
    use super::*;

    const REVISION: &str = "0000000000000000000000000000000000000001";

    fn upstream(path: &str) -> String {
        // Built at run time so this source file holds no reference outside the allowlist.
        format!("https://github.com/{}/{path}", "example-org")
    }

    fn violations(prose: &str, diff: &str, verified_dependabot: bool) -> Vec<String> {
        let secret = sha256::digest(b"quokkaharbor".as_slice());
        let private = BTreeSet::from([secret.as_str()]);
        let mut violations = Vec::new();
        inspect_commit(
            REVISION,
            prose.as_bytes(),
            diff.as_bytes(),
            verified_dependabot,
            &reference_patterns(),
            &private,
            &mut violations,
        );
        violations
    }

    fn dependabot_message() -> String {
        format!(
            "Bump example-crate from 1.0.0 to 1.0.1\n\nBumps [example-crate]({}).\n- [Release notes]({})\n- [Commits]({})\n",
            upstream("example-crate"),
            upstream("example-crate/releases"),
            upstream("example-crate/compare/v1.0.0...v1.0.1"),
        )
    }

    const LOCK_DIFF: &str = "+++ b/Cargo.lock\n+version = \"1.0.1\"\n";

    #[test]
    fn verified_dependabot_message_may_link_upstream() {
        assert_eq!(
            violations(&dependabot_message(), LOCK_DIFF, true),
            Vec::<String>::new()
        );
    }

    #[test]
    fn unverified_message_with_upstream_links_fails() {
        assert_eq!(
            violations(&dependabot_message(), LOCK_DIFF, false),
            [format!(
                "{REVISION} message contains a repository reference outside the public allowlist"
            )]
        );
    }

    #[test]
    fn verified_dependabot_message_with_private_identifier_fails() {
        let prose = format!("{}\nSee quokkaharbor.\n", dependabot_message());
        assert_eq!(
            violations(&prose, LOCK_DIFF, true),
            [format!("{REVISION} message contains a private identifier")]
        );
    }

    #[test]
    fn verified_dependabot_additions_are_still_checked() {
        let diff = format!(
            "{LOCK_DIFF}+source = \"git+{}\"\n",
            upstream("example-crate")
        );
        assert_eq!(
            violations(&dependabot_message(), &diff, true),
            [format!(
                "{REVISION} additions contains a repository reference outside the public allowlist"
            )]
        );
    }
}

mod dependabot_identity {
    use super::*;

    const REVISION: &str = "0000000000000000000000000000000000000002";

    fn signed() -> Value {
        json!({
            "sha": REVISION,
            "author": {"login": "dependabot[bot]"},
            "committer": {"login": "web-flow"},
            "commit": {
                "author": {"email": DEPENDABOT_EMAIL},
                "committer": {"email": GITHUB_EMAIL},
                "verification": {"verified": true, "reason": "valid"},
            },
        })
    }

    fn decide(author: &str, committer: &str, parents: usize, response: Option<Value>) -> bool {
        verified_dependabot(REVISION, author, committer, parents, || response)
    }

    #[test]
    fn signed_dependabot_commit_is_verified() {
        assert!(decide(DEPENDABOT_EMAIL, GITHUB_EMAIL, 1, Some(signed())));
    }

    #[test]
    fn local_facts_must_match_before_the_lookup() {
        let unreachable = || -> Option<Value> { panic!("looked up a commit that cannot qualify") };
        for (author, committer, parents) in [
            (DEPENDABOT_EMAIL, GITHUB_EMAIL, 0),
            (DEPENDABOT_EMAIL, GITHUB_EMAIL, 2),
            (OWNER_EMAIL, GITHUB_EMAIL, 1),
            (DEPENDABOT_EMAIL, OWNER_EMAIL, 1),
            (DEPENDABOT_EMAIL, DEPENDABOT_EMAIL, 1),
        ] {
            assert!(
                !verified_dependabot(REVISION, author, committer, parents, unreachable),
                "{author} {committer} {parents}"
            );
        }
    }

    #[test]
    fn failed_lookup_fails_closed() {
        assert!(!decide(DEPENDABOT_EMAIL, GITHUB_EMAIL, 1, None));
    }

    #[test]
    fn every_response_field_is_required() {
        for (pointer, value) in [
            ("/sha", json!("0000000000000000000000000000000000000003")),
            ("/author/login", json!("nicodes")),
            ("/committer/login", json!("nicodes")),
            ("/commit/author/email", json!(OWNER_EMAIL)),
            ("/commit/committer/email", json!(OWNER_EMAIL)),
            ("/commit/verification/verified", json!(false)),
            ("/commit/verification/reason", json!("unsigned")),
            ("/commit/verification/reason", json!("unknown_key")),
        ] {
            let mut response = signed();
            *response.pointer_mut(pointer).unwrap() = value;
            assert!(
                !decide(DEPENDABOT_EMAIL, GITHUB_EMAIL, 1, Some(response)),
                "{pointer}"
            );
        }
        let mut response = signed();
        response["commit"]
            .as_object_mut()
            .unwrap()
            .remove("verification");
        assert!(!decide(DEPENDABOT_EMAIL, GITHUB_EMAIL, 1, Some(response)));
    }
}

mod dependabot_pull_merge {
    use super::*;

    const MERGE: &str = "0000000000000000000000000000000000000004";
    const BASE: &str = "0000000000000000000000000000000000000005";
    const PULL_HEAD: &str = "0000000000000000000000000000000000000006";
    const OTHER: &str = "0000000000000000000000000000000000000007";

    fn signed() -> Value {
        json!({
            "sha": MERGE,
            "author": {"login": "dependabot[bot]"},
            "committer": {"login": "web-flow"},
            "commit": {
                "author": {"email": DEPENDABOT_EMAIL},
                "committer": {"email": GITHUB_EMAIL},
                "verification": {"verified": true, "reason": "valid"},
            },
        })
    }

    fn opened() -> Value {
        json!({
            "pull_request": {
                "user": {"login": "dependabot[bot]"},
                "head": {"sha": PULL_HEAD},
            },
        })
    }

    struct Case {
        revision: &'static str,
        head: &'static str,
        event_name: Option<&'static str>,
        event: Option<Value>,
        author: &'static str,
        committer: &'static str,
        parents: Vec<&'static str>,
    }

    type Change = fn(&mut Case);

    fn qualifying() -> Case {
        Case {
            revision: MERGE,
            head: MERGE,
            event_name: Some("pull_request"),
            event: Some(opened()),
            author: DEPENDABOT_EMAIL,
            committer: GITHUB_EMAIL,
            parents: vec![BASE, PULL_HEAD],
        }
    }

    fn decide(case: &Case, commit: impl FnOnce() -> Option<Value>) -> bool {
        let checkout = Checkout {
            head: case.head,
            event_name: case.event_name,
            event: case.event.as_ref(),
        };
        dependabot_pull_merge(
            case.revision,
            case.author,
            case.committer,
            &case.parents,
            &checkout,
            commit,
        )
    }

    #[test]
    fn signed_merge_of_a_dependabot_pull_request_qualifies() {
        assert!(decide(&qualifying(), || Some(signed())));
    }

    #[test]
    fn local_facts_must_match_before_the_lookup() {
        let unreachable = || -> Option<Value> { panic!("looked up a commit that cannot qualify") };
        let cases: [(&str, Change); 17] = [
            ("not the checked-out head", |case| case.head = OTHER),
            ("push event", |case| case.event_name = Some("push")),
            ("merge group event", |case| {
                case.event_name = Some("merge_group")
            }),
            ("target event", |case| {
                case.event_name = Some("pull_request_target")
            }),
            ("no event", |case| case.event_name = None),
            ("one parent", |case| case.parents = vec![PULL_HEAD]),
            ("three parents", |case| {
                case.parents = vec![BASE, PULL_HEAD, OTHER]
            }),
            ("no parents", |case| case.parents = vec![]),
            ("owner author", |case| case.author = OWNER_EMAIL),
            ("GitHub author", |case| case.author = GITHUB_EMAIL),
            ("Dependabot committer", |case| {
                case.committer = DEPENDABOT_EMAIL
            }),
            ("swapped", |case| {
                (case.author, case.committer) = (GITHUB_EMAIL, DEPENDABOT_EMAIL)
            }),
            ("no payload", |case| case.event = None),
            ("opened by someone else", |case| {
                case.event.as_mut().unwrap()["pull_request"]["user"]["login"] = json!("nicodes")
            }),
            ("opener missing", |case| {
                case.event.as_mut().unwrap()["pull_request"]
                    .as_object_mut()
                    .unwrap()
                    .remove("user");
            }),
            ("second parent is not the pull request head", |case| {
                case.parents = vec![BASE, OTHER]
            }),
            ("first parent is the pull request head", |case| {
                case.parents = vec![PULL_HEAD, BASE]
            }),
        ];
        for (name, change) in cases {
            let mut case = qualifying();
            change(&mut case);
            assert!(!decide(&case, unreachable), "{name}");
        }
    }

    #[test]
    fn failed_lookup_fails_closed() {
        assert!(!decide(&qualifying(), || None));
    }

    #[test]
    fn every_response_field_is_required() {
        for (pointer, value) in [
            ("/sha", json!(OTHER)),
            ("/author/login", json!("nicodes")),
            ("/committer/login", json!("nicodes")),
            ("/commit/author/email", json!(OWNER_EMAIL)),
            ("/commit/committer/email", json!(OWNER_EMAIL)),
            ("/commit/verification/verified", json!(false)),
            ("/commit/verification/verified", json!("true")),
            ("/commit/verification/reason", json!("unsigned")),
            ("/commit/verification/reason", json!("unknown_key")),
        ] {
            let mut response = signed();
            *response.pointer_mut(pointer).unwrap() = value;
            assert!(!decide(&qualifying(), || Some(response)), "{pointer}");
        }
        for pointer in [
            "/sha",
            "/author",
            "/committer",
            "/commit/author",
            "/commit/committer",
            "/commit/verification",
            "/commit/verification/verified",
            "/commit/verification/reason",
        ] {
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            let mut response = signed();
            response
                .pointer_mut(parent)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(key);
            assert!(!decide(&qualifying(), || Some(response)), "{pointer}");
        }
    }
}
