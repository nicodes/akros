#![forbid(unsafe_code)]

mod document;
pub mod expression;
pub mod ingredients;
mod pin;
pub mod proof;
mod recipe;
pub mod sha256;
pub use recipe::Recipe;

pub use document::{accepts_dispatch_inputs, parse_toml, parse_yaml, read_toml, read_yaml};
pub use pin::{ACTION, PIN_PATH, Pin, ReleaseTag, is_commit_sha};

use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path};

pub const CONFIG_PATH: &str = "akros.toml";
const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct Error {
    location: String,
    message: String,
    line: Option<usize>,
}

impl Error {
    fn new(location: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            location: location.into(),
            message: message.into(),
            line: None,
        }
    }

    pub fn line(&self) -> Option<usize> {
        self.line
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.location, self.message)
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub name: String,
    pub kind: String,
    pub component: String,
}

impl Project {
    pub fn validate(&self) -> Result<(), Error> {
        if !matches!(
            self.kind.as_str(),
            "foundation" | "tool" | "package" | "product" | "support"
        ) {
            return Err(Error::new(
                "akros.toml:project.kind",
                "expected foundation, tool, package, product or support",
            ));
        }
        for (field, value) in [("name", &self.name), ("component", &self.component)] {
            if value.trim().is_empty()
                || value.trim() != value
                || value.len() > 128
                || value.chars().any(char::is_control)
            {
                return Err(Error::new(
                    format!("akros.toml:project.{field}"),
                    "expected a trimmed, nonempty label up to 128 bytes without control characters",
                ));
            }
        }
        Ok(())
    }
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({"name":self.name,"kind":self.kind,"component":self.component})
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Input {
    pub project: Option<Project>,
    pub version: u32,
    stack: Option<Stack>,
    recipes: Option<Vec<Recipe>>,
    sdks: Option<Vec<Sdk>>,
    managed_tests: Option<bool>,
    pub delivery: Option<Delivery>,
    pub stack_version: Option<u32>,
    components: Option<Vec<Sdk>>,
    #[serde(default)]
    pub tool_versions: BTreeMap<String, String>,
    pub test_order: Option<TestOrder>,
    #[serde(default)]
    pub merge: MergePolicy,
    #[serde(default)]
    pub check: CheckPolicy,
    #[serde(default)]
    workflows: Workflows,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    pub project: Option<Project>,
    pub version: u32,
    pub stack: Stack,
    pub recipes: Vec<Recipe>,
    pub resolved: BTreeMap<String, Vec<ingredients::Ingredient>>,
    pub workspace_inputs: BTreeMap<String, BTreeSet<String>>,
    pub delivery: Option<Delivery>,
    pub stack_version: Option<u32>,
    pub components: Vec<Sdk>,
    pub tool_versions: BTreeMap<String, String>,
    pub test_order: Option<TestOrder>,
    pub merge: MergePolicy,
    pub check: CheckPolicy,
    pub workflows: Workflows,
}

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Workflows {
    pub ci: Option<CiWorkflow>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CiWorkflow {
    GodotAddon,
    RustCliNative,
    JavascriptPackage,
}

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct TestOrder {
    pub first: Vec<String>,
    pub last: Vec<String>,
}

impl Config {
    pub fn parse(source: &str) -> Result<Self, Error> {
        let decoder = toml::de::Deserializer::parse(source)
            .map_err(|error| Error::new(CONFIG_PATH, error.message()))?;
        let raw: Input = serde_path_to_error::deserialize(decoder).map_err(|error| {
            let location = format!("{CONFIG_PATH}:{}", error.path());
            Error::new(location, error.into_inner().message())
        })?;
        let (stack, recipes, stack_version, components) = match raw.version {
            1 if raw.recipes.is_none() && raw.managed_tests.is_none() && raw.sdks.is_none() => (
                raw.stack
                    .ok_or_else(|| Error::new("akros.toml:stack", "missing stack"))?,
                vec![],
                raw.stack_version,
                raw.components.unwrap_or_default(),
            ),
            2 if raw.stack.is_none() && raw.stack_version.is_none() && raw.components.is_none() => {
                let recipes = raw.recipes.unwrap_or_default();
                recipe::validate(&recipes)?;
                (
                    Stack::Recipes,
                    recipes,
                    raw.managed_tests.unwrap_or(false).then_some(1),
                    raw.sdks.unwrap_or_default(),
                )
            }
            _ => {
                return Err(Error::new(
                    "akros.toml:version",
                    "use version 1 with stack, or version 2 with recipes, managed_tests and sdks",
                ));
            }
        };
        let config = Self {
            project: raw.project,
            version: raw.version,
            stack,
            recipes,
            resolved: BTreeMap::new(),
            workspace_inputs: BTreeMap::new(),
            delivery: raw.delivery,
            stack_version,
            components,
            tool_versions: raw.tool_versions,
            test_order: raw.test_order,
            merge: raw.merge,
            check: raw.check,
            workflows: raw.workflows,
        };
        config.validate()?;
        Ok(config)
    }

    pub fn load(root: &Path) -> Result<Self, Error> {
        let mut config = Self::parse(&read_text(root, CONFIG_PATH)?)?;
        for r in &config.recipes {
            let inputs = config.workspace_inputs.entry(r.id()).or_default();
            let discovered = ingredients::discover_with_inputs(root, r, inputs)?;
            if let Some(manifest) = r.manifest()
                && !root
                    .join(&r.path)
                    .join(manifest)
                    .symlink_metadata()
                    .is_ok_and(|meta| meta.is_file())
            {
                return Err(Error::new(
                    format!("akros.toml:recipes.{}.path", r.id()),
                    format!("{} requires {manifest} in {}", r.name, r.path),
                ));
            }
            config.resolved.insert(r.id(), discovered);
        }
        for (index, exemption) in config.check.allow.iter().enumerate() {
            let location = format!("{CONFIG_PATH}:check.allow[{index}].path");
            let exists = root.join(&exemption.path).try_exists().map_err(|error| {
                Error::new(
                    &location,
                    format!("could not check {}: {error}", exemption.path),
                )
            })?;
            let missing_workflow = exemption.rule == Rule::Structure
                && exemption
                    .path
                    .strip_prefix(".github/workflows/")
                    .is_some_and(|name| {
                        config
                            .stack
                            .required_workflows(config.delivery)
                            .contains(&name)
                    });
            if !exists && !missing_workflow {
                return Err(Error::new(
                    location,
                    format!("{} does not exist", exemption.path),
                ));
            }
        }
        Ok(config)
    }

    pub fn managed_sdk_tools(&self) -> impl Iterator<Item = &'static str> + '_ {
        let mut tools = Vec::new();
        if self.stack_version.is_some() {
            tools.extend(self.stack.sdk_tools().iter().copied());
            for recipe in &self.recipes {
                tools.extend(recipe.sdk_tools().iter().copied());
            }
        }
        tools.extend(self.components.iter().map(|sdk| sdk.tool()));
        let mut seen = BTreeSet::new();
        tools.into_iter().filter(move |name| seen.insert(*name))
    }

    pub fn recipe_report(&self) -> serde_json::Value {
        serde_json::Value::Array(
            self.recipes
                .iter()
                .map(|recipe| {
                    let id = recipe.id();
                    serde_json::json!({"id":id,"name":recipe.name,"path":recipe.path,
                "sdks":recipe.sdk_tools(),"ingredients":self.resolved.get(&id),
                "workspace_inputs": self.workspace_inputs.get(&id),"exclude":recipe.exclude})
                })
                .collect(),
        )
    }

    pub fn test_command(&self) -> &'static str {
        if self.version == 2 {
            "akros recipe test"
        } else {
            "akros stack test"
        }
    }

    fn validate(&self) -> Result<(), Error> {
        if let Some(project) = &self.project {
            project.validate()?;
        }
        if let Some(workflow) = self.workflows.ci {
            let (profile, recipe) = match workflow {
                CiWorkflow::GodotAddon => ("godot-addon", "godot-addon"),
                CiWorkflow::RustCliNative => ("rust-cli-native", "rust-cli"),
                CiWorkflow::JavascriptPackage => ("javascript-package", "github-actions"),
            };
            if !self.recipes.iter().any(|entry| entry.name == recipe) {
                return Err(Error::new(
                    "akros.toml:workflows.ci",
                    format!("{profile} CI requires a version 2 {recipe} recipe"),
                ));
            }
        }
        if self.delivery.is_some() && !self.stack.supports_delivery() {
            return Err(Error::new(
                format!("{CONFIG_PATH}:delivery"),
                "Komizo delivery requires godot-game or react-native",
            ));
        }
        if self.stack_version.is_some_and(|v| v != 1) {
            return Err(Error::new(
                format!("{CONFIG_PATH}:stack_version"),
                "expected stack version 1",
            ));
        }
        if self.test_order.is_some() && self.stack_version.is_none() {
            return Err(Error::new(
                format!("{CONFIG_PATH}:test_order"),
                if self.version == 2 {
                    "set managed_tests = true to order managed test groups"
                } else {
                    "set stack_version = 1 to order managed test groups"
                },
            ));
        }
        let mut components = BTreeSet::new();
        for (index, sdk) in self.components.iter().enumerate() {
            if !components.insert(sdk.tool()) {
                return Err(Error::new(
                    format!(
                        "{CONFIG_PATH}:{}[{index}]",
                        if self.version == 2 {
                            "sdks"
                        } else {
                            "components"
                        }
                    ),
                    "duplicate SDK component",
                ));
            }
        }
        for (tool, version) in &self.tool_versions {
            let location = format!("{CONFIG_PATH}:tool_versions.{tool}");
            if tool.is_empty() || tool.starts_with('-') || tool.chars().any(char::is_whitespace) {
                return Err(Error::new(location, "expected a Mise tool name"));
            }
            if version.is_empty() || version.chars().any(char::is_whitespace) {
                return Err(Error::new(
                    location,
                    "expected a nonempty exact version string",
                ));
            }
            if matches!(
                tool.as_str(),
                "github:nicodes/akros" | "github:nicodes/komizo"
            ) || self.managed_sdk_tools().any(|sdk| sdk == tool)
                || (tool == "godot" && self.managed_sdk_tools().any(|sdk| sdk == Sdk::Godot.tool()))
            {
                return Err(Error::new(
                    location,
                    "tool version is already managed by Akros",
                ));
            }
        }
        if !(1..=20).contains(&self.merge.max_group_size) {
            return Err(Error::new(
                format!("{CONFIG_PATH}:merge.max_group_size"),
                "expected an integer between 1 and 20",
            ));
        }
        for (key, values) in [
            ("sensitive", &self.merge.sensitive),
            ("managed", &self.merge.managed),
            ("required_checks", &self.merge.required_checks),
        ] {
            let mut unique = BTreeSet::new();
            for (index, value) in values.iter().enumerate() {
                if value.trim().is_empty() || !unique.insert(value) {
                    return Err(Error::new(
                        format!("{CONFIG_PATH}:merge.{key}[{index}]"),
                        "expected a nonempty, unique value",
                    ));
                }
            }
        }
        let mut unique = BTreeSet::new();
        for (index, exemption) in self.check.allow.iter().enumerate() {
            exemption.validate(index)?;
            if !unique.insert((
                exemption.rule,
                &exemption.path,
                &exemption.job,
                &exemption.task,
            )) {
                return Err(Error::new(
                    format!("{CONFIG_PATH}:check.allow[{index}]"),
                    "duplicate rule, path, and scope",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Sdk {
    Rust,
    Node,
    Bun,
    Godot,
}

impl Sdk {
    pub const fn tool(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Node => "node",
            Self::Bun => "bun",
            Self::Godot => "github:godotengine/godot",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Stack {
    RustCli,
    ReactNative,
    GodotGame,
    GodotAddon,
    GithubActions,
    #[serde(skip)]
    Recipes,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    Komizo,
}

impl Stack {
    pub const fn sdk_tools(self) -> &'static [&'static str] {
        const RUST: &[&str] = &[Sdk::Rust.tool()];
        const REACT_NATIVE: &[&str] = &[Sdk::Node.tool(), Sdk::Bun.tool()];
        const GODOT: &[&str] = &[Sdk::Godot.tool()];
        match self {
            Self::RustCli => RUST,
            Self::ReactNative => REACT_NATIVE,
            Self::GodotGame | Self::GodotAddon => GODOT,
            Self::GithubActions => &["actionlint"],
            Self::Recipes => &[],
        }
    }

    pub fn supports_delivery(self) -> bool {
        matches!(self, Self::GodotGame | Self::ReactNative | Self::Recipes)
    }

    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::RustCli,
            Self::ReactNative,
            Self::GodotGame,
            Self::GodotAddon,
            Self::GithubActions,
        ]
        .into_iter()
        .find(|stack| stack.as_str() == name)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RustCli => "rust-cli",
            Self::ReactNative => "react-native",
            Self::GodotGame => "godot-game",
            Self::GodotAddon => "godot-addon",
            Self::GithubActions => "github-actions",
            Self::Recipes => "recipes",
        }
    }

    pub fn required_workflows(self, delivery: Option<Delivery>) -> &'static [&'static str] {
        match self {
            Self::RustCli | Self::GodotAddon | Self::GithubActions => {
                &["ci.yml", "release.yml", "merge.yml"]
            }
            Self::GodotGame | Self::ReactNative | Self::Recipes if delivery.is_none() => {
                &["ci.yml", "merge.yml"]
            }
            Self::GodotGame | Self::ReactNative | Self::Recipes => {
                &["ci.yml", "deploy.yml", "ops.yml", "merge.yml"]
            }
        }
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct MergePolicy {
    pub mode: MergeMode,
    pub akros: Option<MergeMode>,
    pub validate_stale: bool,
    pub max_group_size: u8,
    pub sensitive: Vec<String>,
    pub managed: Vec<String>,
    pub required_checks: Vec<String>,
}

impl Default for MergePolicy {
    fn default() -> Self {
        Self {
            mode: MergeMode::Auto,
            akros: None,
            validate_stale: false,
            max_group_size: 10,
            sensitive: Vec::new(),
            managed: Vec::new(),
            required_checks: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MergeMode {
    Auto,
    Review,
}

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct CheckPolicy {
    pub blacksmith: bool,
    pub allow: Vec<Exemption>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Exemption {
    pub rule: Rule,
    pub path: String,
    pub reason: String,
    pub job: Option<String>,
    pub task: Option<String>,
}

impl Exemption {
    fn validate(&self, index: usize) -> Result<(), Error> {
        let location = format!("{CONFIG_PATH}:check.allow[{index}]");
        if !self.rule.exemptible() {
            return Err(Error::new(
                format!("{location}.rule"),
                "rule cannot be exempted",
            ));
        }
        if !is_relative_path(&self.path) {
            return Err(Error::new(
                format!("{location}.path"),
                "expected a repository-relative path",
            ));
        }
        if self.job.as_deref().is_some_and(|job| {
            job.trim().is_empty() || !self.path.starts_with(".github/workflows/")
        }) || self
            .task
            .as_deref()
            .is_some_and(|task| task.trim().is_empty() || self.path != "mise.toml")
        {
            return Err(Error::new(
                &location,
                "scope a workflow exemption to a job or a Mise exemption to a task",
            ));
        }
        if self.reason.trim().is_empty() {
            return Err(Error::new(
                format!("{location}.reason"),
                "a written reason is required",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Ord, PartialOrd, PartialEq, Eq)]
#[serde(rename = "rule ID")]
pub enum Rule {
    #[serde(rename = "C-TASKS")]
    Tasks,
    #[serde(rename = "C-HELP")]
    Help,
    #[serde(rename = "C-NOBUILD")]
    NoBuild,
    #[serde(rename = "C-NOEMPTY")]
    NoEmpty,
    #[serde(rename = "C-PIN")]
    Pin,
    #[serde(rename = "C-NOREUSE")]
    NoReuse,
    #[serde(rename = "C-SHA")]
    Sha,
    #[serde(rename = "C-PERMS")]
    Permissions,
    #[serde(rename = "C-SECRETS")]
    Secrets,
    #[serde(rename = "C-PRT")]
    PullRequestTarget,
    #[serde(rename = "C-REFS")]
    Refs,
    #[serde(rename = "C-CHECKOUT")]
    Checkout,
    #[serde(rename = "C-STRUCT")]
    Structure,
    #[serde(rename = "C-RUNNERS")]
    Runners,
    #[serde(rename = "C-DEPENDABOT")]
    Dependabot,
    #[serde(rename = "C-DISPATCH")]
    Dispatch,
    #[serde(rename = "C-PARSE")]
    Parse,
    #[serde(rename = "C-DEPS-PATHS")]
    DependabotPaths,
    #[serde(rename = "C-IMAGES")]
    Images,
    #[serde(rename = "C-ZERO")]
    Zero,
    #[serde(rename = "C-MISE")]
    Mise,
    #[serde(rename = "C-MISE-VERSION")]
    MiseVersion,
    #[serde(rename = "C-TASK-SHAPE")]
    TaskShape,
    #[serde(rename = "C-MERGE-CHECKS")]
    MergeChecks,
    #[serde(rename = "C-MERGE-SKIPPED")]
    MergeSkipped,
    #[serde(rename = "C-CACHE-MODE")]
    CacheMode,
    #[serde(rename = "C-WORKFLOW-DRIFT")]
    WorkflowDrift,
    #[serde(rename = "C-PREVIEW-QUEUE")]
    PreviewQueue,
    #[serde(rename = "C-PREVIEW-BYTES")]
    PreviewBytes,
    #[serde(rename = "C-PREVIEW-PLAN")]
    PreviewPlan,
    #[serde(rename = "C-PREVIEW-ACTION")]
    PreviewAction,
    #[serde(rename = "C-DOC")]
    Documentation,
}

impl Rule {
    pub fn id(self) -> &'static str {
        match self {
            Self::Tasks => "C-TASKS",
            Self::Help => "C-HELP",
            Self::NoBuild => "C-NOBUILD",
            Self::NoEmpty => "C-NOEMPTY",
            Self::Pin => "C-PIN",
            Self::NoReuse => "C-NOREUSE",
            Self::Sha => "C-SHA",
            Self::Permissions => "C-PERMS",
            Self::Secrets => "C-SECRETS",
            Self::PullRequestTarget => "C-PRT",
            Self::Refs => "C-REFS",
            Self::Checkout => "C-CHECKOUT",
            Self::Structure => "C-STRUCT",
            Self::Runners => "C-RUNNERS",
            Self::Dependabot => "C-DEPENDABOT",
            Self::Dispatch => "C-DISPATCH",
            Self::Parse => "C-PARSE",
            Self::DependabotPaths => "C-DEPS-PATHS",
            Self::Images => "C-IMAGES",
            Self::Zero => "C-ZERO",
            Self::Mise => "C-MISE",
            Self::MiseVersion => "C-MISE-VERSION",
            Self::TaskShape => "C-TASK-SHAPE",
            Self::MergeChecks => "C-MERGE-CHECKS",
            Self::MergeSkipped => "C-MERGE-SKIPPED",
            Self::CacheMode => "C-CACHE-MODE",
            Self::WorkflowDrift => "C-WORKFLOW-DRIFT",
            Self::PreviewQueue => "C-PREVIEW-QUEUE",
            Self::PreviewBytes => "C-PREVIEW-BYTES",
            Self::PreviewPlan => "C-PREVIEW-PLAN",
            Self::PreviewAction => "C-PREVIEW-ACTION",
            Self::Documentation => "C-DOC",
        }
    }

    pub fn exemptible(self) -> bool {
        matches!(
            self,
            Self::NoBuild
                | Self::Permissions
                | Self::Structure
                | Self::Runners
                | Self::Images
                | Self::DependabotPaths
                | Self::MergeSkipped
                | Self::CacheMode
        )
    }
}

pub fn is_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':'])
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
        && Path::new(path)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn read_text(root: &Path, name: &str) -> Result<String, Error> {
    let path = root.join(name);
    let file = File::open(&path).map_err(|error| Error::new(name, error.to_string()))?;
    let mut buffer = String::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_string(&mut buffer)
        .map_err(|error| Error::new(name, error.to_string()))?;
    if buffer.len() as u64 > MAX_FILE_BYTES {
        return Err(Error::new(name, "file exceeds 1 MiB"));
    }
    Ok(buffer)
}
