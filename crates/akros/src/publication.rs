pub(super) mod addon;
mod pe;
mod registry_retry;

use crate::github_artifacts::GitHubArtifacts;
use akros_merge::{Gh, GitHub};
use flate2::{Compression, GzBuilder};
use semver::Version;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CHECKSUMS: &str = "checksums.txt";

pub(super) fn package(arguments: &[OsString]) -> Result<()> {
    if arguments
        .first()
        .is_some_and(|argument| argument == "--verify-addon")
    {
        let flags = options(
            "akros package --verify-addon",
            arguments,
            &[
                "--verify-addon",
                "--script-uids",
                "--installed",
                "--embedded-addon",
            ],
        )?;
        let archive = Path::new(required(&flags, "--verify-addon")?);
        let uids = flags
            .get("--script-uids")
            .map_or(Ok(false), |value| value.parse())?;
        let embedded = enabled(flags.get("--embedded-addon"), "--embedded-addon")?;
        addon::verify_layout(&env::current_dir()?, archive, uids, embedded)?;
        if let Some(installed) = flags.get("--installed") {
            if embedded {
                return Err(
                    "Embedded add-on archives require the consumer installation root".into(),
                );
            }
            addon::verify_installed(archive, Path::new(installed))?;
        }
        println!("Verified {}", archive.display());
        return Ok(());
    }
    let options = options(
        "akros package",
        arguments,
        &[
            "--tag",
            "--output",
            "--binary",
            "--target",
            "--archive-files",
            "--static-windows-crt",
            "--addon",
            "--script-uids",
            "--embedded-addon",
        ],
    )?;
    token(required(&options, "--tag")?)?;
    let output = PathBuf::from(required(&options, "--output")?);
    if let Some(name) = options.get("--addon") {
        if [
            "--binary",
            "--target",
            "--archive-files",
            "--static-windows-crt",
        ]
        .iter()
        .any(|flag| options.contains_key(*flag))
        {
            return Err(
                "An addon archive uses its package manifest for contents and targets".into(),
            );
        }
        let uids = options
            .get("--script-uids")
            .map_or(Ok(false), |value| value.parse())?;
        let root = env::current_dir()?;
        let archive = if enabled(options.get("--embedded-addon"), "--embedded-addon")? {
            addon::package_layout(&root, name, &output, uids, true)?
        } else {
            addon::package(&root, name, &output, uids)?
        };
        println!("{}", archive.display());
        return Ok(());
    }
    if options.contains_key("--script-uids") || options.contains_key("--embedded-addon") {
        return Err("Add-on options require --addon".into());
    }
    let target = options.get("--target").map(String::as_str);
    let metadata = cargo_metadata()?;
    let names = workspace_binaries(&metadata);
    let name = match options.get("--binary") {
        Some(name) if names.contains(name.as_str()) => token(name)?,
        Some(_) => return Err("The selected binary is not in this Cargo workspace".into()),
        None if names.len() == 1 => token(names.iter().next().unwrap())?,
        None => return Err("Specify --binary for a workspace with multiple binaries".into()),
    };
    let mut directory = PathBuf::from(
        metadata["target_directory"]
            .as_str()
            .ok_or("Cargo metadata has no target directory")?,
    );
    let platform = if let Some(target) = target {
        let target = token(target)?;
        directory.push(target);
        target.to_owned()
    } else {
        let version = command_output(Command::new("rustc").arg("-vV"))?;
        version
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .ok_or("Rust compiler reported no host target")?
            .to_owned()
    };
    let (platform, arch, windows) = release_platform(&platform)?;
    let executable = if windows {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    let source = directory.join("release").join(&executable);
    if !source.symlink_metadata()?.is_file() {
        return Err(format!(
            "Expected a regular built executable at {}",
            source.display()
        )
        .into());
    }
    let static_crt = options
        .get("--static-windows-crt")
        .map_or(Ok(false), |value| value.parse())?;
    if windows && static_crt {
        pe::verify(&source, arch)?;
    }
    let documents = archive_files(
        &env::current_dir()?.canonicalize()?,
        options.get("--archive-files").map(String::as_str),
        &executable,
    )?;
    fs::create_dir_all(&output)?;
    let filename = format!(
        "{name}_{platform}_{arch}.{}",
        if windows { "zip" } else { "tar.gz" }
    );
    let staged = tempfile::NamedTempFile::new_in(&output)?;
    archive(staged.reopen()?, &source, &executable, windows, &documents)?;
    let digest = hash(staged.path())?;
    let mut assets = BTreeMap::from([(filename.clone(), digest)]);
    let installer = Path::new("install.sh");
    if installer.try_exists()? {
        let checksum = hash(installer)?;
        let mut copy = tempfile::NamedTempFile::new_in(&output)?;
        io::copy(&mut File::open(installer)?, &mut copy)?;
        copy.as_file().sync_all()?;
        copy.persist(output.join(installer))
            .map_err(|error| error.error)?;
        assets.insert("install.sh".to_owned(), checksum);
    }
    staged
        .persist(output.join(&filename))
        .map_err(|error| error.error)?;
    write_checksums(&output, assets)?;
    println!("{}", output.join(filename).display());
    Ok(())
}

fn write_checksums(output: &Path, assets: BTreeMap<String, String>) -> Result<()> {
    let manifest = tempfile::NamedTempFile::new_in(output)?;
    for (name, digest) in assets {
        writeln!(manifest.as_file(), "{digest}  {name}")?;
    }
    manifest
        .persist(output.join(CHECKSUMS))
        .map_err(|error| error.error)?;
    Ok(())
}

pub(super) fn release(arguments: &[OsString]) -> Result<()> {
    let (verb, arguments) = arguments
        .split_first()
        .ok_or("Expected release plan, accept, publish, or retry")?;
    match verb.to_str() {
        Some("plan") => plan(arguments),
        Some("retry") => registry_retry::run(arguments),
        Some("accept" | "publish") => {
            let options = options(
                if verb == "publish" {
                    "akros release publish"
                } else {
                    "akros release accept"
                },
                arguments,
                &[
                    "--tag",
                    "--assets",
                    "--addon",
                    "--metadata",
                    "--addon-checksum",
                    "--evidence-assets",
                    "--resume",
                    "--embedded-addon",
                    "--notes-file",
                    "--extra-assets",
                    "--current-main",
                ],
            )?;
            let tag = token(required(&options, "--tag")?)?;
            let directory = Path::new(required(&options, "--assets")?);
            let identity = ReleaseIdentity::from_workflow()?;
            let metadata = match options.get("--metadata").map(String::as_str) {
                None => None,
                Some("release.json") if !options.contains_key("--addon") => {
                    Some((identity.sha.as_str(), tag))
                }
                _ => return Err("Expected release.json metadata for a CLI release".into()),
            };
            let addon_asset = options
                .get("--addon")
                .map(|name| {
                    addon::validate_name(name)?;
                    Ok::<_, Box<dyn std::error::Error>>(format!("{name}.zip"))
                })
                .transpose()?;
            let embedded = enabled(options.get("--embedded-addon"), "--embedded-addon")?;
            if embedded && addon_asset.is_none() {
                return Err("Embedded publication requires an add-on name".into());
            }
            let checksum = match (
                addon_asset.as_ref(),
                options.get("--addon-checksum").map(String::as_str),
            ) {
                (Some(archive), Some("true")) => Some(format!("{archive}.sha256")),
                (Some(archive), None) if embedded => Some(format!("{archive}.sha256")),
                (_, None) => None,
                _ => return Err("The add-on checksum option requires an add-on and true".into()),
            };
            let mut extras: Vec<_> = match options.get("--evidence-assets") {
                Some(names) => names.split(',').map(token).collect::<Result<_>>()?,
                None => Vec::new(),
            };
            extras.extend(checksum.as_deref());
            let notes_file = options
                .get("--notes-file")
                .map(|name| token(name))
                .transpose()?;
            extras.extend(notes_file);
            let manifest_extras = match options.get("--extra-assets") {
                Some(names) if addon_asset.is_none() => {
                    let mut unique = BTreeSet::new();
                    for name in names.split(',') {
                        if !unique.insert(token(name)?) {
                            return Err("Declared extra release assets must be unique".into());
                        }
                    }
                    unique
                }
                Some(_) => return Err("Add-on companion files must use --evidence-assets".into()),
                None => BTreeSet::new(),
            };
            let mut verified =
                verified_assets(directory, &identity, metadata, &extras, &manifest_extras)?;
            let mut registry_asset = None;
            if let Some(asset) = &addon_asset {
                if embedded {
                    let name = asset.strip_suffix(".zip").unwrap();
                    let registry = format!("{name}.gdam.zip");
                    if !verified.contains_key(&registry) {
                        return Err(
                            "Embedded add-on publication requires its flat registry ZIP".into()
                        );
                    }
                    registry_asset = Some(registry);
                }
                if verified.len() != 2 + extras.len() + usize::from(embedded)
                    || !verified.contains_key(asset)
                {
                    return Err(
                        "Expected one verified add-on archive and its declared companion files"
                            .into(),
                    );
                }
                let root = env::current_dir()?;
                addon::verify_layout(&root, &directory.join(asset), embedded, embedded)?;
                if embedded {
                    let version = Version::parse(
                        tag.strip_prefix('v')
                            .ok_or("Expected a v-prefixed add-on tag")?,
                    )?;
                    addon::check_version(&root, &version)?;
                } else if let Some(checksum) = checksum {
                    let companion = directory.join(checksum);
                    let expected = format!("{}  {asset}\n", verified[asset]);
                    if companion.metadata()?.len() != expected.len() as u64
                        || fs::read_to_string(companion)? != expected
                    {
                        return Err(
                            "Published add-on checksum differs from the accepted ZIP".into()
                        );
                    }
                }
                verified.remove(CHECKSUMS);
            }
            let notes = notes_file
                .map(|name| read_release_notes(directory, name))
                .transpose()?;
            if let Some(name) = notes_file {
                verified.remove(name);
            }
            let resume = resume_enabled(options.get("--resume"))?;
            let current_main =
                enabled(options.get("--current-main"), "--current-main")? || addon_asset.is_some();
            if resume && (verb != "publish" || addon_asset.is_none()) {
                return Err("Resume applies to add-on publication only".into());
            }
            if verb == "publish" {
                if current_main {
                    identity.require_current_main()?;
                }
                let notes =
                    notes.unwrap_or_else(|| format!("Release built from {}.", identity.sha));
                publish(
                    &mut Gh,
                    tag,
                    directory,
                    &verified,
                    &identity,
                    &notes,
                    PublishOptions {
                        resume,
                        current_main,
                    },
                )?;
                if let Some(asset) = registry_asset.or(addon_asset)
                    && let Some(path) = env::var_os("GITHUB_OUTPUT")
                {
                    writeln!(
                        OpenOptions::new().append(true).open(path)?,
                        "asset={asset}\ncommit={}\nsha256={}",
                        identity.sha,
                        verified[&asset]
                    )?;
                }
            }
            Ok(())
        }
        _ => Err("Expected release plan, accept, publish, or retry".into()),
    }
}

fn enabled(value: Option<&String>, option: &str) -> Result<bool> {
    match value.map(String::as_str) {
        Some("true") => Ok(true),
        None => Ok(false),
        _ => Err(format!("{option} requires true").into()),
    }
}

fn read_release_notes(directory: &Path, name: &str) -> Result<String> {
    let path = directory.join(name);
    let info = path.symlink_metadata()?;
    if !info.is_file() || info.len() > 64 * 1024 {
        return Err("Expected bounded regular release notes".into());
    }
    let notes = fs::read_to_string(path)?;
    if notes.trim().is_empty() || notes.contains('\0') {
        return Err("Expected nonempty UTF-8 release notes".into());
    }
    Ok(notes)
}

pub(super) fn options(
    program: &'static str,
    arguments: &[OsString],
    allowed: &[&'static str],
) -> Result<BTreeMap<String, String>> {
    let names = allowed.iter().map(|flag| flag.trim_start_matches("--"));
    let mut matches = clap::Command::new("akros")
        .bin_name(program)
        .args(names.clone().map(|name| {
            clap::Arg::new(name)
                .long(name)
                .value_parser(clap::builder::NonEmptyStringValueParser::new())
        }))
        .try_get_matches_from(
            std::iter::once(OsString::from("akros")).chain(arguments.iter().cloned()),
        )?;
    let result = allowed
        .iter()
        .zip(names)
        .filter_map(|(flag, name)| {
            matches
                .remove_one::<String>(name)
                .map(|value| ((*flag).to_owned(), value))
        })
        .collect();
    Ok(result)
}

pub(super) fn required<'a>(options: &'a BTreeMap<String, String>, name: &str) -> Result<&'a str> {
    options
        .get(name)
        .map(String::as_str)
        .ok_or_else(|| format!("Expected {name}").into())
}

fn token(value: &str) -> Result<&str> {
    if value.is_empty()
        || value.len() > 128
        || !value.as_bytes()[0].is_ascii_alphanumeric()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err("Release names must contain only ASCII letters, numbers, dots, hyphens, and underscores".into());
    }
    Ok(value)
}

fn cargo_metadata() -> Result<Value> {
    let mut command = Command::new("cargo");
    command.args(["metadata", "--locked", "--no-deps", "--format-version", "1"]);
    Ok(serde_json::from_str(&command_output(&mut command)?)?)
}

fn workspace_binaries(metadata: &Value) -> BTreeSet<&str> {
    metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|package| package["targets"].as_array().into_iter().flatten())
        .filter(|target| {
            target["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("bin")))
        })
        .filter_map(|target| target["name"].as_str())
        .collect()
}

fn release_platform(target: &str) -> Result<(&'static str, &'static str, bool)> {
    let arch = match target.split('-').next() {
        Some("x86_64") => "x86_64",
        Some("aarch64") => "arm64",
        _ => return Err("Unsupported release CPU architecture".into()),
    };
    if target.contains("-linux-") {
        Ok(("Linux", arch, false))
    } else if target.ends_with("-apple-darwin") {
        Ok(("Darwin", arch, false))
    } else if target.contains("-windows-") {
        Ok(("Windows", arch, true))
    } else {
        Err("Unsupported release operating system".into())
    }
}

fn archive_files(
    root: &Path,
    specification: Option<&str>,
    executable: &str,
) -> Result<Vec<(PathBuf, String)>> {
    let mut names = BTreeSet::from([executable]);
    let mut files = Vec::new();
    for entry in specification.unwrap_or("LICENSE,README.md").split(',') {
        let (name, filename) = entry.split_once('=').unwrap_or((entry, entry));
        token(name)?;
        if filename.contains(['\\', ':', '\n', '\r', '\0'])
            || filename
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
        {
            return Err("Archive file sources must be repository-relative paths".into());
        }
        if !names.insert(name) {
            return Err(format!("Duplicate archive filename {name}").into());
        }
        let path = root.join(filename);
        if specification.is_none() && !path.try_exists()? {
            continue;
        }
        let metadata = path
            .symlink_metadata()
            .map_err(|error| format!("{filename}: {error}"))?;
        if !metadata.is_file() || !path.canonicalize()?.starts_with(root) {
            return Err(format!(
                "Expected a regular release file inside the checkout at {filename}"
            )
            .into());
        }
        files.push((path, name.to_owned()));
    }
    Ok(files)
}

fn archive(
    output: File,
    binary: &Path,
    executable: &str,
    windows: bool,
    documents: &[(PathBuf, String)],
) -> Result<()> {
    let files = std::iter::once((binary, executable, 0o755)).chain(
        documents
            .iter()
            .map(|(path, name)| (path.as_path(), name.as_str(), 0o644)),
    );
    if windows {
        let mut archive = zip::ZipWriter::new(output);
        for (path, name, permissions) in files {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(permissions);
            archive.start_file(name, options)?;
            io::copy(&mut File::open(path)?, &mut archive)?;
        }
        archive.finish()?.sync_all()?;
    } else {
        let compressed = GzBuilder::new()
            .mtime(0)
            .write(output, Compression::default());
        let mut archive = tar::Builder::new(compressed);
        for (path, name, permissions) in files {
            let mut file = File::open(path)?;
            let mut header = tar::Header::new_gnu();
            header.set_size(file.metadata()?.len());
            header.set_mode(permissions);
            header.set_mtime(0);
            header.set_cksum();
            archive.append_data(&mut header, name, &mut file)?;
        }
        archive.into_inner()?.finish()?.sync_all()?;
    }
    Ok(())
}

fn plan(arguments: &[OsString]) -> Result<()> {
    let options = options(
        "akros release plan",
        arguments,
        &[
            "--tag-prefix",
            "--bump",
            "--first",
            "--version-file",
            "--baseline",
            "--mode",
            "--resume",
        ],
    )?;
    let prefix = token(options.get("--tag-prefix").map_or("v", String::as_str))?;
    let bump = options.get("--bump").map_or("patch", String::as_str);
    if !matches!(bump, "major" | "minor" | "patch") {
        return Err("Expected a major, minor, or patch release bump".into());
    }
    let tags = command_output(Command::new("git").args([
        "tag",
        "--merged",
        "HEAD",
        "--list",
        &format!("{prefix}*"),
    ]))?;
    let first = Version::parse(options.get("--first").map_or("0.1.0", String::as_str))?;
    let baseline = options
        .get("--baseline")
        .map(|value| Version::parse(value))
        .transpose()?;
    if baseline
        .as_ref()
        .is_some_and(|version| !version.pre.is_empty() || !version.build.is_empty())
    {
        return Err("Expected a stable release baseline".into());
    }
    let resume = resume_enabled(options.get("--resume"))?;
    let mode = options.get("--mode").map_or("bump", String::as_str);
    let version_file = options.get("--version-file").map(String::as_str);
    if !matches!(mode, "bump" | "plugin")
        || (resume || mode == "plugin") && version_file != Some("addon/plugin.cfg")
    {
        return Err("Plugin release mode and resume require addon/plugin.cfg".into());
    }
    let version = if mode == "plugin" {
        addon::plugin_version(&env::current_dir()?)?
    } else {
        let next = next_version(&tags, prefix, bump, first, baseline)?;
        if resume {
            let declared = addon::plugin_version(&env::current_dir()?)?;
            let reference = format!("refs/tags/{prefix}{declared}^{{commit}}");
            let prior = Command::new("git")
                .args(["rev-parse", "--verify", &reference])
                .output()?;
            if prior.status.success()
                && String::from_utf8(prior.stdout)?.trim()
                    == command_output(Command::new("git").args(["rev-parse", "HEAD"]))?.trim()
            {
                declared
            } else {
                next
            }
        } else {
            next
        }
    };
    if let Some(path) = options.get("--version-file") {
        match path.as_str() {
            "addon/plugin.cfg" => addon::check_version(&env::current_dir()?, &version)?,
            "Cargo.toml" => {
                let manifest = akros_config::read_toml(&env::current_dir()?, path)?;
                let declared = manifest
                    .get("package")
                    .and_then(|package| package.get("version"))
                    .and_then(|value| value.as_str())
                    .ok_or("Missing Cargo package version")?;
                if Version::parse(declared)? != version {
                    return Err("Commit the Cargo package version before releasing".into());
                }
            }
            _ => {
                return Err(
                    "Expected Cargo.toml or addon/plugin.cfg for release version verification"
                        .into(),
                );
            }
        }
    }
    let tag = format!("{prefix}{version}");
    token(&tag)?;
    if let Some(path) = env::var_os("GITHUB_OUTPUT") {
        let mut output = OpenOptions::new().append(true).open(path)?;
        writeln!(output, "version={version}\ntag={tag}")?;
    }
    println!("{}", json!({"version": version.to_string(), "tag": tag}));
    Ok(())
}

fn resume_enabled(value: Option<&String>) -> Result<bool> {
    match value.map(String::as_str) {
        None => Ok(false),
        Some("true") => Ok(true),
        _ => Err("Expected --resume true for an add-on release".into()),
    }
}

fn next_version(
    tags: &str,
    prefix: &str,
    bump: &str,
    initial: Version,
    baseline: Option<Version>,
) -> Result<Version> {
    let latest = tags
        .lines()
        .filter_map(|tag| tag.strip_prefix(prefix))
        .filter_map(|tag| Version::parse(tag).ok())
        .filter(|version| version.pre.is_empty() && version.build.is_empty())
        .max();
    let Some(latest) = latest.or(baseline) else {
        return Ok(initial);
    };
    let increment = |part: u64| part.checked_add(1).ok_or("Release version overflow");
    Ok(match bump {
        "major" => Version::new(increment(latest.major)?, 0, 0),
        "minor" => Version::new(latest.major, increment(latest.minor)?, 0),
        "patch" => Version::new(latest.major, latest.minor, increment(latest.patch)?),
        _ => return Err("Unknown version bump".into()),
    })
}

struct ReleaseIdentity {
    repository: String,
    workflow: String,
    sha: String,
}

impl ReleaseIdentity {
    fn from_workflow() -> Result<Self> {
        let repository = env::var("GITHUB_REPOSITORY")?;
        let (owner, name) = repository
            .split_once('/')
            .ok_or("Expected a GitHub owner/name")?;
        token(owner)?;
        token(name)?;
        let workflow = format!("{repository}/.github/workflows/release.yml");
        if env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
            || env::var("GITHUB_REF").as_deref() != Ok("refs/heads/main")
            || env::var("GITHUB_WORKFLOW_REF")? != format!("{workflow}@refs/heads/main")
        {
            return Err(
                "Release acceptance and publication require the app's release.yml on main".into(),
            );
        }
        let sha = env::var("GITHUB_SHA")?;
        if sha.len() != 40
            || !sha
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err("Expected an exact GitHub source commit SHA".into());
        }
        let checkout = command_output(Command::new("git").args(["rev-parse", "HEAD"]))?;
        if checkout.trim() != sha {
            return Err("Release checkout differs from the attested workflow revision".into());
        }
        Ok(Self {
            repository,
            workflow,
            sha,
        })
    }

    fn require_current_main(&self) -> Result<()> {
        self.require_main_with(&mut Gh)
    }

    fn require_main_with(&self, github: &mut impl GitHub) -> Result<()> {
        let endpoint = format!("repos/{}/git/ref/heads/main", self.repository);
        let main = github.request("GET", &endpoint, None)?;
        if main["object"]["sha"].as_str() != Some(&self.sha) {
            return Err("Main moved after release admission".into());
        }
        Ok(())
    }
}

fn verified_assets(
    directory: &Path,
    identity: &ReleaseIdentity,
    metadata: Option<(&str, &str)>,
    extras: &[&str],
    manifest_extras: &BTreeSet<&str>,
) -> Result<BTreeMap<String, String>> {
    let assets = checked_assets(directory, metadata, extras, manifest_extras)?;
    for asset in assets.keys() {
        Gh.verify(
            &identity.repository,
            &identity.workflow,
            &identity.sha,
            &directory.join(asset),
        )?;
    }
    Ok(assets)
}

fn checked_assets(
    directory: &Path,
    metadata: Option<(&str, &str)>,
    extras: &[&str],
    manifest_extras: &BTreeSet<&str>,
) -> Result<BTreeMap<String, String>> {
    let manifest_path = directory.join(CHECKSUMS);
    let manifest_info = manifest_path.symlink_metadata()?;
    if !manifest_info.is_file() || manifest_info.len() > 64 * 1024 {
        return Err("Expected a regular checksum manifest of at most 64 KiB".into());
    }
    let manifest = fs::read_to_string(&manifest_path)?;
    let mut assets = BTreeMap::new();
    let mut archive_count = 0;
    for line in manifest.lines() {
        let (digest, name) = line.split_once("  ").ok_or("Malformed checksum line")?;
        if let Some(stem) = name
            .strip_suffix(".zip")
            .filter(|name| name.starts_with('@'))
        {
            addon::validate_name(stem)?;
        } else {
            token(name)?;
        }
        let archive = name.ends_with(".tar.gz") || name.ends_with(".zip");
        if (!archive && name != "install.sh" && !manifest_extras.contains(name))
            || assets.insert(name.to_owned(), digest.to_owned()).is_some()
            || hash(&directory.join(name))? != digest
        {
            return Err(format!(
                "Release checksum is duplicate, unexpected, or mismatched for {name}"
            )
            .into());
        }
        archive_count += usize::from(archive);
    }
    if archive_count == 0 {
        return Err("Release checksum manifest has no native archive".into());
    }
    if manifest_extras
        .iter()
        .any(|name| !assets.contains_key(*name))
    {
        return Err("The release checksum manifest is missing a declared extra asset".into());
    }
    assets.insert(CHECKSUMS.to_owned(), hash(&manifest_path)?);
    if let Some((revision, version)) = metadata {
        let path = directory.join("release.json");
        let info = path.symlink_metadata()?;
        if !info.is_file() || info.len() > 4096 {
            return Err("Expected bounded regular CLI release metadata".into());
        }
        let value: Value = serde_json::from_slice(&fs::read(&path)?)?;
        if value != json!({"revision": revision, "version": version}) {
            return Err("Release metadata differs from the accepted tag and source".into());
        }
        assets.insert("release.json".to_owned(), hash(&path)?);
    }
    if extras.len() + manifest_extras.len() > 34 {
        return Err(
            "A release can include at most 32 extra assets, one add-on checksum and release notes"
                .into(),
        );
    }
    for name in extras {
        let path = directory.join(name);
        let info = path.symlink_metadata()?;
        if assets.contains_key(*name)
            || !info.is_file()
            || !(1..=64 * 1024 * 1024).contains(&info.len())
        {
            return Err("Release companion files must be unique bounded regular files".into());
        }
        assets.insert((*name).to_owned(), hash(&path)?);
    }
    if fs::read_dir(directory)?.count() != assets.len() {
        return Err("Release directory has files outside its verified asset set".into());
    }
    Ok(assets)
}

trait PublicationHost: GitHubArtifacts {
    fn release_command(&mut self, command: &mut Command) -> Result<String>;
}

impl PublicationHost for Gh {
    fn release_command(&mut self, command: &mut Command) -> Result<String> {
        crate::process_output::bounded(
            command.env("GH_PROMPT_DISABLED", "1"),
            std::time::Duration::from_secs(300),
        )
    }
}

struct PublishOptions {
    resume: bool,
    current_main: bool,
}

fn publish(
    github: &mut impl PublicationHost,
    tag: &str,
    directory: &Path,
    assets: &BTreeMap<String, String>,
    identity: &ReleaseIdentity,
    notes: &str,
    policy: PublishOptions,
) -> Result<()> {
    let ref_path = format!("repos/{}/git/matching-refs/tags/{tag}", identity.repository);
    let tag_ref = format!("refs/tags/{tag}");
    let read_tag = |github: &mut dyn GitHub| -> Result<Option<Value>> {
        let refs: Vec<Value> = serde_json::from_value(github.request("GET", &ref_path, None)?)?;
        Ok(refs
            .into_iter()
            .find(|reference| reference["ref"].as_str() == Some(&tag_ref)))
    };
    if let Some(reference) = read_tag(github)? {
        if !policy.resume {
            return Err("The requested release tag already exists".into());
        }
        let object = reference["object"]["sha"]
            .as_str()
            .ok_or("The existing release tag has no object identity")?;
        let target = command_output(Command::new("git").args(["rev-parse", "--verify", &tag_ref]))?;
        let commit = command_output(Command::new("git").args([
            "rev-parse",
            "--verify",
            &format!("{tag_ref}^{{commit}}"),
        ]))?;
        if target.trim() != object || commit.trim() != identity.sha {
            return Err("The existing release tag differs from the accepted source".into());
        }
        verify_published_assets(github, tag, assets, identity)?;
        if read_tag(github)? != Some(reference) {
            return Err("The existing release tag changed during resume".into());
        }
        identity.require_main_with(github)?;
        return Ok(());
    }
    let mut view = Command::new("gh");
    view.args([
        "release",
        "view",
        tag,
        "--repo",
        &identity.repository,
        "--json",
        "databaseId,isDraft,targetCommitish,body",
    ]);
    let mut release = github.release_command(&mut view);
    if release.is_err() {
        github.release_command(Command::new("gh").args([
            "release",
            "create",
            tag,
            "--repo",
            &identity.repository,
            "--target",
            &identity.sha,
            "--title",
            tag,
            "--notes",
            notes,
            "--draft",
        ]))?;
        release = github.release_command(&mut view);
    }
    let draft: Value = serde_json::from_str(&release?)?;
    if draft["isDraft"].as_bool() != Some(true)
        || draft["targetCommitish"].as_str() != Some(&identity.sha)
        || draft["body"].as_str() != Some(notes)
    {
        return Err("The existing release draft is not owned by this exact source revision".into());
    }
    let id = draft["databaseId"]
        .as_u64()
        .ok_or("GitHub release has no numeric ID")?;
    let mut command = Command::new("gh");
    command
        .args([
            "release",
            "upload",
            tag,
            "--repo",
            &identity.repository,
            "--clobber",
        ])
        .args(assets.keys().map(|name| directory.join(name)));
    github.release_command(&mut command)?;
    let remote = github.release_command(Command::new("gh").args([
        "api",
        "--paginate",
        "--slurp",
        &format!("repos/{}/releases/{id}/assets", identity.repository),
    ]))?;
    let pages: Vec<Vec<Value>> = serde_json::from_str(&remote)?;
    let mut uploaded = BTreeMap::new();
    for asset in pages.into_iter().flatten() {
        let name = asset["name"]
            .as_str()
            .ok_or("Uploaded release asset has no name")?;
        let checksum = asset["digest"]
            .as_str()
            .and_then(|digest| digest.strip_prefix("sha256:"))
            .ok_or("Uploaded release asset has no SHA-256 digest")?;
        if uploaded
            .insert(name.to_owned(), checksum.to_owned())
            .is_some()
        {
            return Err("Uploaded assets include duplicate names".into());
        }
    }
    if &uploaded != assets {
        return Err("Uploaded assets do not match the verified release set".into());
    }
    if read_tag(github)?.is_some() {
        return Err("The requested release tag appeared during publication".into());
    }
    if policy.current_main {
        identity.require_main_with(github)?;
    }
    github.release_command(Command::new("gh").args([
        "release",
        "edit",
        tag,
        "--repo",
        &identity.repository,
        "--draft=false",
    ]))?;
    let published = read_tag(github)?.ok_or("Published release has no tag")?;
    if published["object"]["type"].as_str() != Some("commit")
        || published["object"]["sha"].as_str() != Some(&identity.sha)
    {
        return Err("Published release tag differs from the attested source commit".into());
    }
    let release = published_release(github, tag, identity)?;
    check_resume_release(&release, tag, &identity.sha, assets)
}

fn published_release(
    github: &mut impl GitHub,
    tag: &str,
    identity: &ReleaseIdentity,
) -> Result<Value> {
    github.request(
        "GET",
        &format!("repos/{}/releases/tags/{tag}", identity.repository),
        None,
    )
}

fn verify_published_assets(
    github: &mut impl GitHubArtifacts,
    tag: &str,
    assets: &BTreeMap<String, String>,
    identity: &ReleaseIdentity,
) -> Result<()> {
    let verify = |github: &mut _| -> Result<()> {
        let release = published_release(github, tag, identity)?;
        check_resume_release(&release, tag, &identity.sha, assets)
    };
    verify(github)?;
    let scratch = tempfile::tempdir()?;
    for (name, digest) in assets {
        github.download(&identity.repository, tag, &[name], scratch.path())?;
        if hash(&scratch.path().join(name))? != *digest {
            return Err("A downloaded resume asset differs from the accepted bytes".into());
        }
    }
    verify(github)
}

fn check_resume_release(
    release: &Value,
    tag: &str,
    source: &str,
    assets: &BTreeMap<String, String>,
) -> Result<()> {
    let remote = release["assets"]
        .as_array()
        .ok_or("Existing release has no assets")?;
    if release["tag_name"].as_str() != Some(tag)
        || release["draft"].as_bool() != Some(false)
        || release["prerelease"].as_bool() != Some(false)
        || release["immutable"].as_bool() != Some(true)
        || release["target_commitish"].as_str() != Some(source)
        || remote.len() != assets.len()
        || assets.iter().any(|(name, digest)| {
            let expected = format!("sha256:{digest}");
            remote
                .iter()
                .filter(|asset| {
                    asset["name"].as_str() == Some(name)
                        && asset["digest"].as_str() == Some(&expected)
                })
                .count()
                != 1
        })
    {
        return Err(
            "The published release must be immutable and match the accepted source and assets"
                .into(),
        );
    }
    Ok(())
}

fn hash(path: &Path) -> Result<String> {
    const LIMIT: u64 = 1024 * 1024 * 1024;
    hash_reader(crate::regular_file::open(path, LIMIT)?, LIMIT)
}

pub(super) fn hash_reader(input: impl Read, limit: u64) -> Result<String> {
    let mut digest = Sha256::new();
    if io::copy(&mut input.take(limit + 1), &mut digest)? > limit {
        return Err("Release file exceeds its permitted size".into());
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn command_output(command: &mut Command) -> Result<String> {
    let output = command.output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr)
            .trim()
            .to_owned()
            .into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_requires_a_matching_immutable_release_after_finalizing() {
        const REPOSITORY: &str = "owner/fixture";
        const SOURCE: &str = "0123456789abcdef0123456789abcdef01234567";
        const TAG: &str = "v0.0.2";
        const NOTES: &str = "Fixture release";
        let known_asset = "fixture.tar.gz";
        struct Replay {
            writes: Vec<String>,
            asset: String,
            immutable: bool,
        }

        impl GitHub for Replay {
            fn request(&mut self, method: &str, path: &str, data: Option<&Value>) -> Result<Value> {
                assert_eq!(method, "GET");
                assert!(data.is_none());
                if path.ends_with("/git/ref/heads/main") {
                    return Ok(json!({"object": {"sha": SOURCE}}));
                }
                let published = self.writes.iter().any(|write| write == "edit");
                if path.ends_with("/git/matching-refs/tags/v0.0.2") {
                    return Ok(if published {
                        json!([{"ref": "refs/tags/v0.0.2", "object": {"type": "commit", "sha": SOURCE}}])
                    } else {
                        json!([])
                    });
                }
                assert!(published);
                assert!(path.ends_with("/releases/tags/v0.0.2"));
                Ok(json!({
                    "tag_name": TAG, "draft": false, "prerelease": false, "immutable": self.immutable,
                    "target_commitish": SOURCE,
                    "assets": [{"name": "fixture.tar.gz", "digest": format!("sha256:{}", self.asset)}],
                }))
            }
        }

        impl GitHubArtifacts for Replay {
            fn download(&mut self, _: &str, _: &str, _: &[&str], _: &Path) -> Result<()> {
                panic!("Unexpected asset download")
            }
            fn verify(&mut self, _: &str, _: &str, _: &str, _: &Path) -> Result<()> {
                panic!("Unexpected verifier call")
            }
        }

        impl PublicationHost for Replay {
            fn release_command(&mut self, command: &mut Command) -> Result<String> {
                assert_eq!(command.get_program(), "gh");
                let arguments: Vec<_> = command
                    .get_args()
                    .map(|arg| arg.to_str().unwrap())
                    .collect();
                match arguments.as_slice() {
                    ["release", "view", TAG, ..]
                        if !self.writes.iter().any(|write| write == "create") =>
                    {
                        Err("Draft does not exist".into())
                    }
                    ["release", "view", TAG, ..] => Ok(json!({
                        "databaseId": 83, "isDraft": true, "targetCommitish": SOURCE, "body": NOTES
                    })
                    .to_string()),
                    ["api", "--paginate", "--slurp", endpoint] => {
                        assert!(endpoint.ends_with("/releases/83/assets"));
                        Ok(json!([[{"name": "fixture.tar.gz", "digest": format!("sha256:{}", self.asset)}]]).to_string())
                    }
                    [
                        "release",
                        operation @ ("create" | "upload" | "edit"),
                        TAG,
                        ..,
                    ] => {
                        assert!(arguments.contains(&REPOSITORY));
                        self.writes.push((*operation).into());
                        Ok(String::new())
                    }
                    _ => panic!("Unexpected fixture GitHub command"),
                }
            }
        }

        let identity = ReleaseIdentity {
            repository: REPOSITORY.into(),
            workflow: format!("{REPOSITORY}/.github/workflows/release.yml"),
            sha: SOURCE.into(),
        };
        let directory = tempfile::tempdir().unwrap();
        let digest = "a".repeat(64);
        let assets = BTreeMap::from([(known_asset.into(), digest.clone())]);
        for immutable in [false, true] {
            let mut replay = Replay {
                writes: Vec::new(),
                asset: digest.clone(),
                immutable,
            };
            let result = publish(
                &mut replay,
                TAG,
                directory.path(),
                &assets,
                &identity,
                NOTES,
                PublishOptions {
                    resume: false,
                    current_main: true,
                },
            );
            assert_eq!(replay.writes, ["create", "upload", "edit"]);
            if immutable {
                result.unwrap();
            } else {
                assert!(result.unwrap_err().to_string().contains("immutable"));
            }
        }
    }

    #[test]
    fn r_addon_resume_requires_the_exact_published_asset_set() {
        let assets = BTreeMap::from([
            ("@owner_addon.zip".into(), "a".repeat(64)),
            ("@owner_addon.zip.sha256".into(), "b".repeat(64)),
        ]);
        let original = json!({
            "tag_name": "v0.0.2", "draft": false, "prerelease": false, "immutable": true, "target_commitish": "exact",
            "assets": [
                {"name":"@owner_addon.zip", "digest":format!("sha256:{}", "a".repeat(64))},
                {"name":"@owner_addon.zip.sha256", "digest":format!("sha256:{}", "b".repeat(64))}
            ]
        });
        assert!(check_resume_release(&original, "v0.0.2", "exact", &assets).is_ok());
        let mut changed = original.clone();
        changed["assets"][1]["digest"] = json!(format!("sha256:{}", "c".repeat(64)));
        assert!(check_resume_release(&changed, "v0.0.2", "exact", &assets).is_err());
        changed = original.clone();
        changed["immutable"] = json!(false);
        assert!(check_resume_release(&changed, "v0.0.2", "exact", &assets).is_err());
        assert!(check_resume_release(&original, "v0.0.2", "another source", &assets).is_err());
    }

    #[test]
    fn r_release_plan_accepts_only_matching_stable_tags() {
        let tags = "v0.9.9\napp20.1.0\nv1.2.3\nv1.3.8-beta.1\nv1.3.4+local\nvbad\n";
        let first = Version::new(0, 1, 0);
        assert_eq!(
            next_version(tags, "v", "patch", first.clone(), None).unwrap(),
            Version::new(1, 2, 4)
        );
        assert_eq!(
            next_version(tags, "v", "minor", first.clone(), None).unwrap(),
            Version::new(1, 3, 0)
        );
        assert_eq!(
            next_version(tags, "v", "major", first.clone(), None).unwrap(),
            Version::new(2, 0, 0)
        );
        assert_eq!(
            next_version(tags, "other", "patch", first.clone(), None).unwrap(),
            first
        );
        assert_eq!(
            next_version(tags, "cli-v", "patch", first, Some(Version::new(0, 0, 10))).unwrap(),
            Version::new(0, 0, 11)
        );
    }

    #[test]
    fn r_package_archive_uses_the_installer_platform_names() {
        assert_eq!(
            release_platform("x86_64-unknown-linux-musl").unwrap(),
            ("Linux", "x86_64", false)
        );
        assert_eq!(
            release_platform("aarch64-unknown-linux-musl").unwrap(),
            ("Linux", "arm64", false)
        );
        assert_eq!(
            release_platform("aarch64-apple-darwin").unwrap(),
            ("Darwin", "arm64", false)
        );
        assert_eq!(
            release_platform("x86_64-pc-windows-msvc").unwrap(),
            ("Windows", "x86_64", true)
        );
        assert!(release_platform("wasm32-unknown-unknown").is_err());
    }

    #[test]
    fn r_package_archive_uses_declared_notice_names_and_bytes() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        fs::create_dir(root.join("vendor")).unwrap();
        fs::write(root.join("vendor/NOTICE"), "Example license notice\n").unwrap();
        fs::write(root.join("README.md"), "# Example\n").unwrap();
        let executable = root.join("fixture");
        fs::write(&executable, "executable fixture\n").unwrap();

        let files = archive_files(
            &root,
            Some("README.md,licenses.txt=vendor/NOTICE"),
            "fixture",
        )
        .unwrap();
        let package = tempfile::tempfile().unwrap();
        archive(
            package.try_clone().unwrap(),
            &executable,
            "fixture",
            false,
            &files,
        )
        .unwrap();
        let mut package = package;
        use std::io::{Seek, SeekFrom};
        package.seek(SeekFrom::Start(0)).unwrap();
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(package));
        let entries = archive
            .entries()
            .unwrap()
            .map(|entry| {
                let mut entry = entry.unwrap();
                let path = entry.path().unwrap().into_owned();
                let mut body = String::new();
                entry.read_to_string(&mut body).unwrap();
                (path, body)
            })
            .collect::<BTreeMap<_, _>>();
        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries[Path::new("licenses.txt")],
            "Example license notice\n"
        );
        assert!(archive_files(&root, Some("notice=../NOTICE"), "fixture").is_err());
        assert!(archive_files(&root, Some("fixture=README.md"), "fixture").is_err());
        assert!(archive_files(&root, Some("missing.txt"), "fixture").is_err());
    }

    #[test]
    fn r_release_accept_refuses_extra_duplicate_and_changed_assets() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        let no_manifest_extras = &BTreeSet::new();
        let archive = "fixture_Linux_x86_64.tar.gz";
        fs::write(path.join(archive), "sample").unwrap();
        let digest = hash(&path.join(archive)).unwrap();
        let expected = format!("{digest}  {archive}\n");
        fs::write(path.join(CHECKSUMS), &expected).unwrap();
        assert_eq!(
            checked_assets(path, None, &[], no_manifest_extras)
                .unwrap()
                .len(),
            2
        );

        let revision = "8e500725b8e19ea896755624b66f52d931ebbeba";
        fs::write(
            path.join("release.json"),
            json!({"revision": revision, "version": "v0.1.0"}).to_string(),
        )
        .unwrap();
        assert!(checked_assets(path, None, &[], no_manifest_extras).is_err());
        assert!(checked_assets(path, Some((revision, "v0.1.1")), &[], no_manifest_extras).is_err());
        assert_eq!(
            checked_assets(path, Some((revision, "v0.1.0")), &[], no_manifest_extras)
                .unwrap()
                .len(),
            3
        );
        fs::remove_file(path.join("release.json")).unwrap();

        fs::write(path.join("extra"), "extra").unwrap();
        assert!(checked_assets(path, None, &[], no_manifest_extras).is_err());
        assert_eq!(
            checked_assets(path, None, &["extra"], no_manifest_extras)
                .unwrap()
                .len(),
            3
        );
        assert!(checked_assets(path, None, &["extra", "extra"], no_manifest_extras).is_err());
        let declared = BTreeSet::from(["extra"]);
        assert!(checked_assets(path, None, &[], &declared).is_err());
        let extra_digest = hash(&path.join("extra")).unwrap();
        fs::write(
            path.join(CHECKSUMS),
            format!("{expected}{extra_digest}  extra\n"),
        )
        .unwrap();
        assert!(checked_assets(path, None, &[], no_manifest_extras).is_err());
        assert_eq!(checked_assets(path, None, &[], &declared).unwrap().len(), 3);
        assert!(checked_assets(path, None, &["extra"], &declared).is_err());
        fs::write(path.join(CHECKSUMS), &expected).unwrap();
        fs::remove_file(path.join("extra")).unwrap();
        assert!(checked_assets(path, None, &["extra"], no_manifest_extras).is_err());

        fs::write(path.join(CHECKSUMS), expected.repeat(2)).unwrap();
        assert!(checked_assets(path, None, &[], no_manifest_extras).is_err());
        fs::write(path.join(CHECKSUMS), &expected).unwrap();

        fs::write(path.join(archive), "modified").unwrap();
        assert!(checked_assets(path, None, &[], no_manifest_extras).is_err());
    }
}
