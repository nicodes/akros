use serde::Deserialize;

const MAX_BYTES: usize = 65_536;
const BOT: &str = "dependabot[bot]";
const SIGNER: &str = "web-flow";
const SIGNER_EMAIL: &str = "noreply@github.com";

#[derive(Debug, Deserialize)]
pub struct BotCommit {
    pub sha: String,
    author: Option<Identity>,
    committer: Option<Identity>,
    commit: CommitData,
}

#[derive(Debug, Deserialize)]
struct Identity {
    login: String,
}

#[derive(Debug, Deserialize)]
struct CommitData {
    message: String,
    verification: Verification,
    committer: Option<Committer>,
}

#[derive(Debug, Deserialize)]
struct Committer {
    email: String,
}

#[derive(Debug, Deserialize)]
struct Verification {
    verified: bool,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Metadata {
    updated_dependencies: Vec<Dependency>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Dependency {
    pub dependency_name: String,
    pub dependency_version: Option<String>,
    pub dependency_type: Option<String>,
    pub update_type: Option<String>,
    pub dependency_group: Option<String>,
    pub dependency_group_name: Option<String>,
}

pub fn verified_updates(
    commits: &[BotCommit],
    head: &str,
) -> Result<Vec<Dependency>, &'static str> {
    let [commit] = commits else {
        return Err("Automatic updates require one unchanged Dependabot commit");
    };
    let is_bot = commit
        .author
        .as_ref()
        .is_some_and(|author| author.login == BOT);
    let signature = &commit.commit.verification;
    if commit.sha != head || !is_bot || !signature.verified || signature.reason != "valid" {
        return Err("A verified Dependabot signature on the current head is required");
    }
    if !commit
        .committer
        .as_ref()
        .is_some_and(|committer| committer.login == SIGNER)
        || !commit
            .commit
            .committer
            .as_ref()
            .is_some_and(|committer| committer.email == SIGNER_EMAIL)
    {
        return Err("Dependabot commits must be signed by GitHub's web-flow committer");
    }
    parse_metadata(&commit.commit.message)
}

fn parse_metadata(message: &str) -> Result<Vec<Dependency>, &'static str> {
    if message.len() > MAX_BYTES {
        return Err("Dependabot commit metadata exceeds 64 KiB");
    }
    let message = format!("\n{message}");
    let mut fragments = message
        .split("\n---\n")
        .skip(1)
        .filter(|fragment| fragment.starts_with("updated-dependencies:\n"));
    let block = fragments
        .next()
        .ok_or("Expected one updated-dependencies document")?;
    if fragments.next().is_some() {
        return Err("Expected one updated-dependencies document");
    }
    let body = block
        .split_once("\n...\n")
        .map(|(body, _)| body)
        .or_else(|| block.strip_suffix("\n..."))
        .ok_or("Dependabot metadata has no document terminator")?;
    if body.lines().skip(1).any(|line| !permitted_line(line)) {
        return Err("Dependabot metadata must contain a block list of plain scalar fields");
    }
    let document: Metadata = serde_saphyr::from_str(body)
        .map_err(|_| "Dependabot metadata failed closed-schema validation")?;
    if document.updated_dependencies.is_empty() {
        return Err("Dependabot metadata has no dependencies");
    }
    Ok(document.updated_dependencies)
}

fn permitted_line(line: &str) -> bool {
    let line = line.trim_start();
    let line = line.strip_prefix("- ").unwrap_or(line);
    let Some((key, value)) = line.split_once(": ") else {
        return false;
    };
    if !matches!(
        key,
        "dependency-name"
            | "dependency-version"
            | "dependency-type"
            | "update-type"
            | "dependency-group"
            | "dependency-group-name"
    ) {
        return false;
    }
    let value = value.trim();
    !value.is_empty()
        && !value.starts_with(['&', '*', '!', '{', '[', '>', '|', '%'])
        && !implicit_date(value)
}

fn implicit_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 10
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r_merge_metadata_accepts_only_the_bounded_document() {
        let body = "Update example\n\n---\nupdated-dependencies:\n- dependency-name: example\n  dependency-version: 1.2.3\n  update-type: version-update:semver-patch\n...\n";
        assert_eq!(parse_metadata(body).unwrap()[0].dependency_name, "example");
        for invalid in [
            format!("{body}\n{body}"),
            body.replace(
                "  dependency-version: 1.2.3",
                "  dependency-version: &x 1.2.3",
            ),
            body.replace(
                "  dependency-version: 1.2.3",
                "  dependency-version: 2026-12-05",
            ),
            body.replace(
                "  dependency-version: 1.2.3",
                "  dependency-version: 1.2.3\n  dependency-version: 1.2.4",
            ),
            body.replace("\n...\n", "\n"),
        ] {
            assert!(parse_metadata(&invalid).is_err());
        }
    }
}
