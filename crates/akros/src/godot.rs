mod native_test;
mod web_export;

use std::collections::BTreeSet;
use std::ffi::OsString;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) fn cli(action: &str) -> clap::Command {
    use crate::publication::cli;
    match action {
        "check" => cli("akros godot check", native_test::CHECK_FLAGS),
        "test" => cli("akros godot test", native_test::TEST_FLAGS),
        "suite" => cli("akros godot suite", native_test::SUITE_FLAGS),
        "web-templates" => cli("akros godot web-templates", web_export::TEMPLATE_FLAGS),
        "export-web" => cli("akros godot export-web", web_export::EXPORT_FLAGS),
        "shard" => clap::Command::new("akros godot shard")
            .override_usage("akros godot shard <INDEX/COUNT> <SUITE>..."),
        _ => clap::Command::new("akros godot")
            .override_usage(
                "akros godot <check|test|suite|shard|web-templates|export-web> [OPTIONS]",
            )
            .about("Validate native Godot tests, select test shards, or prepare web exports"),
    }
}

pub(super) fn run(arguments: &[OsString]) -> Result<()> {
    match arguments {
        [verb, options @ ..] if verb == "check" => native_test::game_check(options),
        [verb, options @ ..] if verb == "test" => native_test::run(options),
        [verb, options @ ..] if verb == "suite" => native_test::suite(options),
        [verb, options @ ..] if verb == "web-templates" => web_export::setup(options),
        [verb, options @ ..] if verb == "export-web" => web_export::run(options),
        [verb, shard, names @ ..] if verb == "shard" => print_shard(shard, names),
        _ => Err(
            "Expected akros godot shard, test, suite, check, web-templates, or export-web".into(),
        ),
    }
}

fn print_shard(shard: &OsString, names: &[OsString]) -> Result<()> {
    let shard = shard.to_str().ok_or("Expected a UTF-8 shard")?;
    let names = names
        .iter()
        .map(|name| name.to_str().ok_or("Expected a UTF-8 suite name"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for selected in partition(shard, &names)? {
        println!("{selected}");
    }
    Ok(())
}

fn partition<'a>(shard: &str, names: &[&'a str]) -> Result<Vec<&'a str>> {
    let (index, count) = shard
        .split_once('/')
        .ok_or("Expected a shard as INDEX/COUNT")?;
    let number = |value: &str| {
        if value.len() == 1 && matches!(value.as_bytes()[0], b'1'..=b'8') {
            Ok(usize::from(value.as_bytes()[0] - b'0'))
        } else {
            Err("Shard index and count must be between 1 and 8")
        }
    };
    let (index, count) = (number(index)?, number(count)?);
    let mut sorted = BTreeSet::new();
    for name in names {
        let label = name
            .strip_prefix("test-")
            .or_else(|| name.strip_prefix("suite-"))
            .ok_or("Suite names must start with test- or suite-")?;
        if !(1..=120).contains(&label.len())
            || !label
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
            || !sorted.insert(*name)
        {
            return Err(format!("Invalid or duplicate Godot suite name {name}").into());
        }
    }
    if index > count || count > sorted.len() {
        return Err("Godot shard selection would be empty or outside its declared count".into());
    }
    Ok(sorted.into_iter().skip(index - 1).step_by(count).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r_stack_godot_shards_cover_the_sorted_inventory_once() {
        let suites = ["test-d", "test-b", "test-a", "test-c", "test-e"];
        assert_eq!(
            partition("1/2", &suites).unwrap(),
            ["test-a", "test-c", "test-e"]
        );
        assert_eq!(partition("2/2", &suites).unwrap(), ["test-b", "test-d"]);
    }

    #[test]
    fn r_stack_godot_refuses_empty_duplicate_and_unsafe_selections() {
        for (shard, suites) in [
            ("1/2", ["test-a", "test-a"]),
            ("1/1", ["test-a", "suite-/../escape"]),
            ("2/1", ["test-a", "test-b"]),
            ("1/3", ["test-a", "test-b"]),
            ("01/2", ["test-a", "test-b"]),
            ("1/9", ["test-a", "test-b"]),
        ] {
            assert!(partition(shard, &suites).is_err());
        }
        assert!(partition("1/1", &[]).is_err());
    }
}
