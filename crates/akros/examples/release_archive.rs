use flate2::{Compression, GzBuilder};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tar::{Builder, Header};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const TARGETS: [&str; 6] = [
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
];

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [tag, target, binary, output] = args.as_slice() else {
        return Err("Usage: release_archive TAG TARGET BINARY OUTPUT".into());
    };
    let tag = tag.to_str().ok_or("Expected a UTF-8 release tag")?;
    let target = target.to_str().ok_or("Expected a UTF-8 target")?;
    let path = package(tag, target, Path::new(binary), Path::new(output))?;
    println!("{}", path.display());
    Ok(())
}

fn package(tag: &str, target: &str, binary: &Path, output: &Path) -> Result<PathBuf> {
    akros_config::ReleaseTag::parse(tag)?;
    if !tag.starts_with("v0.") {
        return Err("Akros release archives require a v0.y.z tag".into());
    }
    if !TARGETS.contains(&target) {
        return Err(format!("Unsupported release target {target}").into());
    }
    let executable = fs::read(binary)?;
    if executable.is_empty() {
        return Err("The Akros executable is empty".into());
    }
    fs::create_dir_all(output)?;
    let windows = target.ends_with("-windows-msvc");
    let (binary_name, extension) = if windows {
        ("akros.exe", "zip")
    } else {
        ("akros", "tar.gz")
    };
    let path = output.join(format!("akros-{tag}-{target}.{extension}"));
    let entries = [
        (binary_name, executable.as_slice(), 0o755),
        (
            "LICENSE",
            include_bytes!("../../../LICENSE").as_slice(),
            0o644,
        ),
    ];
    let mut temporary = tempfile::NamedTempFile::new_in(output)?;
    if windows {
        zip_archive(temporary.as_file_mut(), entries)?;
    } else {
        tar_archive(temporary.as_file_mut(), entries)?;
    }
    temporary.persist(&path)?;
    Ok(path)
}

fn zip_archive(file: &mut File, entries: [(&str, &[u8], u32); 2]) -> Result<()> {
    let mut archive = ZipWriter::new(file);
    for (name, contents, mode) in entries {
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(mode);
        archive.start_file(name, options)?;
        archive.write_all(contents)?;
    }
    archive.finish()?;
    Ok(())
}

fn tar_archive(file: &mut File, entries: [(&str, &[u8], u32); 2]) -> io::Result<()> {
    let gzip = GzBuilder::new()
        .mtime(0)
        .write(file, Compression::default());
    let mut archive = Builder::new(gzip);
    for (name, contents, mode) in entries {
        let mut header = Header::new_ustar();
        header.set_size(contents.len() as u64);
        header.set_mode(mode);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        archive.append_data(&mut header, name, contents)?;
    }
    archive.into_inner()?.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use std::io::Read;

    #[test]
    fn archives_are_reproducible_and_contain_only_the_executable_and_license() {
        let root = tempfile::tempdir().unwrap();
        let binary = root.path().join("fixture");
        let bytes = b"fixture executable bytes";
        fs::write(&binary, bytes).unwrap();
        for target in TARGETS {
            let path = package("v0.0.1", target, &binary, root.path()).unwrap();
            let first = fs::read(&path).unwrap();
            package("v0.0.1", target, &binary, root.path()).unwrap();
            assert_eq!(fs::read(&path).unwrap(), first);
            let mut actual = Vec::new();
            if target.ends_with("-windows-msvc") {
                let mut archive = zip::ZipArchive::new(File::open(&path).unwrap()).unwrap();
                assert_eq!(archive.len(), 2);
                let mut entry = archive.by_index(0).unwrap();
                assert_eq!(entry.name().unwrap(), "akros.exe");
                assert_eq!(entry.unix_mode().unwrap() & 0o777, 0o755);
                entry.read_to_end(&mut actual).unwrap();
                drop(entry);
                assert_eq!(archive.by_index(1).unwrap().name().unwrap(), "LICENSE");
            } else {
                let mut archive = tar::Archive::new(GzDecoder::new(first.as_slice()));
                let mut entries = archive.entries().unwrap();
                let mut entry = entries.next().unwrap().unwrap();
                assert_eq!(entry.path().unwrap(), Path::new("akros"));
                assert_eq!(entry.header().mode().unwrap(), 0o755);
                entry.read_to_end(&mut actual).unwrap();
                assert_eq!(
                    entries.next().unwrap().unwrap().path().unwrap(),
                    Path::new("LICENSE")
                );
                assert!(entries.next().is_none());
            }
            assert_eq!(actual, bytes);
        }
        assert!(package("v1.0.0", TARGETS[0], &binary, root.path()).is_err());
    }
}
