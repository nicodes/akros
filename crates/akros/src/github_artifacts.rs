use akros_merge::{Gh, GitHub};
use std::path::Path;
use std::process::Command;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) trait GitHubArtifacts: GitHub {
    fn download(
        &mut self,
        repository: &str,
        tag: &str,
        names: &[&str],
        directory: &Path,
    ) -> Result<()>;

    fn verify(
        &mut self,
        repository: &str,
        workflow: &str,
        source: &str,
        artifact: &Path,
    ) -> Result<()>;
}

impl GitHubArtifacts for Gh {
    fn download(
        &mut self,
        repository: &str,
        tag: &str,
        names: &[&str],
        directory: &Path,
    ) -> Result<()> {
        let mut command = Command::new("gh");
        command.args(["release", "download", tag, "--repo", repository]);
        for name in names {
            command.args(["--pattern", name]);
        }
        run(command.arg("--dir").arg(directory))
    }

    fn verify(
        &mut self,
        repository: &str,
        workflow: &str,
        source: &str,
        artifact: &Path,
    ) -> Result<()> {
        run(Command::new("gh")
            .args(["attestation", "verify"])
            .arg(artifact)
            .args([
                "--repo",
                repository,
                "--signer-workflow",
                workflow,
                "--source-ref",
                "refs/heads/main",
                "--source-digest",
                source,
                "--deny-self-hosted-runners",
            ]))
    }
}

fn run(command: &mut Command) -> Result<()> {
    let output = command.env("GH_PROMPT_DISABLED", "1").output()?;
    if output.status.success() {
        Ok(())
    } else {
        let diagnostics = String::from_utf8_lossy(&output.stderr);
        let message: String = diagnostics.trim().chars().take(500).collect();
        Err(format!("GitHub CLI failed: {message}").into())
    }
}
