use crate::{Error, ingredients};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub ingredients: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

impl Recipe {
    pub fn new(name: &str, path: &str) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
            ingredients: vec![],
            exclude: vec![],
        }
    }

    pub fn id(&self) -> String {
        if self.path == "." {
            self.name.clone()
        } else {
            self.path.replace('/', ".")
        }
    }

    pub fn manifest(&self) -> Option<&'static str> {
        match self.name.as_str() {
            "rust-cli" | "rust-backend" | "rust-package" => Some("Cargo.toml"),
            "godot-addon" => Some("plugin.cfg"),
            "godot-app" => Some("project.godot"),
            "typescript-frontend"
            | "typescript-website"
            | "typescript-package"
            | "react-native-app"
            | "react-native-package" => Some("package.json"),
            _ => None,
        }
    }

    pub fn sdk_tools(&self) -> &'static [&'static str] {
        match self.name.as_str() {
            "rust-backend" | "rust-cli" | "rust-package" => &["rust"],
            "godot-app" | "godot-addon" => crate::Stack::GodotGame.sdk_tools(),
            "typescript-frontend"
            | "typescript-website"
            | "typescript-package"
            | "react-native-app"
            | "react-native-package" => &["node", "bun"],
            "github-actions" => &["actionlint"],
            _ => &[],
        }
    }

    pub fn validate(&self) -> Result<(), Error> {
        self.validate_at("akros.toml:recipes")
    }

    fn validate_at(&self, at: &str) -> Result<(), Error> {
        if self.sdk_tools().is_empty() {
            return Err(Error::new(
                format!("{at}.name"),
                format!("unknown recipe {:?}", self.name),
            ));
        }
        if self.path != "."
            && (self.path.len() > 256
                || !self.path.split('/').all(|part| {
                    part.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                        && !part.ends_with('.')
                        && !matches!(part, "node_modules" | "target")
                }))
        {
            return Err(Error::new(
                format!("{at}.path"),
                "expected . or a normalized repository-relative directory",
            ));
        }
        let mut seen = BTreeSet::new();
        for (key, names) in [
            ("ingredients", &self.ingredients),
            ("exclude", &self.exclude),
        ] {
            for name in names {
                if !ingredients::known(name) {
                    return Err(Error::new(
                        format!("{at}.{key}"),
                        format!("unknown ingredient {name:?}"),
                    ));
                }
                if !seen.insert(name) {
                    return Err(Error::new(
                        format!("{at}.{key}"),
                        format!("duplicate or conflicting ingredient {name:?}"),
                    ));
                }
            }
        }
        Ok(())
    }
}

pub(super) fn validate(recipes: &[Recipe]) -> Result<(), Error> {
    if !(1..=128).contains(&recipes.len()) {
        return Err(Error::new(
            "akros.toml:recipes",
            "version 2 requires 1 to 128 recipes",
        ));
    }
    let mut ids = BTreeSet::new();
    for (index, r) in recipes.iter().enumerate() {
        let at = format!("akros.toml:recipes[{index}]");
        r.validate_at(&at)?;
        if !ids.insert(r.id().to_ascii_lowercase()) {
            return Err(Error::new(
                at,
                "duplicate path or ambiguous recipe task identifier",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;

    #[test]
    fn strict_components_share_tools_and_keep_stable_ids() {
        let config = Config::parse(
            r#"version=2
managed_tests=true
delivery="komizo"
sdks=["node"]
recipes=[
  {name="rust-cli", path="."},
  {name="rust-backend", path="services/api", ingredients=["postgres"], exclude=["sqlx"]},
  {name="typescript-frontend", path="ui"}
]"#,
        )
        .unwrap();
        assert_eq!(config.recipes[0].id(), "rust-cli");
        assert_eq!(config.recipes[1].id(), "services.api");
        assert_eq!(
            config.managed_sdk_tools().collect::<Vec<_>>(),
            ["rust", "node", "bun"]
        );
        assert_eq!(config.test_command(), "akros recipe test");
    }

    #[test]
    fn ambiguous_unsafe_or_contradictory_declarations_fail_closed() {
        for path in [
            "", "../ui", "a//b", "./app", "/root", "-id", "a:b", "a\\b", "a b", "a/.git",
            "a/target", "a/../b", "a/",
        ] {
            assert!(
                Recipe::new("rust-package", path).validate().is_err(),
                "{path:?}"
            );
        }
        for other in ["a/b", "A/B", "a.b"] {
            assert!(
                validate(&[
                    Recipe::new("rust-backend", "a/b"),
                    Recipe::new("rust-cli", other)
                ])
                .is_err()
            );
        }
        for invalid in [
            "version=2\nrecipes=[]",
            "version=2\nstack='rust-cli'",
            "version=2\nrecipes=[{name='rust-service',path='.'}]",
            "version=2\nrecipes=[{name='rust-cli',path='.',ingredients=['unknown']}]",
            "version=2\nrecipes=[{name='rust-cli',path='.',ingredients=['sqlx'],exclude=['sqlx']}]",
            "version=2\nrecipes=[{name='rust-cli',path='.',extra=true}]",
            "version=1\nstack='rust-cli'\nrecipes=[]",
            "version=2\nstack_version=1\nrecipes=[{name='rust-cli',path='.'}]",
            "version=2\nmanaged_tests=true\nrecipes=[{name='rust-cli',path='.'}]\n[tool_versions]\nrust='1.0'",
        ] {
            assert!(Config::parse(invalid).is_err(), "{invalid}");
        }
    }
}
