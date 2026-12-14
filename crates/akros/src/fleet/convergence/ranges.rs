use semver::{Prerelease, Version, VersionReq};
use std::collections::BTreeSet;

pub(super) type Range = Vec<VersionReq>;

pub(super) fn cargo(text: &str) -> Option<Range> {
    VersionReq::parse(text).ok().map(|range| vec![range])
}

pub(super) fn npm(text: &str) -> Option<Range> {
    text.split("||").map(npm_set).collect()
}

fn npm_set(text: &str) -> Option<VersionReq> {
    let words: Vec<_> = text.split_ascii_whitespace().collect();
    let mut comparisons = Vec::new();
    let mut index = 0;
    while index < words.len() {
        let word = words[index];
        if words.get(index + 1) == Some(&"-") {
            npm_comparison(">=", word, &mut comparisons)?;
            npm_comparison("<=", words.get(index + 2)?, &mut comparisons)?;
            index += 3;
            continue;
        }
        let operator = [">=", "<=", "~>", ">", "<", "=", "~", "^"]
            .into_iter()
            .find(|prefix| word.starts_with(prefix))
            .unwrap_or("");
        let mut version = &word[operator.len()..];
        if version.is_empty() {
            index += 1;
            version = *words.get(index)?;
        }
        npm_comparison(operator, version, &mut comparisons)?;
        index += 1;
    }
    if comparisons.is_empty() {
        Some(VersionReq::STAR)
    } else {
        VersionReq::parse(&comparisons.join(", ")).ok()
    }
}

fn npm_comparison(operator: &str, version: &str, comparisons: &mut Vec<String>) -> Option<()> {
    let (endpoint, parts) = npm_endpoint(version)?;
    if parts == 0 {
        if matches!(operator, ">" | "<") {
            comparisons.push("<0.0.0".into());
        }
        return Some(());
    }
    match (operator, parts) {
        ("" | "=", 3) => comparisons.push(format!("={endpoint}")),
        ("<" | "<=" | ">" | ">=", 3) | (">=", _) => {
            comparisons.push(format!("{operator}{endpoint}"));
        }
        ("<", _) => comparisons.push(format!("<{endpoint}-0")),
        (">", _) => comparisons.push(format!(">={}", next_boundary(&endpoint, parts)?)),
        ("<=", _) => comparisons.push(format!("<{}-0", next_boundary(&endpoint, parts)?)),
        (operator, _) => {
            let upper = match operator {
                "^" if endpoint.major != 0 || parts == 1 => 1,
                "^" if endpoint.minor != 0 || parts == 2 => 2,
                "^" => 3,
                "~" | "~>" => parts.min(2),
                _ => parts,
            };
            comparisons.push(format!(">={endpoint}"));
            comparisons.push(format!("<{}-0", next_boundary(&endpoint, upper)?));
        }
    }
    Some(())
}

fn next_boundary(version: &Version, precision: usize) -> Option<Version> {
    match precision {
        1 => Some(Version::new(version.major.checked_add(1)?, 0, 0)),
        2 => Some(Version::new(
            version.major,
            version.minor.checked_add(1)?,
            0,
        )),
        3 => Some(Version::new(
            version.major,
            version.minor,
            version.patch.checked_add(1)?,
        )),
        _ => None,
    }
}

fn npm_endpoint(text: &str) -> Option<(Version, usize)> {
    let text = text.strip_prefix('v').unwrap_or(text);
    if text.contains(['-', '+']) {
        // A prerelease or build suffix requires a complete version in npm syntax.
        return Some((Version::parse(text).ok()?, 3));
    }
    let mut segments = Vec::new();
    let mut wildcard = false;
    for segment in text.split('.') {
        if matches!(segment, "x" | "X" | "*") {
            wildcard = true;
        } else {
            if wildcard || segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            segments.push(segment);
        }
    }
    if text.split('.').count() > 3 {
        return None;
    }
    let parts = segments.len();
    segments.resize(3, "0");
    Some((Version::parse(&segments.join(".")).ok()?, parts))
}

pub(super) fn shared_version<'a>(ranges: impl Iterator<Item = &'a Range>) -> Option<Version> {
    let ranges: Vec<_> = ranges.collect();
    let mut versions = BTreeSet::from([Version::new(0, 0, 0)]);
    for comparator in ranges
        .iter()
        .flat_map(|range| range.iter())
        .flat_map(|set| &set.comparators)
    {
        let (major, minor, patch) = (
            comparator.major,
            comparator.minor.unwrap_or(0),
            comparator.patch.unwrap_or(0),
        );
        // Stable comparator truth can change only at its version or just after one
        // of these boundaries. Test each point with the original ecosystem semantics.
        versions.insert(Version::new(major, minor, patch));
        if let Some(next) = major.checked_add(1) {
            versions.insert(Version::new(next, 0, 0));
        }
        if let Some(next) = minor.checked_add(1) {
            versions.insert(Version::new(major, next, 0));
        }
        if let Some(next) = patch.checked_add(1) {
            versions.insert(Version::new(major, minor, next));
        }
        // Prereleases must be explicitly admitted for this exact version tuple.
        // Appending .0 gives the first candidate strictly after a prerelease bound.
        if !comparator.pre.is_empty() {
            let mut version = Version::new(major, minor, patch);
            for pre in [
                Prerelease::new("0").unwrap(),
                comparator.pre.clone(),
                Prerelease::new(&format!("{}.0", comparator.pre)).unwrap(),
            ] {
                version.pre = pre;
                versions.insert(version.clone());
            }
        }
    }
    let matches = |version: &Version| {
        ranges
            .iter()
            .all(|range| range.iter().any(|set| set.matches(version)))
    };
    versions
        .iter()
        .filter(|version| version.pre.is_empty())
        .find(|version| matches(version))
        .cloned()
        .or_else(|| versions.into_iter().find(matches))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(parser: fn(&str) -> Option<Range>, left: &str, right: &str) -> Option<String> {
        let ranges = [parser(left).unwrap(), parser(right).unwrap()];
        shared_version(ranges.iter()).map(|version| version.to_string())
    }

    #[test]
    fn npm_bare_versions_and_cargo_bare_versions_have_different_semantics() {
        assert_eq!(shared(npm, "1.2.3", "^1.3.0"), None);
        assert_eq!(shared(cargo, "1.2.3", "^1.3.0").as_deref(), Some("1.3.0"));
        assert_eq!(shared(npm, "^0.3.1", "^0.4.0"), None);
        assert_eq!(shared(cargo, "0.3.1", "0.4").as_deref(), None);
    }

    #[test]
    fn finds_witnesses_for_compound_and_prerelease_ranges() {
        assert_eq!(
            shared(npm, "v1.x || 2.1 - 2.3", "> 2.1.0 <= 2.4.0").as_deref(),
            Some("2.1.1")
        );
        assert_eq!(shared(npm, "1.2 - 2.3", "2.4.0"), None);
        assert_eq!(
            shared(npm, ">1.0.0-beta.1 <1.0.0", ">=1.0.0-beta.1 <1.0.0").as_deref(),
            Some("1.0.0-beta.1.0")
        );
        assert_eq!(shared(npm, "*", "1.0.0-beta.1"), None);
        assert_eq!(shared(npm, ">=1.2", "1.2.0-beta.1"), None);
        assert_eq!(shared(npm, "1.2.x", "1.3.0-beta.1"), None);
        assert!(npm("https://user:password@invalid/repo").is_none());
    }
}
