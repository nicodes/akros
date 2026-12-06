use super::{CHECKSUMS, Result, hash, hash_reader, token, write_checksums};
use semver::Version;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

const MAX_MANIFEST: u64 = 1024 * 1024;

pub(super) fn plugin_version(root: &Path) -> Result<Version> {
    let plugin = akros_config::read_toml(root, "addon/plugin.cfg")?;
    let declared = plugin
        .get("plugin")
        .and_then(|section| section.get("version"))
        .and_then(|value| value.as_str())
        .ok_or("Expected a version in addon/plugin.cfg")?;
    let declared = Version::parse(declared)?;
    if !declared.pre.is_empty() || !declared.build.is_empty() {
        return Err("The add-on plugin version must be stable".into());
    }
    Ok(declared)
}

pub(super) fn check_version(root: &Path, expected: &Version) -> Result<()> {
    let declared = plugin_version(root)?;
    if &declared != expected {
        return Err(format!(
            "Addon plugin version {declared} must match planned release {expected}"
        )
        .into());
    }
    Ok(())
}

pub(super) fn validate_name(name: &str) -> Result<()> {
    let item = name
        .strip_prefix('@')
        .ok_or("Expected an addon name like @owner_package")?;
    let (owner, package) = item
        .split_once('_')
        .ok_or("Expected an addon owner and package name")?;
    token(owner)?;
    token(package)?;
    if name.len() > 120 {
        return Err("Addon archive name must be at most 120 bytes".into());
    }
    Ok(())
}

pub(super) fn package(root: &Path, name: &str, output: &Path, uids: bool) -> Result<PathBuf> {
    validate_name(name)?;
    let source = root.join("addon");
    let names = source_files(root, &source, uids)?;

    fs::create_dir_all(output)?;
    if output.canonicalize()?.starts_with(source.canonicalize()?) {
        return Err("Addon archive must be written outside the addon source".into());
    }
    let staged = tempfile::NamedTempFile::new_in(output)?;
    let mut zip = zip::ZipWriter::new(staged.reopen()?);
    for name in names {
        let path = source.join(&name);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(file_mode(&path)?);
        if name == "gdam.toml" {
            zip.start_file("gdam.json", options)?;
            zip.write_all(&gdam_json(&source)?)?;
        } else {
            zip.start_file(name, options)?;
            io::copy(&mut File::open(path)?, &mut zip)?;
        }
    }
    zip.finish()?.sync_all()?;
    let digest = hash(staged.path())?;
    let filename = format!("{name}.zip");
    let destination = output.join(&filename);
    staged.persist(&destination).map_err(|error| error.error)?;
    write_checksums(output, BTreeMap::from([(filename, digest)]))?;
    Ok(destination)
}

pub(crate) fn verify(root: &Path, archive: &Path, uids: bool) -> Result<()> {
    let file = archive
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Expected a UTF-8 addon archive name")?;
    validate_name(
        file.strip_suffix(".zip")
            .ok_or("Expected an addon ZIP archive")?,
    )?;
    let checksum_path = archive.with_file_name(CHECKSUMS);
    let checksum_info = checksum_path.symlink_metadata()?;
    if !checksum_info.is_file() || checksum_info.len() > 64 * 1024 {
        return Err("Expected a regular addon checksum manifest of at most 64 KiB".into());
    }
    let checksum = fs::read_to_string(checksum_path)?;
    if checksum != format!("{}  {file}\n", hash(archive)?) {
        return Err("Addon checksum differs from the archive".into());
    }

    let source = root.join("addon");
    let names = source_files(root, &source, uids)?;
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    if zip.len() != names.len() {
        return Err("Addon archive entries differ from the closed manifest".into());
    }
    for (index, name) in names.iter().enumerate() {
        let entry = zip.by_index(index)?;
        let expected = if name == "gdam.toml" {
            "gdam.json"
        } else {
            name
        };
        if entry.name()? != expected
            || entry
                .unix_mode()
                .is_none_or(|mode| mode & 0o170000 != 0o100000)
        {
            return Err(format!("Invalid addon archive entry for {expected}").into());
        }
        let (size, digest) = if name == "gdam.toml" {
            let data = gdam_json(&source)?;
            (
                data.len() as u64,
                hash_reader(data.as_slice(), MAX_MANIFEST)?,
            )
        } else {
            let path = source.join(name);
            (path.metadata()?.len(), hash(&path)?)
        };
        if entry.size() != size || hash_reader(entry, size)? != digest {
            return Err(format!("Addon archive payload differs for {expected}").into());
        }
    }
    Ok(())
}

pub(crate) fn verify_installed(archive: &Path, installed: &Path) -> Result<()> {
    if !installed.symlink_metadata()?.is_dir() {
        return Err("Expected a real installed add-on directory".into());
    }
    let mut names = BTreeSet::new();
    list_files(installed, installed, &mut names)?;
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    if zip.len() != names.len() {
        return Err("Installed add-on file count differs from the verified ZIP".into());
    }
    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        let name = entry.name()?;
        let name: &str = name.as_ref();
        if !names.remove(name) {
            return Err("Installed add-on contains unexpected or missing files".into());
        }
        let path = installed.join(name);
        let size = entry.size();
        if path.metadata()?.len() != size || hash(&path)? != hash_reader(entry, size)? {
            return Err("Installed add-on bytes differ from the verified ZIP".into());
        }
    }
    Ok(())
}

fn source_files(root: &Path, source: &Path, uids: bool) -> Result<BTreeSet<String>> {
    let names = read_manifest(&root.join("package.files"))?;
    let mut files = BTreeSet::new();
    if !source.symlink_metadata()?.is_dir() {
        return Err("Addon source must be a regular directory".into());
    }
    list_files(source, source, &mut files)?;
    if files != names {
        return Err("Addon files differ from package.files".into());
    }
    if files.contains("gdam.json") {
        return Err("Addon source must use gdam.toml for its dependency manifest".into());
    }
    if uids {
        verify_script_uids(source, &names)?;
    }
    Ok(names)
}

fn read_manifest(path: &Path) -> Result<BTreeSet<String>> {
    if !path.symlink_metadata()?.is_file() {
        return Err("package.files must be a regular file".into());
    }
    let mut text = String::new();
    File::open(path)?
        .take(MAX_MANIFEST + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_MANIFEST {
        return Err("package.files exceeds 1 MiB".into());
    }
    let lines: Vec<_> = text.lines().collect();
    if lines.is_empty() || lines.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err("package.files must be nonempty, unique, and sorted".into());
    }
    let mut names = BTreeSet::new();
    for line in lines {
        if line.contains(['\\', ':'])
            || line.chars().any(char::is_control)
            || line
                .split('/')
                .any(|part| part.is_empty() || matches!(part, "." | ".."))
            || !Path::new(line)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(format!("Unsafe addon manifest path {line}").into());
        }
        names.insert(line.to_owned());
    }
    Ok(names)
}

fn list_files(root: &Path, directory: &Path, files: &mut BTreeSet<String>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            list_files(root, &path, files)?;
        } else if file_type.is_file() {
            let relative = path
                .strip_prefix(root)?
                .to_str()
                .ok_or("Addon file path must use UTF-8")?;
            files.insert(relative.replace(std::path::MAIN_SEPARATOR, "/"));
        } else {
            return Err("Addon source contains a symlink or non-regular file".into());
        }
    }
    Ok(())
}

fn verify_script_uids(root: &Path, files: &BTreeSet<String>) -> Result<()> {
    let mut uids = BTreeSet::new();
    for name in files.iter().filter(|name| name.ends_with(".gd")) {
        let sidecar = format!("{name}.uid");
        if !files.contains(&sidecar) {
            return Err(format!("Missing UID sidecar {sidecar}").into());
        }
        let mut contents = String::new();
        File::open(root.join(sidecar))?
            .take(257)
            .read_to_string(&mut contents)?;
        let uid = contents
            .trim()
            .strip_prefix("uid://")
            .ok_or("Expected a Godot UID")?;
        if contents.len() > 256
            || uid.is_empty()
            || !uid
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            || !uids.insert(uid.to_owned())
        {
            return Err(format!("Invalid or duplicate Godot UID for {name}").into());
        }
    }
    Ok(())
}

fn gdam_json(source: &Path) -> Result<Vec<u8>> {
    let manifest = akros_config::read_toml(source, "gdam.toml")?;
    let table = manifest
        .as_table()
        .ok_or("Addon dependency manifest must be a table")?;
    let addons = table
        .get("addons")
        .and_then(|value| value.as_table())
        .ok_or("Expected an addons table")?;
    if table.len() != 1 {
        return Err("Unexpected addon dependency manifest field".into());
    }
    for (name, entry) in addons {
        let (owner, package) = name
            .strip_prefix('@')
            .and_then(|name| name.split_once('/'))
            .ok_or("Expected addon dependency @owner/package")?;
        token(owner)?;
        token(package)?;
        let entry = entry
            .as_table()
            .ok_or("Expected an addon dependency table")?;
        let tag = entry
            .get("tag")
            .and_then(|value| value.as_str())
            .filter(|tag| {
                !tag.is_empty() && *tag == tag.trim() && !tag.chars().any(char::is_control)
            });
        if entry.len() != 1 || tag.is_none() {
            return Err("Addon dependencies require one exact tag".into());
        }
    }
    let mut bytes = serde_json::to_vec_pretty(&manifest)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn file_mode(path: &Path) -> io::Result<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Ok(0o644 | (path.metadata()?.permissions().mode() & 0o111))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(0o644)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r_release_addon_plan_requires_the_pinned_plugin_version() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        fs::create_dir(root.join("addon")).unwrap();
        let version = Version::new(0, 0, 1);
        let plugin = root.join("addon/plugin.cfg");
        assert!(check_version(root, &version).is_err());
        fs::write(&plugin, "[plugin]\nversion=\"0.0.1\"\n").unwrap();
        assert!(check_version(root, &version).is_ok());
        fs::write(&plugin, "[plugin]\nversion=\"0.0.1+local\"\n").unwrap();
        assert!(check_version(root, &version).is_err());
        fs::write(&plugin, "[plugin]\nversion=\"0.0.0\"\n").unwrap();
        assert!(check_version(root, &version).is_err());
    }

    #[test]
    fn r_package_addon_preserves_archive_layout_and_refuses_incomplete_sources() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        fs::create_dir(root.join("addon")).unwrap();
        fs::write(root.join("package.files"), "plugin.gd\nplugin.gd.uid\n").unwrap();
        fs::write(root.join("addon/plugin.gd"), "extends EditorPlugin\n").unwrap();
        fs::write(root.join("addon/plugin.gd.uid"), "uid://example01\n").unwrap();

        let first = package(root, "@owner_fixture", &root.join("first"), true).unwrap();
        let second = package(root, "@owner_fixture", &root.join("second"), true).unwrap();
        assert_eq!(hash(&first).unwrap(), hash(&second).unwrap());
        assert!(verify(root, &first, true).is_ok());
        let mut archive = zip::ZipArchive::new(File::open(&first).unwrap()).unwrap();
        assert_eq!(
            archive
                .file_names()
                .map(|name| name.unwrap())
                .collect::<Vec<_>>(),
            ["plugin.gd", "plugin.gd.uid"]
        );
        let mut contents = String::new();
        archive
            .by_name("plugin.gd")
            .unwrap()
            .read_to_string(&mut contents)
            .unwrap();
        assert_eq!(contents, "extends EditorPlugin\n");
        assert!(super::super::checked_assets(&root.join("first"), None, &[]).is_ok());

        fs::write(root.join("addon/plugin.gd"), "extends EditorScript\n").unwrap();
        assert!(verify(root, &first, true).is_err());
        fs::write(root.join("addon/plugin.gd.uid"), "invalid").unwrap();
        assert!(package(root, "@owner_fixture", &root.join("third"), true).is_err());
        fs::write(root.join("addon/unlisted.txt"), "unlisted").unwrap();
        assert!(package(root, "@owner_fixture", &root.join("fourth"), false).is_err());
    }
}
