use crate::{Check, Rule};
use akros_config::read_toml;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};
use std::process::Command;

const README: &str = "README.md";
const POLICY: &str = ".github/readme-source.toml";
const GENERATED: &[u8] = b"<!-- Generated from private documentation source.";

pub(super) fn check(check: &mut Check<'_>) {
    let path = check.root.join(README);
    let readme = fs::symlink_metadata(&path)
        .ok()
        .filter(|info| info.is_file())
        .and_then(|_| fs::read(&path).ok());
    let generated = readme
        .as_ref()
        .is_some_and(|body| body.starts_with(GENERATED));
    let policy = check.root.join(POLICY).symlink_metadata();
    if !generated && policy.is_err() {
        return;
    }
    if policy.is_ok_and(|info| !info.is_file()) {
        check.report(
            Rule::Documentation,
            POLICY,
            "Use a regular README source policy file",
        );
        return;
    }
    let policy = match read_toml(check.root, POLICY) {
        Ok(policy) => policy,
        Err(error) => {
            check.report(Rule::Documentation, POLICY, error.to_string());
            return;
        }
    };
    let product_markdown = product_markdown(check, policy.get("product_markdown"));
    check_index(check, product_markdown);
    let Some(readme) = readme else {
        check.report(
            Rule::Documentation,
            README,
            "Expected a regular root README",
        );
        return;
    };
    let digest = format!("{:x}", Sha256::digest(&readme));
    if policy.get("version").and_then(toml::Value::as_integer) != Some(1)
        || policy.get("sha256").and_then(toml::Value::as_str) != Some(digest.as_str())
    {
        check.report(
            Rule::Documentation,
            README,
            "Publish the reviewed private documentation and update the README digest",
        );
    }
    if !std::str::from_utf8(&readme)
        .is_ok_and(|text| text.lines().any(|line| line.starts_with("# ")))
    {
        check.report(
            Rule::Documentation,
            README,
            "Use a product heading in the root README",
        );
    }
}

fn product_markdown<'a>(
    check: &mut Check<'_>,
    value: Option<&'a toml::Value>,
) -> BTreeSet<&'a str> {
    let Some(value) = value else {
        return BTreeSet::new();
    };
    let Some(entries) = value.as_array() else {
        check.report(
            Rule::Documentation,
            POLICY,
            "List native Markdown product file paths",
        );
        return BTreeSet::new();
    };
    let mut paths = BTreeSet::new();
    for entry in entries {
        let path = entry.as_str().unwrap_or_default();
        if path == README
            || !path.ends_with(".md")
            || path.contains(['\\', ':'])
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            || !Path::new(path)
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
            || !paths.insert(path)
        {
            check.report(
                Rule::Documentation,
                POLICY,
                "Use distinct literal Markdown product file paths",
            );
        }
    }
    paths
}

fn check_index(check: &mut Check<'_>, mut product_markdown: BTreeSet<&str>) {
    let output = Command::new("git")
        .args(["ls-files", "--stage", "-z"])
        .current_dir(check.root)
        .output();
    let Some(output) = output.ok().filter(|output| output.status.success()) else {
        check.report(
            Rule::Documentation,
            POLICY,
            "Could not inventory tracked documentation",
        );
        return;
    };
    let Ok(paths) = std::str::from_utf8(&output.stdout) else {
        check.report(
            Rule::Documentation,
            POLICY,
            "Tracked documentation paths must use UTF-8",
        );
        return;
    };
    let mut tracked_readme = false;
    for (metadata, path) in paths
        .split('\0')
        .filter_map(|record| record.split_once('\t'))
    {
        if !metadata.ends_with(" 0") {
            check.report(
                Rule::Documentation,
                path,
                "Resolve the unmerged index entry",
            );
        }
        if path == README {
            tracked_readme = metadata.ends_with(" 0")
                && matches!(metadata.split_once(' '), Some(("100644" | "100755", _)));
            continue;
        }
        if product_markdown.remove(path) {
            if !metadata.ends_with(" 0")
                || !matches!(metadata.split_once(' '), Some(("100644" | "100755", _)))
                || !check
                    .root
                    .join(path)
                    .symlink_metadata()
                    .is_ok_and(|info| info.is_file())
            {
                check.report(
                    Rule::Documentation,
                    path,
                    "Track regular native Markdown product files",
                );
            }
            continue;
        }
        let file = Path::new(path);
        let lower_name = file
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if matches!(
            file.extension()
                .and_then(|extension| extension.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some(
                "md" | "markdown"
                    | "mdown"
                    | "mkd"
                    | "mkdn"
                    | "mdwn"
                    | "mdx"
                    | "rmd"
                    | "qmd"
                    | "rst"
                    | "adoc"
                    | "asciidoc"
            )
        ) || lower_name.starts_with("readme.")
        {
            check.report(
                Rule::Documentation,
                path,
                "Keep the document in the private documentation repository",
            );
        }
    }
    for path in product_markdown {
        check.report(
            Rule::Documentation,
            path,
            "Track the declared native Markdown product file",
        );
    }
    if !tracked_readme {
        check.report(
            Rule::Documentation,
            README,
            "Track a regular root README in Git",
        );
    }
}
