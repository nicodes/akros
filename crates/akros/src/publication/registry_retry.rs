use super::{ReleaseIdentity, Result, addon, command_output, hash, options, required, token};
use semver::Version;
use serde_json::Value;
use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::process::Command;

pub(super) fn run(arguments: &[OsString]) -> Result<()> {
    let flags = options(arguments, &["--tag-prefix", "--tag", "--sha256", "--addon"])?;
    let tag = token(required(&flags, "--tag")?)?;
    let prefix = token(required(&flags, "--tag-prefix")?)?;
    let digest = required(&flags, "--sha256")?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("An add-on registry retry requires an exact SHA-256 digest".into());
    }
    let addon = required(&flags, "--addon")?;
    addon::validate_name(addon)?;
    let name = format!("{addon}.zip");
    let version = Version::parse(
        tag.strip_prefix(prefix)
            .ok_or("Retry tag has the wrong prefix")?,
    )?;
    let identity = ReleaseIdentity::from_workflow()?;
    if env::var("GITHUB_EVENT_NAME").as_deref() != Ok("workflow_dispatch") {
        return Err("Add-on registry retry requires an explicit workflow dispatch".into());
    }
    if !Command::new("git")
        .args(["diff", "--quiet", "HEAD", "--"])
        .status()?
        .success()
    {
        return Err("Registry retry requires unchanged tracked source".into());
    }
    addon::check_version(&env::current_dir()?, &version)?;

    let tag_ref = format!("refs/tags/{tag}");
    let object = command_output(Command::new("git").args(["rev-parse", "--verify", &tag_ref]))?;
    let target = command_output(Command::new("git").args([
        "rev-parse",
        "--verify",
        &format!("{tag_ref}^{{commit}}"),
    ]))?;
    let target = target.trim();
    let scratch = tempfile::tempdir()?;
    fs::create_dir(scratch.path().join("addon"))?;
    fs::write(
        scratch.path().join("addon/plugin.cfg"),
        command_output(Command::new("git").args(["show", &format!("{target}:addon/plugin.cfg")]))?,
    )?;
    addon::check_version(scratch.path(), &version)?;

    let verify = || -> Result<()> {
        let main = github(&format!("repos/{}/git/ref/heads/main", identity.repository))?;
        if main["object"]["sha"].as_str() != Some(&identity.sha) {
            return Err("Main moved after the registry retry was dispatched".into());
        }
        let tag_info = github(&format!("repos/{}/git/ref/tags/{tag}", identity.repository))?;
        if tag_info["ref"].as_str() != Some(&tag_ref)
            || tag_info["object"]["sha"].as_str() != Some(object.trim())
        {
            return Err("Remote release tag differs from the accepted checkout".into());
        }
        let release = github(&format!(
            "repos/{}/releases/tags/{tag}",
            identity.repository
        ))?;
        verify_release(&release, tag, target, &name, digest)
    };
    verify()?;
    command_output(
        Command::new("gh")
            .args([
                "release",
                "download",
                tag,
                "--repo",
                &identity.repository,
                "--pattern",
                &name,
                "--dir",
            ])
            .arg(scratch.path()),
    )?;
    if hash(&scratch.path().join(&name))? != digest {
        return Err("Downloaded retry asset differs from the accepted SHA-256".into());
    }
    verify()?;
    if let Some(output) = env::var_os("GITHUB_OUTPUT") {
        writeln!(
            OpenOptions::new().append(true).open(output)?,
            "tag={tag}\nasset={name}\ncommit={target}\nsha256={digest}"
        )?;
    }
    println!("Verified {tag} {name} sha256:{digest}");
    Ok(())
}

fn github(endpoint: &str) -> Result<Value> {
    Ok(serde_json::from_str(&command_output(
        Command::new("gh").args(["api", endpoint]),
    )?)?)
}

fn verify_release(
    release: &Value,
    tag: &str,
    target: &str,
    asset: &str,
    digest: &str,
) -> Result<()> {
    let matching: Vec<_> = release["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["name"].as_str() == Some(asset))
        .collect();
    if release["draft"].as_bool() != Some(false)
        || release["tag_name"].as_str() != Some(tag)
        || release["target_commitish"].as_str() != Some(target)
        || !matches!(matching.as_slice(), [item] if item["digest"].as_str() == Some(&format!("sha256:{digest}")))
    {
        return Err(
            "Existing release does not match the exact retry tag, source, and asset digest".into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn r_addon_registry_retry_rejects_replaced_or_ambiguous_release_bytes() {
        let asset = json!({"name": "@owner_addon.zip", "digest": "sha256:digest"});
        let release = json!({"draft": false, "tag_name": "v1.0.0", "target_commitish": "source",
            "assets": [asset, {"name": "companion.sha256"}]});
        let verify = |release: &Value| {
            verify_release(release, "v1.0.0", "source", "@owner_addon.zip", "digest")
        };
        verify(&release).unwrap();
        for (field, value) in [
            ("draft", json!(true)),
            ("target_commitish", json!("main")),
            ("assets", json!([asset, asset])),
            (
                "assets",
                json!([{ "name": "@owner_addon.zip", "digest": "sha256:replaced" }]),
            ),
        ] {
            let mut changed = release.clone();
            changed[field] = value;
            assert!(verify(&changed).is_err());
        }
    }
}
