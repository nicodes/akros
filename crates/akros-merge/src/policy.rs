use crate::Dependency;
use akros_config::{ACTION, MergeMode, MergePolicy, PIN_PATH, Pin};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Debug, PartialEq, Eq)]
pub enum Tier {
    Routine,
    Akros(Pin),
    Review(&'static str),
}

#[derive(Debug, Deserialize)]
pub struct Change {
    pub filename: String,
    pub previous_filename: Option<String>,
    pub status: String,
    pub additions: u32,
    pub deletions: u32,
    pub patch: Option<String>,
}

pub fn classify(policy: &MergePolicy, updates: &[Dependency], changes: &[Change]) -> Tier {
    if updates.is_empty() || updates.len() > usize::from(policy.max_group_size) {
        return Tier::Review("Dependency group is empty or exceeds the reviewed limit");
    }
    if changes.is_empty() {
        return Tier::Review("No complete dependency diff was reported");
    }
    if let ([update], [change]) = (updates, changes)
        && update.dependency_name == ACTION
        && change.filename == PIN_PATH
        && let Some(pin) = exact_pin_change(change)
    {
        return match policy.akros.unwrap_or(policy.mode) {
            MergeMode::Auto => Tier::Akros(pin),
            MergeMode::Review => Tier::Review("Repository policy requires review of Akros updates"),
        };
    }
    if policy.mode == MergeMode::Review {
        return Tier::Review("Repository dependency policy requires review");
    }
    if changes.iter().any(|change| {
        protected(&change.filename) || change.previous_filename.as_deref().is_some_and(protected)
    }) {
        return Tier::Review("Dependency update changes a protected repository file");
    }
    let (Ok(managed), Ok(sensitive)) = (patterns(&policy.managed), patterns(&policy.sensitive))
    else {
        return Tier::Review("Dependency policy contains an invalid glob");
    };
    let mut identities = BTreeSet::new();
    for update in updates {
        let name = &update.dependency_name;
        if name.trim().is_empty() || !identities.insert(name) {
            return Tier::Review("Dependency metadata contains an empty or duplicate identity");
        }
        if managed.is_match(name) {
            return Tier::Review("Dependency requires coordinated adoption");
        }
        if sensitive_name(name) || sensitive.is_match(name) {
            return Tier::Review("Security-sensitive update requires review");
        }
        let version = update.dependency_version.as_deref().and_then(|value| {
            semver::Version::parse(value.strip_prefix('v').unwrap_or(value)).ok()
        });
        let Some(version) =
            version.filter(|version| version.pre.is_empty() && version.build.is_empty())
        else {
            return Tier::Review("Dependency version is unknown, a digest, or a prerelease");
        };
        match update.update_type.as_deref() {
            Some("version-update:semver-patch") => {}
            Some("version-update:semver-minor") if version.major > 0 => {}
            _ => {
                return Tier::Review(
                    "Dependency update is major, pre-1.0 minor, new, or unclassified",
                );
            }
        }
    }
    Tier::Routine
}

fn patterns(patterns: &[String]) -> Result<GlobSet, globset::Error> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(Glob::new(pattern)?);
    }
    builder.build()
}

fn sensitive_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["clerk", "pocketbase", "jsonwebtoken"]
        .iter()
        .any(|word| name.contains(word))
        || name.split(['/', '@', '-', '_']).any(|segment| {
            matches!(
                segment,
                "auth"
                    | "oauth"
                    | "oidc"
                    | "jwt"
                    | "jose"
                    | "crypto"
                    | "noble"
                    | "peculiar"
                    | "stablelib"
                    | "passport"
                    | "bcrypt"
                    | "scrypt"
                    | "argon2"
                    | "tweetnacl"
                    | "libsodium"
                    | "elliptic"
                    | "ed25519"
                    | "curve25519"
                    | "rsa"
                    | "openpgp"
                    | "sshpk"
                    | "pkijs"
                    | "firebase"
                    | "session"
                    | "sessions"
                    | "sqlx"
                    | "postgres"
                    | "postgresql"
                    | "pg"
                    | "diesel"
                    | "migration"
                    | "migrations"
            )
        })
        || name.contains("node-forge")
}

fn protected(path: &str) -> bool {
    path.starts_with(".github/")
        || path.starts_with(".akros/")
        || matches!(
            path,
            "akros.toml" | "mise.toml" | ".mise.toml" | "mise.lock" | "Makefile"
        )
}

fn exact_pin_change(change: &Change) -> Option<Pin> {
    if change.status != "modified"
        || change.previous_filename.is_some()
        || change.additions != 1
        || change.deletions != 1
    {
        return None;
    }
    let patch = change.patch.as_ref()?;
    let mut old = patch.lines().filter_map(|line| line.strip_prefix('-'));
    let mut new = patch.lines().filter_map(|line| line.strip_prefix('+'));
    let (Some(before), Some(after)) = (old.next(), new.next()) else {
        return None;
    };
    if old.next().is_some() || new.next().is_some() {
        return None;
    }
    let parse_line = |line: &str| {
        Pin::parse(&format!(
            "runs:\n  using: composite\n  steps:\n    {}\n",
            line.trim_start()
        ))
    };
    let (Ok(old), Ok(new)) = (parse_line(before), parse_line(after)) else {
        return None;
    };
    (old.sha() != new.sha()
        && old.tag() != new.tag()
        && before.replacen(old.sha(), new.sha(), 1).replacen(
            old.tag().as_str(),
            new.tag().as_str(),
            1,
        ) == after)
        .then_some(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(name: &str, version: &str, kind: &str) -> Dependency {
        Dependency {
            dependency_name: name.to_owned(),
            dependency_version: Some(version.to_owned()),
            update_type: Some(kind.to_owned()),
            dependency_type: None,
            dependency_group: None,
            dependency_group_name: None,
        }
    }

    fn change(path: &str) -> Change {
        Change {
            filename: path.to_owned(),
            previous_filename: None,
            status: "modified".to_owned(),
            additions: 1,
            deletions: 1,
            patch: None,
        }
    }

    #[test]
    fn r_merge_tier_reviews_every_dependency_and_protected_diff() {
        let policy = MergePolicy::default();
        let patch = "version-update:semver-patch";
        let minor = "version-update:semver-minor";
        assert_eq!(
            classify(
                &policy,
                &[update("example", "1.2.3", patch)],
                &[change("Cargo.lock")]
            ),
            Tier::Routine
        );
        for update in [
            update("example", "0.2.0", minor),
            update("@noble/example", "2.0.0", patch),
            update("example", "1.2.3-rc.1", patch),
        ] {
            assert!(matches!(
                classify(&policy, &[update], &[change("Cargo.lock")]),
                Tier::Review(_)
            ));
        }
        assert!(matches!(
            classify(
                &policy,
                &[update("example", "1.2.3", patch)],
                &[change("mise.lock")]
            ),
            Tier::Review(_)
        ));
    }

    #[test]
    fn r_merge_files_akros_exception_is_the_one_pin_line_only() {
        let policy = MergePolicy {
            mode: MergeMode::Review,
            akros: Some(MergeMode::Auto),
            ..MergePolicy::default()
        };
        let mut file = change(PIN_PATH);
        let updates = [update(ACTION, "0.0.2", "version-update:semver-major")];
        let previous = "1".repeat(40);
        let next = "2".repeat(40);
        let diff = format!(
            "@@ -2 +2 @@\n-    - uses: {ACTION}@{previous}  # v0.0.1\n+    - uses: {ACTION}@{next}  # v0.0.2\n"
        );
        file.patch = Some(diff.clone());
        assert_eq!(
            classify(&policy, &updates, std::slice::from_ref(&file)),
            Tier::Akros(
                Pin::from_release(&next, akros_config::ReleaseTag::parse("v0.0.2").unwrap())
                    .unwrap()
            )
        );
        assert!(matches!(
            classify(
                &MergePolicy {
                    mode: MergeMode::Review,
                    ..MergePolicy::default()
                },
                &updates,
                std::slice::from_ref(&file),
            ),
            Tier::Review(_)
        ));
        let routine = [update("example", "1.2.3", "version-update:semver-patch")];
        assert!(matches!(
            classify(&policy, &routine, &[change("Cargo.lock")]),
            Tier::Review(_)
        ));
        file.patch = Some(diff + "+      run: echo unsafe\n");
        assert!(matches!(
            classify(&policy, &updates, &[file]),
            Tier::Review(_)
        ));
    }
}
