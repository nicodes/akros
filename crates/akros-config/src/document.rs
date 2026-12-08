use crate::{Error, is_relative_path, read_text};
use std::path::Path;

pub fn read_toml(root: &Path, path: &str) -> Result<toml::Value, Error> {
    parse_toml(path, &read_document(root, path)?)
}

pub fn parse_toml(path: &str, source: &str) -> Result<toml::Value, Error> {
    toml::from_str(source).map_err(|error| Error::new(path, error.message()))
}

pub fn read_yaml(root: &Path, path: &str) -> Result<serde_json::Value, Error> {
    parse_yaml(path, &read_document(root, path)?)
}

pub fn parse_yaml(path: &str, source: &str) -> Result<serde_json::Value, Error> {
    serde_saphyr::from_str::<serde_json::Value>(source).map_err(|error| {
        let line = error.location().map(|location| location.line() as usize);
        Error {
            line,
            ..Error::new(path, error.to_string())
        }
    })
}

/// Whether this workflow accepts the given string inputs without extra required values.
pub fn accepts_dispatch_inputs(document: &serde_json::Value, supplied: &[&str]) -> bool {
    let Some(inputs) = document
        .pointer("/on/workflow_dispatch/inputs")
        .and_then(serde_json::Value::as_object)
    else {
        return false;
    };
    supplied.iter().all(|name| {
        inputs
            .get(*name)
            .and_then(serde_json::Value::as_object)
            .is_some_and(|input| input.get("type").is_none_or(|value| value == "string"))
    }) && inputs.iter().all(|(name, input)| {
        input.get("required").and_then(serde_json::Value::as_bool) != Some(true)
            || supplied.contains(&name.as_str())
            || input.get("default").is_some_and(|value| !value.is_null())
    })
}

fn read_document(root: &Path, path: &str) -> Result<String, Error> {
    if !is_relative_path(path) {
        return Err(Error::new(path, "expected a repository-relative path"));
    }
    read_text(root, path)
}
