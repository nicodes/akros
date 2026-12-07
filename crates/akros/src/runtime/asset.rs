use akros_config::Pin;
use akros_merge::{Gh, GitHub};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const REPOSITORY: &str = "nicodes/akros";
const CHECKSUMS: &str = "SHA256SUMS";
const RECEIPT: &str = "verified.json";
const MAX_BINARY: u64 = 128 * 1024 * 1024;
const MAX_METADATA: u64 = 1024 * 1024;
pub(super) const BINARY_NAME: &str = if cfg!(windows) { "akros.exe" } else { "akros" };

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Debug)]
struct DownloadError(Box<dyn std::error::Error>);

impl std::fmt::Display for DownloadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, formatter)
    }
}

impl std::error::Error for DownloadError {}

pub(super) fn download_failed(error: &(dyn std::error::Error + 'static)) -> bool {
    error.is::<DownloadError>()
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    sha: String,
    tag: String,
    asset_sha256: String,
    binary_sha256: String,
    verified_at: u64,
}

pub(super) fn cached(cache: &Path, pin: &Pin) -> bool {
    let binaries = cache.join("bin");
    let entry = binaries.join(pin.sha());
    if !private_directory(cache) || !private_directory(&binaries) || !private_directory(&entry) {
        return false;
    }
    let Ok(receipt) = read_receipt(&entry) else {
        return false;
    };
    receipt.sha == pin.sha()
        && receipt.tag == pin.tag().as_str()
        && hash_file(&entry.join(BINARY_NAME)).is_ok_and(|digest| digest == receipt.binary_sha256)
}

pub(super) fn install(cache: &Path, pin: &Pin) -> Result<()> {
    create_private_directory(cache)?;
    let binaries = cache.join("bin");
    create_private_directory(&binaries)?;
    let lock_path = binaries.join(format!("{}.lock", pin.sha()));
    if lock_path
        .symlink_metadata()
        .is_ok_and(|metadata| !metadata.is_file())
    {
        return Err("The Akros cache lock is not a regular file".into());
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock.lock()?;
    if cached(cache, pin) {
        return Ok(());
    }

    let mut github_api = Gh;
    let resolved = akros_init::resolve_with(Some(pin.tag().as_str()), |path| {
        github_api
            .request("GET", path, None)
            .map_err(|error| DownloadError(error).into())
    })?;
    if resolved.sha() != pin.sha() {
        return Err(format!(
            "Tag {} does not point at pinned commit {}",
            pin.tag().as_str(),
            pin.sha()
        )
        .into());
    }
    let (target, extension) = platform().ok_or("Akros has no binary for this platform")?;
    let name = format!("akros-{}-{target}.{extension}", pin.tag().as_str());
    let download = tempfile::tempdir_in(&binaries)?;
    let mut command = Command::new("gh");
    command
        .args([
            "release",
            "download",
            pin.tag().as_str(),
            "--repo",
            REPOSITORY,
            "--pattern",
            &name,
            "--pattern",
            CHECKSUMS,
            "--dir",
        ])
        .arg(download.path());
    github(command).map_err(DownloadError)?;
    let archive = download.path().join(&name);
    let checksums = read_small_text(&download.path().join(CHECKSUMS))?;
    let digest = hash_file(&archive)?;
    if checksum_entry(&checksums, &name) != Some(digest.as_str()) {
        return Err(format!("Release checksum mismatch for {name}").into());
    }
    let mut command = Command::new("gh");
    command.args(["attestation", "verify"]).arg(&archive).args([
        "--repo",
        REPOSITORY,
        "--signer-workflow",
        "nicodes/akros/.github/workflows/release.yml",
        "--source-ref",
        "refs/heads/main",
        "--source-digest",
        pin.sha(),
        "--deny-self-hosted-runners",
    ]);
    github(command)?;

    let temporary = tempfile::tempdir_in(&binaries)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700))?;
    }
    let binary = temporary.path().join(BINARY_NAME);
    let mut output = File::create_new(&binary)?;
    unpack(&archive, extension, &mut output)?;
    output.sync_all()?;
    executable(&output)?;
    drop(output);
    let version = Command::new(&binary).arg("--self-version").output()?;
    let expected = format!("akros {} ({})", pin.tag().as_str(), pin.sha());
    if !version.status.success()
        || !std::str::from_utf8(&version.stdout)?
            .lines()
            .eq([expected.as_str()])
    {
        return Err("The verified executable reports a different version or source commit".into());
    }
    let receipt = Receipt {
        sha: pin.sha().to_owned(),
        tag: pin.tag().as_str().to_owned(),
        asset_sha256: digest,
        binary_sha256: hash_file(&binary)?,
        verified_at: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    };
    let mut file = File::create_new(temporary.path().join(RECEIPT))?;
    serde_json::to_writer(&mut file, &receipt)?;
    file.sync_all()?;
    drop(file);

    let destination = binaries.join(pin.sha());
    if destination.symlink_metadata().is_ok() {
        let quarantine = tempfile::Builder::new()
            .prefix("invalid-")
            .tempdir_in(&binaries)?;
        fs::rename(&destination, quarantine.path().join("entry"))?;
        if let Err(error) = fs::rename(temporary.path(), &destination) {
            fs::rename(quarantine.path().join("entry"), destination)?;
            return Err(error.into());
        }
    } else {
        fs::rename(temporary.path(), destination)?;
    }
    Ok(())
}

fn github(mut command: Command) -> Result<()> {
    let output = command
        .output()
        .map_err(|error| format!("GitHub CLI is required to verify Akros: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "GitHub CLI failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(())
}

fn platform() -> Option<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some(("x86_64-unknown-linux-musl", "tar.gz")),
        ("linux", "aarch64") => Some(("aarch64-unknown-linux-musl", "tar.gz")),
        ("macos", "x86_64") => Some(("x86_64-apple-darwin", "tar.gz")),
        ("macos", "aarch64") => Some(("aarch64-apple-darwin", "tar.gz")),
        ("windows", "x86_64") => Some(("x86_64-pc-windows-msvc", "zip")),
        ("windows", "aarch64") => Some(("aarch64-pc-windows-msvc", "zip")),
        _ => None,
    }
}

fn read_receipt(directory: &Path) -> Result<Receipt> {
    Ok(serde_json::from_str(&read_small_text(
        &directory.join(RECEIPT),
    )?)?)
}

fn read_small_text(path: &Path) -> Result<String> {
    if !path.symlink_metadata()?.is_file() {
        return Err("Expected a regular release metadata file".into());
    }
    let mut data = String::new();
    File::open(path)?
        .take(MAX_METADATA + 1)
        .read_to_string(&mut data)?;
    if data.len() as u64 > MAX_METADATA {
        return Err("Release metadata is too large".into());
    }
    Ok(data)
}

fn checksum_entry<'a>(checksums: &'a str, name: &str) -> Option<&'a str> {
    let mut matches = checksums.lines().filter_map(|line| {
        let (digest, candidate) = line.split_once("  ")?;
        (candidate == name).then_some(digest)
    });
    let checksum = matches.next()?;
    (matches.next().is_none()
        && checksum.len() == 64
        && checksum
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9')))
    .then_some(checksum)
}

fn hash_file(path: &Path) -> Result<String> {
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_BINARY {
        return Err("Expected a bounded, regular release file".into());
    }
    let mut digest = Sha256::new();
    io::copy(&mut File::open(path)?.take(MAX_BINARY + 1), &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn unpack(archive: &Path, extension: &str, output: &mut File) -> Result<()> {
    let input = File::open(archive)?;
    if extension == "zip" {
        let mut archive = zip::ZipArchive::new(input)?;
        let mut found = false;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index)?;
            if entry.name()?.as_ref() == BINARY_NAME {
                if found || !entry.is_file() || entry.is_symlink() {
                    return Err("Release ZIP must have exactly one regular executable".into());
                }
                copy_binary(&mut entry, output)?;
                found = true;
            }
        }
        if !found {
            return Err("Release ZIP has no executable".into());
        }
    } else {
        let mut archive = tar::Archive::new(GzDecoder::new(input));
        let mut found = false;
        for entry in archive.entries()? {
            let mut entry = entry?;
            if entry.path_bytes().as_ref() == BINARY_NAME.as_bytes() {
                if found || !entry.header().entry_type().is_file() {
                    return Err("Release tarball must have exactly one regular executable".into());
                }
                copy_binary(&mut entry, output)?;
                found = true;
            }
        }
        if !found {
            return Err("Release tarball has no executable".into());
        }
    }
    Ok(())
}

fn copy_binary(input: &mut impl Read, output: &mut impl Write) -> Result<()> {
    let size = io::copy(&mut input.take(MAX_BINARY + 1), output)?;
    if size == 0 || size > MAX_BINARY {
        return Err("Release executable has an invalid size".into());
    }
    Ok(())
}

fn create_private_directory(path: &Path) -> Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)?;
    if !private_directory(path) {
        return Err(format!(
            "Akros cache path must be a private directory: {}",
            path.display()
        )
        .into());
    }
    Ok(())
}

fn private_directory(path: &Path) -> bool {
    let Ok(metadata) = path.symlink_metadata() else {
        return false;
    };
    #[cfg(unix)]
    if std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o077 != 0 {
        return false;
    }
    metadata.is_dir()
}

fn executable(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use akros_config::ReleaseTag;

    #[test]
    fn r_setup_verify_checksums_require_one_exact_asset_row() {
        let expected = "e".repeat(64);
        let line = format!("{expected}  release.tar.gz");
        assert_eq!(
            checksum_entry(&line, "release.tar.gz"),
            Some(expected.as_str())
        );
        assert!(checksum_entry(&format!("{line}\n{line}"), "release.tar.gz").is_none());
        assert!(checksum_entry(&line, "other.tar.gz").is_none());
    }

    #[test]
    fn r_setup_delegate_modified_cache_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let sha = "1".repeat(40);
        let tag = "v0.0.1";
        let pin = Pin::from_release(&sha, ReleaseTag::parse(tag).unwrap()).unwrap();
        let cache = root.path().join("cache");
        let entry = cache.join("bin").join(&sha);
        create_private_directory(&entry).unwrap();
        let binary = entry.join(BINARY_NAME);
        fs::write(&binary, b"verified binary fixture").unwrap();
        let receipt = Receipt {
            sha,
            tag: tag.to_owned(),
            asset_sha256: "e".repeat(64),
            binary_sha256: hash_file(&binary).unwrap(),
            verified_at: 1,
        };
        serde_json::to_writer(File::create(entry.join(RECEIPT)).unwrap(), &receipt).unwrap();
        assert!(cached(&cache, &pin));
        fs::write(binary, b"modified binary").unwrap();
        assert!(!cached(&cache, &pin));
    }
}
