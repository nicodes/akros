use super::{Result, native_test};
use crate::publication::{addon, hash_reader, options, required};
use regex::Regex;
use semver::Version;
use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

const MAX_TEMPLATES: u64 = 4 << 30;
const DATA: &str = ".artifacts/godot-data";

pub(super) fn setup(arguments: &[OsString]) -> Result<()> {
    let flags = options(
        "akros godot web-templates",
        arguments,
        &["--version", "--sha256"],
    )?;
    let version = Version::parse(required(&flags, "--version")?)?;
    if !version.pre.is_empty() || !version.build.is_empty() {
        return Err("Expected an exact stable Godot version".into());
    }
    let pin = required(&flags, "--sha256")?
        .strip_prefix("sha256:")
        .ok_or("Expected a sha256: pin")?;
    if pin.len() != 64
        || !pin
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("Expected an exact lowercase Godot templates SHA-256".into());
    }
    let current = env::current_dir()?;
    let prepared = checked_path(&current, &format!("{DATA}/godot/export_templates"))?;
    fs::create_dir_all(&prepared)?;
    let target = prepared.join(format!("{version}.stable"));
    let scratch = tempfile::tempdir_in(&prepared)?;
    let archive_path = scratch.path().join("template.tpz");
    let tag = format!("{version}-stable");
    let url = format!(
        "https://github.com/godotengine/godot-builds/releases/download/{tag}/Godot_v{tag}_export_templates.tpz"
    );
    let status = Command::new("curl")
        .args([
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            "600",
            "--retry",
            "3",
            "--retry-max-time",
            "600",
            "--max-filesize",
            &MAX_TEMPLATES.to_string(),
            "--output",
        ])
        .arg(&archive_path)
        .arg(url)
        .status()?;
    if !status.success() || hash_reader(File::open(&archive_path)?, MAX_TEMPLATES)? != pin {
        return Err("Godot export templates differ from the committed checksum".into());
    }
    let staged = scratch.path().join("web");
    fs::create_dir(&staged)?;
    extract_web(File::open(&archive_path)?, &staged)?;
    let target_relative = target
        .strip_prefix(&current)?
        .to_str()
        .ok_or("Expected a UTF-8 templates path")?;
    crate::clean::run(&[target_relative.into()])?;
    fs::rename(staged, target)?;
    Ok(())
}

fn extract_web(file: File, directory: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(file)?;
    let mut names = BTreeSet::new();
    let mut bytes_remaining = MAX_TEMPLATES;
    for index in 0..archive.len() {
        let mut file = archive.by_index(index)?;
        let filename = file.name()?;
        let name = filename.strip_prefix("templates/").unwrap_or_default();
        if !(name.starts_with("web_") && name.ends_with(".zip")) {
            continue;
        }
        if !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
            || file
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
            || !names.insert(name.to_owned())
            || file.size() > bytes_remaining
        {
            return Err("Invalid or oversized Godot Web template archive entry".into());
        }
        let destination = directory.join(name);
        let expected = file.size();
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)?;
        if io::copy(&mut io::Read::take(&mut file, expected + 1), &mut output)? != expected {
            return Err("Godot Web template size differs from the verified ZIP".into());
        }
        bytes_remaining -= expected;
    }
    if names.is_empty() {
        return Err("Verified archive contains no Godot Web templates".into());
    }
    Ok(())
}

pub(super) fn run(arguments: &[OsString]) -> Result<()> {
    let flags = options(
        "akros godot export-web",
        arguments,
        &[
            "--project",
            "--preset",
            "--output",
            "--required",
            "--timeout",
            "--import-timeout",
            "--archive",
            "--install",
            "--script-uids",
        ],
    )?;
    let root = env::current_dir()?;
    let project_path = required(&flags, "--project")?;
    let mut project = if project_path == "." {
        root.clone()
    } else {
        checked_path(&root, project_path)?
    };
    if !project.join("project.godot").symlink_metadata()?.is_file() {
        return Err("Expected the fixture's regular project.godot".into());
    }
    let output_path = required(&flags, "--output")?;
    let output = checked_path(&root, output_path)?;
    let output_dir = output.parent().ok_or("Missing export output directory")?;
    if output_dir == root.join("dist")
        || !output_dir.starts_with(root.join("dist"))
        || output.extension().is_none_or(|value| value != "html")
    {
        return Err(
            "Web fixture export must write an HTML file in its own dist subdirectory".into(),
        );
    }
    let required_outputs: Vec<_> = required(&flags, "--required")?.split(',').collect();
    for file in &required_outputs {
        relative(file)?;
    }
    if !required_outputs.contains(
        &output
            .file_name()
            .unwrap()
            .to_str()
            .ok_or("Expected a UTF-8 export filename")?,
    ) {
        return Err("Expected the export's HTML file in the required output list".into());
    }
    let scratch_root = checked_path(&root, ".artifacts/tmp")?;
    fs::create_dir_all(&scratch_root)?;
    let scratch = tempfile::tempdir_in(scratch_root)?;
    let installed = if let Some(install) = flags.get("--install") {
        let path = relative(install)?;
        if !project.starts_with(root.join("tests"))
            || path.components().count() != 2
            || !path.starts_with("addons")
        {
            return Err(
                "Installed Web exports require a tests fixture and an addons/<name> directory"
                    .into(),
            );
        }
        let archive = checked_path(&root, required(&flags, "--archive")?)?;
        addon::verify(
            &root,
            &archive,
            flags
                .get("--script-uids")
                .map_or(Ok(false), |value| value.parse())?,
        )?;
        let isolated = scratch.path().join("project");
        copy_project(&project, &isolated)?;
        project = isolated;
        let installed = project.join(path);
        fs::create_dir_all(installed.parent().unwrap())?;
        fs::create_dir(&installed)?;
        zip::ZipArchive::new(File::open(&archive)?)?.extract(&installed)?;
        addon::verify_installed(&archive, &installed)?;
        Some((archive, installed))
    } else {
        if flags.contains_key("--archive") || flags.contains_key("--script-uids") {
            return Err("Selecting a fixture archive requires --install".into());
        }
        None
    };
    let data = checked_path(&root, DATA)?;
    let native = |arguments: &[&std::ffi::OsStr], timeout: u64| -> Result<()> {
        if !(1..=3600).contains(&timeout) {
            return Err("Expected a Web fixture deadline between 1 and 3600 seconds".into());
        }
        let mut command = Command::new(env::var_os("GODOT_BIN").unwrap_or_else(|| "godot".into()));
        command
            .args(["--headless", "--path"])
            .arg(&project)
            .args(arguments)
            .env("XDG_DATA_HOME", &data);
        let (status, log) = native_test::native_output(command, timeout)?;
        if !status.success() || Regex::new(r"(?m)(?:^|\s)(?:ERROR:|FAIL:)")?.is_match(&log) {
            return Err("Godot Web fixture failed".into());
        }
        Ok(())
    };
    if let Some(timeout) = flags.get("--import-timeout") {
        native(
            &["--editor".as_ref(), "--import".as_ref(), "--quit".as_ref()],
            timeout.parse()?,
        )?;
    }
    let staged = scratch.path().join("export");
    fs::create_dir(&staged)?;
    File::create(staged.join(".gdignore"))?;
    let staged_html = staged.join(output.file_name().unwrap());
    native(
        &[
            "--export-release".as_ref(),
            required(&flags, "--preset")?.as_ref(),
            staged_html.as_os_str(),
        ],
        required(&flags, "--timeout")?.parse()?,
    )?;
    for file in required_outputs {
        let info = checked_path(&staged, file)?.symlink_metadata()?;
        if !info.is_file() || info.len() == 0 {
            return Err(format!("Godot did not generate the required Web output {file}").into());
        }
    }
    if let Some((archive, installed)) = installed {
        addon::verify_installed(&archive, &installed)?;
    }
    let previous = output_dir
        .strip_prefix(&root)?
        .to_str()
        .ok_or("Expected a UTF-8 export path")?;
    crate::clean::run(&[previous.into()])?;
    fs::create_dir_all(output_dir.parent().unwrap())?;
    fs::rename(staged, output_dir)?;
    Ok(())
}

fn relative(path: &str) -> Result<&Path> {
    if path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
    {
        return Err("Expected a canonical relative Godot fixture path".into());
    }
    Ok(Path::new(path))
}

fn checked_path(root: &Path, path: &str) -> Result<PathBuf> {
    let path = relative(path)?;
    for ancestor in path
        .ancestors()
        .filter(|value| !value.as_os_str().is_empty())
    {
        match root.join(ancestor).symlink_metadata() {
            Ok(info) if info.is_dir() || info.is_file() => (),
            Ok(_) => return Err("Godot fixture paths must avoid links and special files".into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(root.join(path))
}

fn copy_project(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        if entry.file_name() == ".godot" {
            continue;
        }
        let target = destination.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_project(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), target)?;
        } else {
            return Err("Fixture project contains a link or special file".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn r_addon_web_template_setup_extracts_only_unique_web_assets() {
        let scratch = tempfile::tempdir().unwrap();
        let output = scratch.path().join("output");
        fs::create_dir(&output).unwrap();
        let archive = scratch.path().join("template.tpz");
        let write = |entries: &[&str]| {
            let mut writer = zip::ZipWriter::new(File::create(&archive).unwrap());
            for entry in entries {
                writer
                    .start_file(*entry, zip::write::SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(b"fixture").unwrap();
            }
            writer.finish().unwrap();
        };
        write(&[
            "templates/linux_release.x86_64",
            "templates/web_release.zip",
        ]);
        extract_web(File::open(&archive).unwrap(), &output).unwrap();
        assert_eq!(
            fs::read(output.join("web_release.zip")).unwrap(),
            b"fixture"
        );
        assert_eq!(fs::read_dir(&output).unwrap().count(), 1);
        write(&["templates/web_../unexpected.zip"]);
        assert!(extract_web(File::open(&archive).unwrap(), &output).is_err());
        assert_eq!(fs::read_dir(&output).unwrap().count(), 1);
    }
}
