use crate::{Delivery, Error, Recipe, ReleaseTag, is_commit_sha};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Workflows {
    pub ci: Option<CiWorkflow>,
    pub merge: Option<MergeWorkflow>,
    pub release: Option<ReleaseWorkflow>,
    pub deploy: Option<DeployWorkflow>,
    pub security: Option<SecurityWorkflow>,
    pub documentation: Option<DocumentationWorkflow>,
    pub maintenance: Option<MaintenanceWorkflow>,
    pub preview_signal: Option<PreviewSignalRunner>,
    pub source_checks: Option<SourceChecksWorkflow>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SourceChecksWorkflow {
    BashScript,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum PreviewSignalRunner {
    #[serde(rename = "blacksmith-2vcpu-ubuntu-2404")]
    Blacksmith,
    #[serde(rename = "ubuntu-24.04")]
    Ubuntu,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum MaintenanceWorkflow {
    Tools { schedule: MaintenanceToolsSchedule },
    ToolsAndPackages {},
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum MaintenanceToolsSchedule {
    Daily,
    Monday,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DocumentationWorkflow {
    #[serde(default)]
    pub history: DocumentationHistory,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DocumentationHistory {
    #[default]
    PrivacyAware,
    Full,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CiWorkflow {
    GodotAddon,
    #[serde(rename = "godot-addon-20-minutes")]
    GodotAddon20Minutes,
    #[serde(rename = "godot-addon-40-minutes-setup-token")]
    GodotAddon40MinutesSetupToken,
    GodotAppSourceBound,
    RustCliNative,
    RustCliNativeSixPlatform,
    #[serde(rename = "rust-cli-native-six-platform-macos-15")]
    RustCliNativeSixPlatformMacos15,
    #[serde(rename = "rust-cli-native-six-platform-macos-15-windows-cache")]
    RustCliNativeSixPlatformMacos15WindowsCache,
    JavascriptPackage,
    #[serde(untagged)]
    Configured(CiOptions),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum CiOptions {
    WebsiteCheck(WebsiteCheck),
    WebsiteCheckInline {},
    PreparedApplication(PreparedApplication),
    RustCliNativeFourPlatform(NativeFourPlatform),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NativeFourPlatform {
    pub advisory_env: NativeAdvisoryEnv,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(try_from = "String")]
pub struct NativeAdvisoryEnv(String);

impl NativeAdvisoryEnv {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for NativeAdvisoryEnv {
    type Error = &'static str;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        let invalid = "expected an uppercase product prefix followed by _RUN_ADVISORIES";
        let prefix = name.strip_suffix("_RUN_ADVISORIES").ok_or(invalid)?;
        if !prefix
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_uppercase)
            || prefix.len() > 32
            || !prefix
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
            || matches!(
                prefix,
                "AKROS" | "ACTIONS" | "CI" | "GITHUB" | "INPUT" | "MISE" | "RUNNER"
            )
        {
            return Err(invalid);
        }
        Ok(Self(name))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PreparedApplication {
    pub qualification_reports: QualificationReports,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum QualificationReports {
    BrowserIntegrationE2e,
    SecurityIntegration,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WebsiteCheck {
    pub context: WebsiteContext,
    pub artifact: Option<WebsiteArtifact>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum WebsiteContext {
    Test,
    Ci,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum WebsiteArtifact {
    TestedSite,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum MergeWorkflow {
    Ci,
    CiLegacy,
    CiDeployBlacksmith,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ReleaseWorkflow {
    GodotAddon(AddonRelease),
    RustCliNative(NativeCliRelease),
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NativeCliRelease {
    pub binary: String,
    pub baseline: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum DeployWorkflow {
    KomizoPrivateFixture(PrivateFixtureDeploy),
    KomizoPrivateGame(PrivateGameDeploy),
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SecurityWorkflow {
    RustCliNative {
        daily_at_utc: DailyUtcTime,
    },
    DependencyAdvisory {
        daily_at_utc: DailyUtcTime,
    },
    WebsiteAdvisory {
        daily_at_utc: DailyUtcTime,
        task: WebsiteAdvisoryTask,
    },
    GodotAddon {
        daily_at_utc: DailyUtcTime,
        timeout_minutes: u16,
        preparation: GodotSecurityPreparation,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum WebsiteAdvisoryTask {
    #[serde(rename = "test:security")]
    TestSecurity,
    Vuln,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum GodotSecurityPreparation {
    MiseLocked,
    NpmCi,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(try_from = "String")]
pub struct DailyUtcTime {
    hour: u8,
    minute: u8,
}

impl TryFrom<String> for DailyUtcTime {
    type Error = &'static str;

    fn try_from(input: String) -> Result<Self, Self::Error> {
        const INVALID: &str = "Expected a daily UTC time in HH:MM format";
        let (hour, minute) = input.split_once(':').ok_or(INVALID)?;
        let component = |part: &str, max| {
            if part.len() != 2 || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(INVALID);
            }
            part.parse::<u8>()
                .ok()
                .filter(|&value| value <= max)
                .ok_or(INVALID)
        };
        Ok(Self {
            hour: component(hour, 23)?,
            minute: component(minute, 59)?,
        })
    }
}

impl DailyUtcTime {
    pub fn cron(&self) -> String {
        format!("{} {} * * *", self.minute, self.hour)
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PrivateFixtureDeploy {
    pub komizo_ref: String,
    pub application: String,
    pub core_ref: String,
    pub core_release: String,
    pub backup_ref: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PrivateGameDeploy {
    pub komizo_ref: String,
    pub application: String,
    pub deployment_url: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AddonRelease {
    pub addon: String,
    pub environment: Option<String>,
    #[serde(default = "default_prefix")]
    pub tag_prefix: String,
    #[serde(default)]
    pub mode: ReleaseMode,
    #[serde(default)]
    pub initial: ReleaseInitial,
    #[serde(default)]
    pub resume: bool,
    #[serde(default = "default_checksum")]
    pub checksum: bool,
    #[serde(default = "default_validation_timeout")]
    pub validation_timeout: u16,
    #[serde(default = "default_publish_timeout")]
    pub publish_timeout: u16,
    #[serde(default)]
    pub evidence_assets: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ReleaseMode {
    #[default]
    Bump,
    Plugin,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ReleaseInitial {
    #[default]
    First,
    Bump,
}

fn default_prefix() -> String {
    "v".to_owned()
}

fn default_checksum() -> bool {
    true
}

fn default_validation_timeout() -> u16 {
    20
}

fn default_publish_timeout() -> u16 {
    10
}

impl Workflows {
    pub(super) fn validate(
        &self,
        version: u32,
        recipes: &[Recipe],
        delivery: Option<Delivery>,
    ) -> Result<(), Error> {
        if let Some(ci) = &self.ci {
            ci.validate(version, recipes)?;
        }
        if self.merge.is_some() && version != 2 {
            return Err(Error::new(
                "akros.toml:workflows.merge",
                "Generated merge requires configuration version 2",
            ));
        }
        if self.merge == Some(MergeWorkflow::CiDeployBlacksmith)
            && delivery != Some(Delivery::Komizo)
        {
            return Err(Error::new(
                "akros.toml:workflows.merge",
                "The ci-deploy-blacksmith profile requires delivery = \"komizo\"",
            ));
        }
        match &self.release {
            Some(ReleaseWorkflow::GodotAddon(release)) => {
                if !recipes
                    .iter()
                    .any(|recipe| recipe.name == "godot-addon" && recipe.path == "addon")
                {
                    return Err(Error::new(
                        "akros.toml:workflows.release",
                        "Generated add-on release requires a version 2 godot-addon recipe at addon",
                    ));
                }
                release.validate()?;
            }
            Some(ReleaseWorkflow::RustCliNative(release)) => {
                if version != 2
                    || !recipes
                        .iter()
                        .any(|recipe| recipe.name == "rust-cli" && recipe.path == ".")
                {
                    return Err(Error::new(
                        "akros.toml:workflows.release",
                        "Generated native CLI release requires a version 2 rust-cli recipe at .",
                    ));
                }
                release.validate()?;
            }
            None => {}
        }
        if let Some(deploy) = &self.deploy {
            if version != 2 || delivery != Some(Delivery::Komizo) {
                let profile = match deploy {
                    DeployWorkflow::KomizoPrivateFixture(_) => "private fixture",
                    DeployWorkflow::KomizoPrivateGame(_) => "private game",
                };
                return Err(Error::new(
                    "akros.toml:workflows.deploy",
                    format!(
                        "Generated {profile} Deploy requires version 2 with delivery = \"komizo\""
                    ),
                ));
            }
            match deploy {
                DeployWorkflow::KomizoPrivateFixture(deploy) => deploy.validate()?,
                DeployWorkflow::KomizoPrivateGame(deploy) => deploy.validate(recipes)?,
            }
        }
        match &self.security {
            Some(SecurityWorkflow::RustCliNative { .. })
                if version != 2
                    || !recipes
                        .iter()
                        .any(|recipe| recipe.name == "rust-cli" && recipe.path == ".") =>
            {
                return Err(Error::new(
                    "akros.toml:workflows.security",
                    "Generated native Security requires a version 2 rust-cli recipe at .",
                ));
            }
            Some(SecurityWorkflow::DependencyAdvisory { .. }) if version != 2 => {
                return Err(Error::new(
                    "akros.toml:workflows.security",
                    "Generated dependency advisory Security requires configuration version 2",
                ));
            }
            Some(SecurityWorkflow::WebsiteAdvisory { .. })
                if version != 2
                    || !recipes
                        .iter()
                        .any(|recipe| recipe.name == "typescript-website") =>
            {
                return Err(Error::new(
                    "akros.toml:workflows.security",
                    "Generated website advisory Security requires a version 2 typescript-website recipe",
                ));
            }
            Some(SecurityWorkflow::GodotAddon {
                timeout_minutes, ..
            }) => {
                if version != 2 || !recipes.iter().any(|recipe| recipe.name == "godot-addon") {
                    return Err(Error::new(
                        "akros.toml:workflows.security",
                        "Generated Godot add-on Security requires a version 2 godot-addon recipe",
                    ));
                }
                if !(1..=180).contains(timeout_minutes) {
                    return Err(Error::new(
                        "akros.toml:workflows.security.timeout_minutes",
                        "Expected a timeout from 1 to 180 minutes",
                    ));
                }
            }
            _ => {}
        }
        if self.documentation.is_some() && version != 2 {
            return Err(Error::new(
                "akros.toml:workflows.documentation",
                "Generated Documentation policy requires configuration version 2",
            ));
        }
        if self.maintenance.is_some() && version != 2 {
            return Err(Error::new(
                "akros.toml:workflows.maintenance",
                "Generated Maintenance requires configuration version 2",
            ));
        }
        if self.source_checks.is_some() && version != 2 {
            return Err(Error::new(
                "akros.toml:workflows.source_checks",
                "Generated Source checks requires configuration version 2",
            ));
        }
        if self.preview_signal.is_some() && (version != 2 || delivery != Some(Delivery::Komizo)) {
            return Err(Error::new(
                "akros.toml:workflows.preview_signal",
                "Generated Preview signal requires version 2 with delivery = \"komizo\"",
            ));
        }
        Ok(())
    }
}

impl CiWorkflow {
    fn validate(&self, version: u32, recipes: &[Recipe]) -> Result<(), Error> {
        let (profile, recipe) = match self {
            Self::GodotAddon => ("godot-addon", "godot-addon"),
            Self::GodotAddon20Minutes => ("godot-addon-20-minutes", "godot-addon"),
            Self::GodotAddon40MinutesSetupToken => {
                ("godot-addon-40-minutes-setup-token", "godot-addon")
            }
            Self::GodotAppSourceBound => {
                if recipes
                    .iter()
                    .any(|entry| entry.name == "godot-app" && entry.path == "app")
                {
                    return Ok(());
                }
                return Err(Error::new(
                    "akros.toml:workflows.ci",
                    "godot-app-source-bound CI requires a version 2 godot-app recipe at app",
                ));
            }
            Self::RustCliNative => ("rust-cli-native", "rust-cli"),
            Self::Configured(CiOptions::RustCliNativeFourPlatform(_)) => {
                ("rust-cli-native-four-platform", "rust-cli")
            }
            Self::RustCliNativeSixPlatform => ("rust-cli-native-six-platform", "rust-cli"),
            Self::RustCliNativeSixPlatformMacos15 => {
                ("rust-cli-native-six-platform-macos-15", "rust-cli")
            }
            Self::RustCliNativeSixPlatformMacos15WindowsCache => (
                "rust-cli-native-six-platform-macos-15-windows-cache",
                "rust-cli",
            ),
            Self::JavascriptPackage => ("javascript-package", "github-actions"),
            Self::Configured(CiOptions::WebsiteCheck(_) | CiOptions::WebsiteCheckInline {}) => {
                if recipes.iter().any(|entry| {
                    entry.path == "."
                        && matches!(entry.name.as_str(), "github-actions" | "typescript-website")
                }) {
                    return Ok(());
                }
                return Err(Error::new(
                    "akros.toml:workflows.ci",
                    "website-check CI requires a version 2 github-actions or typescript-website recipe at the repository root",
                ));
            }
            Self::Configured(CiOptions::PreparedApplication(_)) => {
                if version == 2 {
                    return Ok(());
                }
                return Err(Error::new(
                    "akros.toml:workflows.ci",
                    "prepared-application CI requires configuration version 2",
                ));
            }
        };
        if !recipes.iter().any(|entry| entry.name == recipe) {
            return Err(Error::new(
                "akros.toml:workflows.ci",
                format!("{profile} CI requires a version 2 {recipe} recipe"),
            ));
        }
        Ok(())
    }
}

impl NativeCliRelease {
    fn validate(&self) -> Result<(), Error> {
        if !token(&self.binary) {
            return Err(Error::new(
                "akros.toml:workflows.release.binary",
                "Expected an archive stem starting with a letter or digit and containing only ASCII letters, digits, dots, hyphens or underscores",
            ));
        }
        if ReleaseTag::parse(&format!("v{}", self.baseline)).is_err()
            || self
                .baseline
                .split('.')
                .any(|part| part.parse::<u64>().is_err())
        {
            return Err(Error::new(
                "akros.toml:workflows.release.baseline",
                "Expected a stable semantic version in X.Y.Z format",
            ));
        }
        Ok(())
    }
}

impl PrivateFixtureDeploy {
    fn validate(&self) -> Result<(), Error> {
        let invalid =
            |field, message| Error::new(format!("akros.toml:workflows.deploy.{field}"), message);
        for (field, sha) in [
            ("komizo_ref", &self.komizo_ref),
            ("core_ref", &self.core_ref),
            ("backup_ref", &self.backup_ref),
        ] {
            if !is_commit_sha(sha) {
                return Err(invalid(
                    field,
                    "Expected a lowercase 40-character commit SHA",
                ));
            }
        }
        if ReleaseTag::parse(&self.core_release).is_err() {
            return Err(invalid(
                "core_release",
                "Expected a release tag in vX.Y.Z format",
            ));
        }
        validate_application(&self.application)
    }
}

impl PrivateGameDeploy {
    fn validate(&self, recipes: &[Recipe]) -> Result<(), Error> {
        if !recipes.iter().any(|recipe| recipe.name == "godot-app") {
            return Err(Error::new(
                "akros.toml:workflows.deploy",
                "Generated private game Deploy requires a godot-app recipe",
            ));
        }
        if !is_commit_sha(&self.komizo_ref) {
            return Err(Error::new(
                "akros.toml:workflows.deploy.komizo_ref",
                "Expected a lowercase 40-character commit SHA",
            ));
        }
        validate_application(&self.application)?;
        if !is_https_root(&self.deployment_url) {
            return Err(Error::new(
                "akros.toml:workflows.deploy.deployment_url",
                "Expected an HTTPS domain followed by a single slash",
            ));
        }
        Ok(())
    }
}

fn validate_application(application: &str) -> Result<(), Error> {
    if application.len() > 63
        || !application
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_lowercase)
        || !application
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(Error::new(
            "akros.toml:workflows.deploy.application",
            "Expected a Komizo application name of up to 63 lowercase letters, digits or hyphens",
        ));
    }
    Ok(())
}

fn is_https_root(url: &str) -> bool {
    url.strip_prefix("https://")
        .and_then(|rest| rest.strip_suffix('/'))
        .is_some_and(|host| {
            host.len() <= 253
                && host.contains('.')
                && host.split('.').all(|label| {
                    (1..=63).contains(&label.len())
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                })
        })
}

impl AddonRelease {
    fn validate(&self) -> Result<(), Error> {
        let invalid =
            |field, message| Error::new(format!("akros.toml:workflows.release.{field}"), message);
        let addon_name = self
            .addon
            .strip_prefix('@')
            .and_then(|name| name.split_once('_'));
        if self.addon.len() > 120
            || !addon_name.is_some_and(|(owner, package)| token(owner) && token(package))
        {
            return Err(invalid(
                "addon",
                "Expected an archive stem like @owner_package",
            ));
        }
        if !self.tag_prefix.ends_with('v') || !token(&self.tag_prefix) {
            return Err(invalid(
                "tag_prefix",
                "Expected a release prefix ending in v",
            ));
        }
        if self
            .environment
            .as_ref()
            .is_some_and(|name| name.len() > 64 || !token(name))
        {
            return Err(invalid(
                "environment",
                "Expected a literal release environment name of up to 64 bytes",
            ));
        }
        for (field, timeout) in [
            ("validation_timeout", self.validation_timeout),
            ("publish_timeout", self.publish_timeout),
        ] {
            if !(1..=180).contains(&timeout) {
                return Err(invalid(field, "Expected a timeout from 1 to 180 minutes"));
            }
        }
        let mut seen = BTreeSet::new();
        if self.evidence_assets.len() > 32
            || self
                .evidence_assets
                .iter()
                .any(|name| !token(name) || name == "checksums.txt" || !seen.insert(name))
        {
            return Err(invalid(
                "evidence_assets",
                "Expected up to 32 distinct evidence basenames other than checksums.txt",
            ));
        }
        Ok(())
    }
}

fn token(value: &str) -> bool {
    value.len() <= 128
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}
