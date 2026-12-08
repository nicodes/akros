use serde_json::Value;
use std::collections::BTreeSet;
use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    let target = PathBuf::from(env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()))
        .canonicalize()?;
    let index = target.join("akros-test-artifacts.json");
    match env::args().nth(1).as_deref() {
        Some("build") => build(&target, &index),
        Some("test") => test(&target, &index),
        _ => Err("Usage: cargo_artifacts build|test".into()),
    }
}

fn build(target: &Path, index: &Path) -> Result<()> {
    match fs::remove_file(index) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let akros = format!("akros{}", env::consts::EXE_SUFFIX);
    if !Command::new(target.join("release").join(akros))
        .arg("version")
        .status()?
        .success()
    {
        return Err("The built Akros binary failed its version check".into());
    }
    let mut cargo = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args([
            "test",
            "--workspace",
            "--all-targets",
            "--locked",
            "--release",
            "--no-run",
            "--message-format=json",
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    let output = cargo.stdout.take().ok_or("Missing Cargo stdout")?;
    let executables = collect(target, BufReader::new(output));
    if !cargo.wait()?.success() {
        return Err("Cargo failed to build test executables".into());
    }
    let executables = executables?;
    if executables.is_empty() {
        return Err("Cargo produced no test executables".into());
    }
    let temporary = tempfile::NamedTempFile::new_in(target)?;
    serde_json::to_writer(temporary.as_file(), &executables)?;
    temporary.persist(index)?;
    Ok(())
}

fn collect(target: &Path, output: impl BufRead) -> Result<BTreeSet<PathBuf>> {
    let mut executables = BTreeSet::new();
    for line in output.lines() {
        let message: Value = serde_json::from_str(&line?)?;
        if message["reason"] == "compiler-message" {
            if let Some(rendered) = message["message"]["rendered"].as_str() {
                eprint!("{rendered}");
            }
        } else if message["reason"] == "compiler-artifact" && message["profile"]["test"] == true {
            let executable = message["executable"]
                .as_str()
                .ok_or("Missing Cargo test executable")?;
            let canonical = Path::new(executable).canonicalize()?;
            executables.insert(canonical.strip_prefix(target)?.to_owned());
        }
    }
    Ok(executables)
}

fn test(target: &Path, index: &Path) -> Result<()> {
    let file = File::open(index).map_err(|error| {
        format!("Cannot open the compiled test index. Run mise run build first. {error}")
    })?;
    let executables: BTreeSet<PathBuf> = serde_json::from_reader(BufReader::new(file))?;
    if executables.is_empty() {
        return Err("No compiled tests recorded. Run mise run build first.".into());
    }
    for executable in executables {
        let executable = target.join(&executable).canonicalize()?;
        if !executable.starts_with(target) || !executable.is_file() {
            return Err(format!("Invalid test executable {}", executable.display()).into());
        }
        if !Command::new(&executable).status()?.success() {
            return Err(format!("Tests failed in {}", executable.display()).into());
        }
    }
    Ok(())
}
