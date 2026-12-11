use super::{CHECKSUMS, Result, command_output, hash, hash_reader, token, write_checksums};
use semver::Version;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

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
    package_layout(root, name, output, uids, false)
}

pub(super) fn package_layout(
    root: &Path,
    name: &str,
    output: &Path,
    uids: bool,
    embedded: bool,
) -> Result<PathBuf> {
    validate_name(name)?;
    let source = root.join("addon");
    let names = source_files(root, &source, uids, embedded)?;

    fs::create_dir_all(output)?;
    if output.canonicalize()?.starts_with(source.canonicalize()?) {
        return Err("Addon archive must be written outside the addon source".into());
    }
    let pending = tempfile::tempdir_in(output)?;
    let filename = format!("{name}.zip");
    let primary = pending.path().join(&filename);
    let mut assets = BTreeMap::new();
    if embedded {
        let version = embedded_version(root)?;
        write_zip(
            &primary,
            &source,
            &names,
            &format!("addons/{name}/"),
            Some(&version),
        )?;
        let registry_name = format!("{name}.gdam.zip");
        let registry = pending.path().join(&registry_name);
        write_zip(&registry, &source, &names, "", None)?;
        assets.insert(registry_name, hash(&registry)?);
        fs::write(
            primary.with_extension("zip.sha256"),
            format!("{}  {filename}\n", hash(&primary)?),
        )?;
    } else {
        write_zip(&primary, &source, &names, "", None)?;
    }
    assets.insert(filename.clone(), hash(&primary)?);
    write_checksums(pending.path(), assets)?;
    if embedded {
        verify_layout(root, &primary, uids, true)?;
    }
    for file in fs::read_dir(pending.path())? {
        let file = file?;
        if file.file_name() != CHECKSUMS {
            fs::rename(file.path(), output.join(file.file_name()))?;
        }
    }
    fs::rename(pending.path().join(CHECKSUMS), output.join(CHECKSUMS))?;
    Ok(output.join(filename))
}

fn write_zip(
    archive: &Path,
    source: &Path,
    names: &BTreeSet<String>,
    prefix: &str,
    version: Option<&Version>,
) -> Result<()> {
    let mut zip = zip::ZipWriter::new(File::create(archive)?);
    let mut records = Vec::new();
    for name in names {
        let path = source.join(name);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(file_mode(&path)?);
        let entry = archive_path(prefix, name);
        zip.start_file(&entry, options)?;
        if name == "gdam.toml" {
            let data = gdam_json(source)?;
            zip.write_all(&data)?;
            if version.is_some() {
                records.push(record(
                    entry,
                    data.len() as u64,
                    hash_reader(data.as_slice(), MAX_MANIFEST)?,
                ));
            }
        } else {
            let bytes = io::copy(&mut File::open(&path)?, &mut zip)?;
            if version.is_some() {
                records.push(record(entry, bytes, hash(&path)?));
            }
        }
    }
    if let Some(version) = version {
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o644);
        zip.start_file("PACKAGE_MANIFEST.json", options)?;
        serde_json::to_writer_pretty(&mut zip, &manifest(version, records))?;
        zip.write_all(b"\n")?;
    }
    zip.finish()?.sync_all()?;
    Ok(())
}

pub(crate) fn verify(root: &Path, archive: &Path, uids: bool) -> Result<()> {
    verify_layout(root, archive, uids, false)
}

pub(super) fn verify_layout(root: &Path, archive: &Path, uids: bool, embedded: bool) -> Result<()> {
    let file = archive
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("Expected a UTF-8 addon archive name")?;
    let name = file
        .strip_suffix(".zip")
        .ok_or("Expected an addon ZIP archive")?;
    validate_name(name)?;
    let checksum_path = archive.with_file_name(CHECKSUMS);
    let checksum_info = checksum_path.symlink_metadata()?;
    if !checksum_info.is_file() || checksum_info.len() > 64 * 1024 {
        return Err("Expected a regular addon checksum manifest of at most 64 KiB".into());
    }
    let primary_checksum = format!("{}  {file}\n", hash(archive)?);
    let mut expected = primary_checksum.clone();
    let source = root.join("addon");
    let names = source_files(root, &source, uids, embedded)?;
    if embedded {
        let version = embedded_version(root)?;
        let registry_name = format!("{name}.gdam.zip");
        let registry = archive.with_file_name(&registry_name);
        expected = format!("{}  {registry_name}\n{expected}", hash(&registry)?);
        let companion = archive.with_extension("zip.sha256");
        if !companion.symlink_metadata()?.is_file()
            || companion.metadata()?.len() != primary_checksum.len() as u64
            || fs::read_to_string(companion)? != primary_checksum
        {
            return Err("Embedded add-on checksum companion differs from the archive".into());
        }
        verify_zip(&registry, &source, &names, "", None)?;
        verify_zip(
            archive,
            &source,
            &names,
            &format!("addons/{name}/"),
            Some(&version),
        )?;
    } else {
        verify_zip(archive, &source, &names, "", None)?;
    }
    if fs::read_to_string(checksum_path)? != expected {
        return Err("Addon checksum differs from the archive".into());
    }
    Ok(())
}

fn verify_zip(
    archive: &Path,
    source: &Path,
    names: &BTreeSet<String>,
    prefix: &str,
    version: Option<&Version>,
) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    if zip.len() != names.len() + usize::from(version.is_some()) {
        return Err("Addon archive entries differ from the closed manifest".into());
    }
    let mut records = Vec::new();
    for (index, name) in names.iter().enumerate() {
        let entry = zip.by_index(index)?;
        let expected = archive_path(prefix, name);
        if entry.name()? != expected.as_str()
            || entry
                .unix_mode()
                .is_none_or(|mode| mode & 0o170000 != 0o100000)
        {
            return Err(format!("Invalid addon archive entry for {expected}").into());
        }
        let (size, digest) = if name == "gdam.toml" {
            let data = gdam_json(source)?;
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
        if version.is_some() {
            records.push(record(expected, size, digest));
        }
    }
    if let Some(version) = version {
        let entry = zip.by_index(names.len())?;
        if entry.name()? != "PACKAGE_MANIFEST.json"
            || entry
                .unix_mode()
                .is_none_or(|mode| mode & 0o170000 != 0o100000)
            || entry.size() > MAX_MANIFEST
            || serde_json::from_reader::<_, Value>(entry.take(MAX_MANIFEST + 1))?
                != manifest(version, records)
        {
            return Err("Embedded add-on manifest differs from the packaged source".into());
        }
    }
    Ok(())
}

fn archive_path(prefix: &str, name: &str) -> String {
    let leaf = if name == "gdam.toml" {
        "gdam.json"
    } else {
        name
    };
    format!("{prefix}{leaf}")
}

fn record(path: String, bytes: u64, sha256: String) -> Value {
    json!({"path": path, "bytes": bytes, "sha256": sha256})
}

fn manifest(version: &Version, files: Vec<Value>) -> Value {
    json!({
        "plugin_version": version.to_string(),
        "closed": true,
        "zip_entries": files.len() + 1,
        "files": files,
    })
}

fn embedded_version(root: &Path) -> Result<Version> {
    let version = plugin_version(root)?;
    let expected = version.to_string();
    let package = root.join("package.json");
    let info = package.symlink_metadata()?;
    if !info.is_file() || info.len() > MAX_MANIFEST {
        return Err("Expected a bounded native package.json".into());
    }
    let package: Value = serde_json::from_reader(File::open(package)?.take(MAX_MANIFEST + 1))?;
    if package["version"].as_str() != Some(expected.as_str()) {
        return Err("Add-on package.json version differs from addon/plugin.cfg".into());
    }
    Ok(version)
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

fn source_files(
    root: &Path,
    source: &Path,
    uids: bool,
    embedded: bool,
) -> Result<BTreeSet<String>> {
    let names = read_manifest(&root.join("package.files"))?;
    let mut files = BTreeSet::new();
    if !source.symlink_metadata()?.is_dir() {
        return Err("Addon source must be a regular directory".into());
    }
    let gdam = source.join(".gdam");
    let generated = embedded
        && root
            .join("gdam.lock")
            .symlink_metadata()
            .is_ok_and(|info| info.is_file());
    for entry in fs::read_dir(source)? {
        let path = entry?.path();
        if generated && path == gdam && path.symlink_metadata()?.is_dir() {
            let tracked = command_output(Command::new("git").current_dir(root).args([
                "ls-files",
                "--",
                "addon/.gdam",
            ]))?;
            if !tracked.is_empty() {
                return Err(
                    "The generated .gdam directory may not contain tracked add-on source".into(),
                );
            }
        } else {
            list_entry(source, &path, &mut files)?;
        }
    }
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
        list_entry(root, &entry?.path(), files)?;
    }
    Ok(())
}

fn list_entry(root: &Path, path: &Path, files: &mut BTreeSet<String>) -> Result<()> {
    let file_type = path.symlink_metadata()?.file_type();
    if file_type.is_dir() {
        list_files(root, path, files)?;
    } else if file_type.is_file() {
        let relative = path
            .strip_prefix(root)?
            .to_str()
            .ok_or("Addon file path must use UTF-8")?;
        files.insert(relative.replace(std::path::MAIN_SEPARATOR, "/"));
    } else {
        return Err("Addon source contains a symlink or non-regular file".into());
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
    let mut normalized = serde_json::Map::new();
    for (name, entry) in addons {
        let (owner, package) = name
            .strip_prefix('@')
            .unwrap_or(name)
            .split_once('/')
            .ok_or("Expected addon dependency owner/repo")?;
        token(owner)?;
        token(package)?;
        if matches!(owner, "." | "..") || matches!(package, "." | "..") {
            return Err("Expected addon dependency owner/repo".into());
        }
        let key = format!("{}/{package}", owner.to_lowercase());
        if normalized.contains_key(&key) {
            return Err(format!("Duplicate addon dependency {key}").into());
        }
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
        normalized.insert(key, serde_json::to_value(entry)?);
    }
    let mut bytes = serde_json::to_vec_pretty(&json!({ "addons": normalized }))?;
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
        assert!(
            super::super::checked_assets(&root.join("first"), None, &[], &BTreeSet::new()).is_ok()
        );

        fs::write(root.join("addon/plugin.gd"), "extends EditorScript\n").unwrap();
        assert!(verify(root, &first, true).is_err());
        fs::write(root.join("addon/plugin.gd.uid"), "invalid").unwrap();
        assert!(package(root, "@owner_fixture", &root.join("third"), true).is_err());
        fs::write(root.join("addon/unlisted.txt"), "unlisted").unwrap();
        assert!(package(root, "@owner_fixture", &root.join("fourth"), false).is_err());
    }

    #[test]
    fn r_gdam_json_accepts_both_dependency_key_forms_and_emits_owner_repo() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        for key in ["@Owner/dependency", "Owner/dependency"] {
            fs::write(
                root.join("gdam.toml"),
                format!("[addons.\"{key}\"]\ntag=\"v0.0.4\"\n"),
            )
            .unwrap();
            let value: Value = serde_json::from_slice(&gdam_json(root).unwrap()).unwrap();
            assert_eq!(value["addons"]["owner/dependency"]["tag"], "v0.0.4");
            assert_eq!(value["addons"].as_object().unwrap().len(), 1);
        }
        for key in [
            "dependency",
            "owner/",
            "/dep",
            "owner/a/b",
            "@owner/..",
            "ow ner/dep",
        ] {
            fs::write(
                root.join("gdam.toml"),
                format!("[addons.\"{key}\"]\ntag=\"v0.0.4\"\n"),
            )
            .unwrap();
            assert!(gdam_json(root).is_err(), "{key}");
        }
        fs::write(
            root.join("gdam.toml"),
            "[addons.\"@o/d\"]\ntag=\"v1\"\n[addons.\"o/d\"]\ntag=\"v1\"\n",
        )
        .unwrap();
        assert!(gdam_json(root).is_err());
    }

    #[test]
    fn r_embedded_addon_archives_bind_both_layouts_to_the_same_source() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        fs::create_dir(root.join("addon")).unwrap();
        fs::write(root.join("package.files"), "gdam.toml\nplugin.cfg\n").unwrap();
        fs::write(root.join("package.json"), r#"{"version":"0.3.1"}"#).unwrap();
        fs::write(
            root.join("addon/plugin.cfg"),
            "[plugin]\nversion=\"0.3.1\"\n",
        )
        .unwrap();
        fs::write(
            root.join("addon/gdam.toml"),
            "[addons.\"@owner/dependency\"]\ntag=\"v0.0.4\"\n",
        )
        .unwrap();
        let name = "@owner_fixture";
        let output = root.join("dist");
        let primary = package_layout(root, name, &output, true, true).unwrap();
        let registry = output.join(format!("{name}.gdam.zip"));
        let companion = primary.with_extension("zip.sha256");
        assert!(verify_layout(root, &primary, true, true).is_ok());
        let second = package_layout(root, name, &root.join("second"), true, true).unwrap();
        assert_eq!(hash(&primary).unwrap(), hash(&second).unwrap());

        let mut archive = zip::ZipArchive::new(File::open(&primary).unwrap()).unwrap();
        let mut flat = zip::ZipArchive::new(File::open(&registry).unwrap()).unwrap();
        let provenance: Value =
            serde_json::from_reader(archive.by_name("PACKAGE_MANIFEST.json").unwrap()).unwrap();
        assert_eq!(provenance["plugin_version"], "0.3.1");
        assert_eq!(provenance["zip_entries"], 3);
        assert_eq!(
            provenance["files"][0]["path"],
            "addons/@owner_fixture/gdam.json"
        );
        let mut expected = String::new();
        flat.by_name("gdam.json")
            .unwrap()
            .read_to_string(&mut expected)
            .unwrap();
        let mut installed = String::new();
        archive
            .by_name("addons/@owner_fixture/gdam.json")
            .unwrap()
            .read_to_string(&mut installed)
            .unwrap();
        assert_eq!(expected, installed);
        drop(archive);
        drop(flat);

        fs::copy(&primary, &registry).unwrap();
        let primary_line = format!("{}  {name}.zip\n", hash(&primary).unwrap());
        fs::write(
            output.join(CHECKSUMS),
            format!(
                "{}  {name}.gdam.zip\n{primary_line}",
                hash(&registry).unwrap()
            ),
        )
        .unwrap();
        assert!(verify_layout(root, &primary, true, true).is_err());
        package_layout(root, name, &output, true, true).unwrap();
        fs::write(&companion, "wrong").unwrap();
        assert!(verify_layout(root, &primary, true, true).is_err());
        fs::write(root.join("package.json"), r#"{"version":"0.3.2"}"#).unwrap();
        assert!(package_layout(root, name, &output, true, true).is_err());
    }
}
