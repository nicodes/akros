use crate::{Error, is_relative_path, read_text};
use std::path::Path;

pub fn read_toml(root: &Path, path: &str) -> Result<toml::Value, Error> {
    let source = read_document(root, path)?;
    toml::from_str(&source).map_err(|error| Error::new(path, error.message()))
}

pub fn read_yaml(root: &Path, path: &str) -> Result<serde_json::Value, Error> {
    parse_yaml(path, &read_document(root, path)?)
}

pub(crate) fn parse_yaml(path: &str, source: &str) -> Result<serde_json::Value, Error> {
    serde_saphyr::from_str::<serde_json::Value>(source)
        .map_err(|error| Error::new(path, error.to_string()))
}

fn read_document(root: &Path, path: &str) -> Result<String, Error> {
    if !is_relative_path(path) {
        return Err(Error::new(path, "expected a repository-relative path"));
    }
    read_text(root, path)
}
