use crate::{Error, Recipe, is_relative_path, parse_toml, read_text};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

const CARGO_PACKAGES: &[(&str, &str)] = &[
    ("axum", "axum"),
    ("sqlx", "sqlx"),
    ("testcontainers", "testcontainers"),
    ("testcontainers-modules", "testcontainers"),
    ("tokio", "tokio"),
];
const JS_PACKAGES: &[(&str, &str)] = &[
    ("@builder.io/qwik", "qwik"),
    ("@builder.io/qwik-city", "qwik"),
    ("@clerk/astro", "clerk"),
    ("@clerk/backend", "clerk"),
    ("@clerk/clerk-expo", "clerk"),
    ("@clerk/clerk-js", "clerk"),
    ("@clerk/clerk-react", "clerk"),
    ("@clerk/expo", "clerk"),
    ("@clerk/express", "clerk"),
    ("@clerk/nextjs", "clerk"),
    ("@clerk/react", "clerk"),
    ("@playwright/test", "playwright"),
    ("@solidjs/start", "solidjs"),
    ("@tailwindcss/cli", "tailwind"),
    ("@tailwindcss/postcss", "tailwind"),
    ("@tailwindcss/vite", "tailwind"),
    ("astro", "astro"),
    ("expo", "expo"),
    ("nativewind", "nativewind"),
    ("playwright", "playwright"),
    ("playwright-core", "playwright"),
    ("react", "react"),
    ("react-dom", "react"),
    ("react-native", "react-native"),
    ("solid-js", "solidjs"),
    ("tailwindcss", "tailwind"),
    ("testcontainers", "testcontainers"),
    ("vite", "vite"),
    ("vitest", "vitest"),
];
const EXPLICIT_ONLY: &[&str] = &[
    "docker",
    "ghenv",
    "godot-test",
    "podman",
    "postgres",
    "redis",
    "s3",
    "sqlite",
];

#[derive(Debug, Clone, Eq, PartialEq, serde::Serialize)]
pub struct Ingredient {
    pub name: String,
    pub source: String,
}

pub fn known(name: &str) -> bool {
    EXPLICIT_ONLY.contains(&name)
        || CARGO_PACKAGES
            .iter()
            .chain(JS_PACKAGES)
            .any(|&(_, ingredient)| ingredient == name)
}

fn is_recipe_path(path: &str) -> bool {
    path == "." || (is_relative_path(path) && path.split('/').all(safe_segment))
}

pub fn discover(root: &Path, recipe: &Recipe) -> Result<Vec<Ingredient>, Error> {
    discover_with_inputs(root, recipe, &mut BTreeSet::new())
}

pub fn discover_with_inputs(
    root: &Path,
    recipe: &Recipe,
    inputs: &mut BTreeSet<String>,
) -> Result<Vec<Ingredient>, Error> {
    let location = format!("akros.toml:recipes.{}.path", recipe.id());
    if !is_recipe_path(&recipe.path) {
        return Err(Error::new(
            location,
            "expected a repository-relative directory",
        ));
    }

    // Normalize trailing separators before checking the repository anchor itself.
    let root = root.components().collect::<PathBuf>();
    let mut directory = root.clone();
    require_directory(&directory, &location, ".")?;
    if recipe.path != "." {
        let mut relative = String::new();
        for segment in recipe.path.split('/') {
            directory.push(segment);
            if !relative.is_empty() {
                relative.push('/');
            }
            relative.push_str(segment);
            require_directory(&directory, &location, &relative)?;
        }
    }

    let mut ingredients = BTreeMap::new();
    let cargo = manifest_path(&recipe.path, "Cargo.toml");
    if let Some(source) = read_manifest(&root, &cargo)? {
        let document = parse_toml(&cargo, &source)?;
        for name in cargo_ingredients(&root, &recipe.path, &cargo, &document, inputs)? {
            ingredients.insert(name.to_owned(), cargo.clone());
        }
    }
    let package = manifest_path(&recipe.path, "package.json");
    if let Some(source) = read_manifest(&root, &package)? {
        for name in js_ingredients(&package, &source)? {
            ingredients
                .entry(name.to_owned())
                .or_insert_with(|| package.clone());
        }
    }
    for name in &recipe.exclude {
        ingredients.remove(name);
    }
    for name in &recipe.ingredients {
        ingredients.insert(name.clone(), "explicit".to_owned());
    }

    Ok(ingredients
        .into_iter()
        .map(|(name, source)| Ingredient { name, source })
        .collect())
}

fn safe_segment(segment: &str) -> bool {
    !segment.chars().any(char::is_control) && (!cfg!(windows) || !segment.ends_with([' ', '.']))
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;

        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.is_symlink()
}

fn require_directory(path: &Path, location: &str, relative: &str) -> Result<(), Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => Ok(()),
        Ok(_) => Err(Error::new(
            location,
            format!("expected a directory without symlinks at {relative:?}"),
        )),
        Err(error) => Err(Error::new(
            location,
            format!("could not inspect directory {relative:?}: {error}"),
        )),
    }
}

fn manifest_path(directory: &str, name: &str) -> String {
    if directory == "." {
        name.to_owned()
    } else {
        format!("{directory}/{name}")
    }
}

fn read_manifest(root: &Path, path: &str) -> Result<Option<String>, Error> {
    match fs::symlink_metadata(root.join(path)) {
        Ok(metadata) if metadata.is_file() && !is_link(&metadata) => {
            read_text(root, path).map(Some)
        }
        Ok(_) => Err(Error::new(path, "expected a regular file without symlinks")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::new(path, error.to_string())),
    }
}

fn optional_table<'a>(
    table: &'a Table,
    field: &str,
    path: &str,
) -> Result<Option<&'a Table>, Error> {
    table
        .get(field)
        .map(|value| {
            value
                .as_table()
                .ok_or_else(|| Error::new(path, format!("expected {field:?} to be a table")))
        })
        .transpose()
}

fn cargo_dependencies<'a>(
    document: &'a Table,
    path: &str,
) -> Result<Vec<(&'a str, &'a Value)>, Error> {
    let mut scopes = vec![document];
    if let Some(targets) = optional_table(document, "target", path)? {
        for (target, value) in targets {
            let scope = value.as_table().ok_or_else(|| {
                Error::new(path, format!("expected target {target:?} to be a table"))
            })?;
            scopes.push(scope);
        }
    }
    let mut dependencies = Vec::new();
    for scope in scopes {
        for field in [
            "dependencies",
            "build-dependencies",
            "build_dependencies",
            "dev-dependencies",
            "dev_dependencies",
        ] {
            if let Some(table) = optional_table(scope, field, path)? {
                dependencies.extend(table.iter().map(|(name, value)| (name.as_str(), value)));
            }
        }
    }
    Ok(dependencies)
}

fn dependency_package<'a>(
    name: &'a str,
    value: &'a Value,
    path: &str,
) -> Result<(&'a str, bool), Error> {
    if value.is_str() {
        return Ok((name, false));
    }
    let specification = value.as_table().ok_or_else(|| {
        Error::new(
            path,
            format!("expected dependency {name:?} to be a version or table"),
        )
    })?;
    let package = match specification.get("package") {
        Some(value) => value
            .as_str()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                Error::new(
                    path,
                    format!("expected a package name for dependency {name:?}"),
                )
            })?,
        None => name,
    };
    let inherited = match specification.get("workspace") {
        Some(Value::Boolean(true)) => true,
        None => false,
        Some(_) => {
            return Err(Error::new(
                path,
                format!("expected workspace = true for dependency {name:?}"),
            ));
        }
    };
    Ok((package, inherited))
}

fn cargo_ingredients(
    root: &Path,
    directory: &str,
    path: &str,
    document: &Value,
    inputs: &mut BTreeSet<String>,
) -> Result<Vec<&'static str>, Error> {
    let document = document
        .as_table()
        .ok_or_else(|| Error::new(path, "expected a Cargo manifest table"))?;
    let mut workspace = None;
    let mut ingredients = Vec::new();
    for (name, value) in cargo_dependencies(document, path)? {
        let (mut package, inherited) = dependency_package(name, value, path)?;
        if inherited {
            if workspace.is_none() {
                let resolved = workspace_dependencies(root, directory, path, document)?;
                if resolved.0 != path {
                    inputs.insert(resolved.0.clone());
                }
                workspace = Some(resolved);
            }
            let (workspace_path, dependencies) = workspace.as_ref().unwrap();
            let specification = dependencies.get(name).ok_or_else(|| {
                Error::new(
                    path,
                    format!("dependency {name:?} is missing from workspace.dependencies in {workspace_path}"),
                )
            })?;
            let (workspace_package, inherited) =
                dependency_package(name, specification, workspace_path)?;
            if inherited {
                return Err(Error::new(
                    workspace_path,
                    format!("workspace dependency {name:?} must define its own package"),
                ));
            }
            package = workspace_package;
        }
        if let Some(name) = package_ingredient(CARGO_PACKAGES, package) {
            ingredients.push(name);
        }
    }
    Ok(ingredients)
}

fn workspace_dependencies(
    root: &Path,
    directory: &str,
    path: &str,
    document: &Table,
) -> Result<(String, Table), Error> {
    if let Some(workspace) = optional_table(document, "workspace", path)? {
        return Ok((path.to_owned(), workspace_table(workspace, path)?));
    }
    let explicit =
        optional_table(document, "package", path)?.and_then(|package| package.get("workspace"));
    if let Some(value) = explicit {
        let relative = value
            .as_str()
            .ok_or_else(|| Error::new(path, "expected package.workspace to be a directory path"))?;
        let directory = workspace_directory(root, directory, path, relative)?;
        let workspace_path = manifest_path(&directory, "Cargo.toml");
        return find_workspace(root, &workspace_path)?.ok_or_else(|| {
            Error::new(
                path,
                format!("expected a Cargo workspace at {workspace_path}"),
            )
        });
    }
    if directory != "." {
        let ancestors = directory
            .match_indices('/')
            .rev()
            .map(|(end, _)| &directory[..end])
            .chain(std::iter::once("."));
        for ancestor in ancestors {
            if let Some(workspace) = find_workspace(root, &manifest_path(ancestor, "Cargo.toml"))? {
                return Ok(workspace);
            }
        }
    }
    Err(Error::new(
        path,
        "could not find a Cargo workspace for inherited dependencies",
    ))
}

fn workspace_directory(
    root: &Path,
    directory: &str,
    path: &str,
    relative: &str,
) -> Result<String, Error> {
    let invalid = || {
        Error::new(
            path,
            "expected package.workspace to resolve to a directory within the repository",
        )
    };
    if relative.is_empty() || relative.starts_with('/') || relative.contains(['\\', ':']) {
        return Err(invalid());
    }
    let mut segments: Vec<_> = directory
        .split('/')
        .filter(|segment| *segment != ".")
        .collect();
    for segment in relative.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop().ok_or_else(invalid)?;
            }
            segment if safe_segment(segment) => {
                segments.push(segment);
                let relative = segments.join("/");
                require_directory(&root.join(&relative), path, &relative)?;
            }
            _ => return Err(invalid()),
        }
    }
    Ok(if segments.is_empty() {
        ".".to_owned()
    } else {
        segments.join("/")
    })
}

fn find_workspace(root: &Path, path: &str) -> Result<Option<(String, Table)>, Error> {
    let Some(source) = read_manifest(root, path)? else {
        return Ok(None);
    };
    let document = parse_toml(path, &source)?;
    let table = document
        .as_table()
        .ok_or_else(|| Error::new(path, "expected a Cargo manifest table"))?;
    optional_table(table, "workspace", path)?
        .map(|workspace| Ok((path.to_owned(), workspace_table(workspace, path)?)))
        .transpose()
}

fn workspace_table(workspace: &Table, path: &str) -> Result<Table, Error> {
    Ok(optional_table(workspace, "dependencies", path)?
        .cloned()
        .unwrap_or_default())
}

fn js_ingredients(path: &str, source: &str) -> Result<Vec<&'static str>, Error> {
    let document: serde_json::Value =
        serde_json::from_str(source).map_err(|error| Error::new(path, error.to_string()))?;
    let document = document
        .as_object()
        .ok_or_else(|| Error::new(path, "expected a package manifest object"))?;
    let mut ingredients = Vec::new();
    for field in [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ] {
        let Some(value) = document.get(field) else {
            continue;
        };
        let dependencies = value
            .as_object()
            .ok_or_else(|| Error::new(path, format!("expected {field} to be an object")))?;
        for (name, value) in dependencies {
            let specification = value.as_str().ok_or_else(|| {
                Error::new(
                    path,
                    format!("expected a string for {field} dependency {name:?}"),
                )
            })?;
            let package = npm_package(name, specification);
            let testcontainers = package
                .strip_prefix("@testcontainers/")
                .is_some_and(|name| !name.is_empty())
                .then_some("testcontainers");
            if let Some(ingredient) = package_ingredient(JS_PACKAGES, package).or(testcontainers) {
                ingredients.push(ingredient);
            }
        }
    }
    Ok(ingredients)
}

fn npm_package<'a>(name: &'a str, specification: &'a str) -> &'a str {
    let Some(alias) = specification.strip_prefix("npm:") else {
        return name;
    };
    let start = usize::from(alias.starts_with('@'));
    alias[start..]
        .find('@')
        .map_or(alias, |end| &alias[..start + end])
}

fn package_ingredient(packages: &[(&str, &'static str)], name: &str) -> Option<&'static str> {
    packages
        .iter()
        .find_map(|&(package, ingredient)| (package == name).then_some(ingredient))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Repository(PathBuf);

    impl Repository {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let path = std::env::temp_dir().join(format!(
                "akros-ingredients-{}-{}-{}",
                std::process::id(),
                time.as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn write(&self, path: &str, contents: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
    }

    impl Drop for Repository {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn recipe(path: &str) -> Recipe {
        Recipe::new("rust-backend", path)
    }

    fn entries(ingredients: &[Ingredient]) -> Vec<(&str, &str)> {
        ingredients
            .iter()
            .map(|ingredient| (ingredient.name.as_str(), ingredient.source.as_str()))
            .collect()
    }

    #[test]
    fn direct_manifests_detect_tooling_and_explicit_sources_take_precedence() {
        let repository = Repository::new();
        repository.write(
            "apps/example/Cargo.toml",
            "[dependencies]\naxum = '0.8'\nsqlx = { version = '0.8', features = ['postgres', 'sqlite'] }\nredis = '1'",
        );
        repository.write(
            "apps/example/package.json",
            r#"{
                "dependencies": {
                    "expo": "*", "react": "*", "react-native": "*", "react-dom": "*",
                    "tailwindcss": "*", "pg": "*", "@aws-sdk/client-s3": "*",
                    "auth": "npm:@clerk/expo@^1"
                },
                "devDependencies": {
                    "nativewind": "*", "testcontainers": "*", "astro": "npm:other-package",
                    "end-to-end": "npm:@playwright/test@*", "vite": "*"
                },
                "optionalDependencies": {"vite": "*"},
                "peerDependencies": {"test": "npm:vitest"}
            }"#,
        );
        repository.write("Cargo.toml", "<ignored>");
        repository.write("apps/other/package.json", "{ ignored");
        repository.write("apps/example/child/package.json", "{ also ignored");

        let mut recipe = recipe("apps/example");
        recipe.ingredients = vec!["postgres".to_owned(), "expo".to_owned()];
        recipe.exclude = vec!["react".to_owned()];
        let ingredients = discover(&repository.0, &recipe).unwrap();
        assert_eq!(
            entries(&ingredients),
            [
                ("axum", "apps/example/Cargo.toml"),
                ("clerk", "apps/example/package.json"),
                ("expo", "explicit"),
                ("nativewind", "apps/example/package.json"),
                ("playwright", "apps/example/package.json"),
                ("postgres", "explicit"),
                ("react-native", "apps/example/package.json"),
                ("sqlx", "apps/example/Cargo.toml"),
                ("tailwind", "apps/example/package.json"),
                ("testcontainers", "apps/example/package.json"),
                ("vite", "apps/example/package.json"),
                ("vitest", "apps/example/package.json"),
            ],
        );
    }

    #[test]
    fn workspace_detection_uses_only_dependencies_requested_by_the_member() {
        let repository = Repository::new();
        repository.write(
            "Cargo.toml",
            "[workspace.dependencies]\nhttp = { version = '0.8', package = 'axum' }\nunused = { version = '1', package = 'testcontainers' }",
        );
        repository.write(
            "apps/example/Cargo.toml",
            "[package]\nworkspace = '../..'\n[dependencies]\nhttp.workspace = true\n[target.'cfg(unix)'.dev-dependencies]\nasync_runtime = { version = '1', package = 'tokio' }",
        );
        assert!(discover(&repository.0, &recipe(".")).unwrap().is_empty());
        let ingredients = discover(&repository.0, &recipe("apps/example")).unwrap();
        assert_eq!(
            entries(&ingredients),
            [
                ("axum", "apps/example/Cargo.toml"),
                ("tokio", "apps/example/Cargo.toml"),
            ],
        );

        repository.write(
            "apps/example/Cargo.toml",
            "[dependencies]\nhttp.workspace = true",
        );
        let ingredients = discover(&repository.0, &recipe("apps/example")).unwrap();
        assert_eq!(entries(&ingredients), [("axum", "apps/example/Cargo.toml")]);

        repository.write(
            "apps/example/Cargo.toml",
            "[dependencies]\nmissing.workspace = true",
        );
        let error = discover(&repository.0, &recipe("apps/example")).unwrap_err();
        assert!(
            error.to_string().contains(r#"dependency "missing""#),
            "{error}"
        );
    }

    #[test]
    fn records_an_explicit_sibling_workspace_as_a_detection_input() {
        let repository = Repository::new();
        repository.write(
            "workspace/Cargo.toml",
            "[workspace]\nmembers = ['../app']\n[workspace.dependencies]\nhttp = { version = '0.8', package = 'axum' }",
        );
        repository.write(
            "app/Cargo.toml",
            "[package]\nworkspace = '../workspace'\n[dependencies]\nhttp.workspace = true",
        );
        let mut inputs = BTreeSet::new();
        let ingredients = discover_with_inputs(&repository.0, &recipe("app"), &mut inputs).unwrap();
        assert_eq!(entries(&ingredients), [("axum", "app/Cargo.toml")]);
        assert_eq!(inputs, BTreeSet::from(["workspace/Cargo.toml".to_owned()]));
    }

    #[test]
    fn refuses_invalid_paths_and_inherited_workspace_escape() {
        let repository = Repository::new();
        repository.write("apps/example/Cargo.toml", "[dependencies]\naxum = '1'");
        for path in [
            "/apps/example",
            "../apps/example",
            "apps/./example",
            "apps//example",
            "apps/example/Cargo.toml",
            "apps/missing",
            "apps/example/",
            "apps/../example",
            "",
        ] {
            let recipe = recipe(path);
            let error = discover(&repository.0, &recipe).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&format!("akros.toml:recipes.{}.path", recipe.id())),
                "{error}"
            );
        }
        repository.write(
            "apps/example/Cargo.toml",
            "[package]\nworkspace = '../../..'\n[dependencies]\naxum.workspace = true",
        );
        let error = discover(&repository.0, &recipe("apps/example")).unwrap_err();
        assert!(
            error.to_string().contains("within the repository"),
            "{error}"
        );
    }

    #[test]
    fn refuses_malformed_and_oversized_manifests() {
        let repository = Repository::new();
        for (source, message) in [
            ("{", "EOF"),
            ("[]", "manifest object"),
            (r#"{"dependencies": []}"#, "dependencies to be an object"),
            (
                r#"{"devDependencies": {"vite": 42}}"#,
                r#"devDependencies dependency "vite""#,
            ),
            (
                &" ".repeat(crate::MAX_FILE_BYTES as usize + 1),
                "exceeds 1 MiB",
            ),
        ] {
            repository.write("package.json", source);
            let error = discover(&repository.0, &recipe(".")).unwrap_err();
            assert!(error.to_string().contains("package.json"), "{error}");
            assert!(error.to_string().contains(message), "{error}");
        }
        repository.write("Cargo.toml", "[dependencies]\naxum = false");
        let error = discover(&repository.0, &recipe(".")).unwrap_err();
        assert!(
            error.to_string().contains(r#"dependency "axum""#),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_directories_manifests_and_workspace_paths() {
        use std::os::unix::fs::symlink;

        let repository = Repository::new();
        let other = Repository::new();
        other.write("Cargo.toml", "[workspace.dependencies]\naxum = '1'");
        fs::create_dir(repository.0.join("app")).unwrap();
        symlink(&other.0, repository.0.join("linked")).unwrap();
        symlink(
            other.0.join("Cargo.toml"),
            repository.0.join("app/Cargo.toml"),
        )
        .unwrap();
        assert!(discover(&repository.0.join("linked/."), &recipe(".")).is_err());
        assert!(discover(&repository.0, &recipe("linked")).is_err());
        assert!(discover(&repository.0, &recipe("app")).is_err());

        fs::remove_file(repository.0.join("app/Cargo.toml")).unwrap();
        repository.write(
            "app/Cargo.toml",
            "[package]\nworkspace = '../linked/..'\n[dependencies]\naxum.workspace = true",
        );
        let error = discover(&repository.0, &recipe("app")).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(r#"without symlinks at "linked""#),
            "{error}"
        );
    }
}
