use crate::github_artifacts::GitHubArtifacts;
use akros_config::Pin;
use akros_merge::Gh;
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
    install_with(cache, pin, &mut Gh)
}

fn install_with(cache: &Path, pin: &Pin, github: &mut impl GitHubArtifacts) -> Result<()> {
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

    let resolved = akros_init::resolve_with(Some(pin.tag().as_str()), |path| {
        github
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
    github
        .download(
            REPOSITORY,
            pin.tag().as_str(),
            &[&name, CHECKSUMS],
            download.path(),
        )
        .map_err(DownloadError)?;
    let archive = download.path().join(&name);
    let checksums = read_small_text(&download.path().join(CHECKSUMS))?;
    let digest = hash_file(&archive)?;
    if checksum_entry(&checksums, &name) != Some(digest.as_str()) {
        return Err(format!("Release checksum mismatch for {name}").into());
    }
    github.verify(
        REPOSITORY,
        "nicodes/akros/.github/workflows/release.yml",
        pin.sha(),
        &archive,
    )?;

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
    // A concurrent fork can briefly inherit the extraction writer until exec.
    // Retry only failed starts, never a running binary or a failed verifier.
    let mut attempts = 0;
    let version = loop {
        match Command::new(&binary).arg("--self-version").output() {
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempts < 4 =>
            {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(10 * attempts));
            }
            result => break result?,
        }
    };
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
    let mut data = String::new();
    crate::regular_file::open(path, MAX_METADATA)?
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
    let mut digest = Sha256::new();
    let input = crate::regular_file::open(path, MAX_BINARY)?;
    if io::copy(&mut input.take(MAX_BINARY + 1), &mut digest)? > MAX_BINARY {
        return Err("Release file exceeds its permitted size".into());
    }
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

    #[cfg(unix)]
    #[test]
    fn installation_rejects_failed_provenance_and_reuses_the_verified_cache() {
        use akros_merge::GitHub;
        use serde_json::{Value, json};

        const SOURCE: &str = "0123456789abcdef0123456789abcdef01234567";
        const TAG: &str = "v0.0.1";
        #[derive(Default)]
        struct Replay {
            reject: bool,
            downloads: u8,
            verifications: u8,
        }

        impl GitHub for Replay {
            fn request(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
                assert_eq!(method, "GET");
                assert!(body.is_none());
                if path.ends_with("/releases/tags/v0.0.1") {
                    Ok(json!({"tag_name": TAG, "draft": false}))
                } else {
                    assert!(path.ends_with("/git/ref/tags/v0.0.1"));
                    Ok(json!({"object": {"type": "commit", "sha": SOURCE}}))
                }
            }
        }

        impl GitHubArtifacts for Replay {
            fn download(
                &mut self,
                repository: &str,
                tag: &str,
                names: &[&str],
                directory: &Path,
            ) -> Result<()> {
                assert_eq!((repository, tag), (REPOSITORY, TAG));
                let [asset, CHECKSUMS] = names else {
                    panic!("Expected an archive and checksum manifest");
                };
                self.downloads += 1;
                let binary = format!(
                    "#!/bin/sh\nif [ \"$1\" = --self-version ]; then printf '%s\\n' 'akros {TAG} ({SOURCE})'; else exit 42; fi\n"
                );
                let output = File::create(directory.join(asset))?;
                let mut archive = tar::Builder::new(flate2::write::GzEncoder::new(
                    output,
                    flate2::Compression::fast(),
                ));
                let mut header = tar::Header::new_ustar();
                header.set_mode(0o755);
                header.set_size(binary.len() as u64);
                archive.append_data(&mut header, BINARY_NAME, binary.as_bytes())?;
                archive.into_inner()?.finish()?;
                let digest = hash_file(&directory.join(asset))?;
                fs::write(directory.join(CHECKSUMS), format!("{digest}  {asset}\n"))?;
                Ok(())
            }

            fn verify(
                &mut self,
                repository: &str,
                workflow: &str,
                source: &str,
                artifact: &Path,
            ) -> Result<()> {
                assert_eq!(repository, REPOSITORY);
                assert_eq!(workflow, "nicodes/akros/.github/workflows/release.yml");
                assert_eq!(source, SOURCE);
                assert!(artifact.is_file());
                self.verifications += 1;
                if self.reject {
                    Err("Fixture attestation is invalid".into())
                } else {
                    Ok(())
                }
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let cache = directory.path().join("cache");
        let pin = Pin::from_release(SOURCE, ReleaseTag::parse(TAG).unwrap()).unwrap();
        let mut replay = Replay {
            reject: true,
            ..Replay::default()
        };
        let failure = install_with(&cache, &pin, &mut replay).unwrap_err();
        assert!(failure.to_string().contains("attestation is invalid"));
        assert!(!download_failed(failure.as_ref()));
        assert!(!cached(&cache, &pin));

        replay.reject = false;
        install_with(&cache, &pin, &mut replay).unwrap();
        install_with(&cache, &pin, &mut replay).unwrap();
        assert!(cached(&cache, &pin));
        assert_eq!((replay.downloads, replay.verifications), (2, 2));
    }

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
