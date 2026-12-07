use crate::Result;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::time::Duration;
use wait_timeout::ChildExt;

const MAX_RESPONSE: u64 = 8 * 1024 * 1024;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);

pub trait GitHub {
    fn request(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Value>;
}

#[derive(Default)]
pub struct Gh;

impl GitHub for Gh {
    fn request(&mut self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let mut command = Command::new("gh");
        command
            .args([
                "api",
                "--method",
                method,
                "-H",
                "Accept: application/vnd.github+json",
                path,
            ])
            .env("GH_PROMPT_DISABLED", "1")
            .stdin(if body.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if body.is_some() {
            command.args(["--input", "-"]);
        }
        let mut child = command.spawn()?;
        if let (Some(body), Some(mut input)) = (body, child.stdin.take()) {
            let bytes = serde_json::to_vec(body)?;
            if let Err(error) = input.write_all(&bytes) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.into());
            }
        }
        let stdout = child.stdout.take().ok_or("Missing GitHub API stdout")?;
        let stderr = child.stderr.take().ok_or("Missing GitHub API stderr")?;
        std::thread::scope(|scope| {
            let response = scope.spawn(|| bounded(stdout));
            let diagnostics = scope.spawn(|| bounded(stderr));
            let status = match child.wait_timeout(RESPONSE_TIMEOUT) {
                Ok(Some(status)) => status,
                failure => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(match failure {
                        Err(error) => error.into(),
                        _ => format!("GitHub API {method} exceeded 60 seconds").into(),
                    });
                }
            };
            let output = response
                .join()
                .map_err(|_| "GitHub API output reader failed")??;
            let errors = diagnostics
                .join()
                .map_err(|_| "GitHub API error reader failed")??;
            if !status.success() {
                let message = String::from_utf8_lossy(&errors)
                    .chars()
                    .take(500)
                    .collect::<String>();
                return Err(format!("GitHub API {method} failed: {}", message.trim()).into());
            }
            Ok(if output.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&output)?
            })
        })
    }
}

fn bounded(reader: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(MAX_RESPONSE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RESPONSE {
        return Err(io::Error::other("GitHub API response exceeds 8 MiB"));
    }
    Ok(bytes)
}

pub(crate) fn get<T: DeserializeOwned>(github: &mut impl GitHub, path: &str) -> Result<T> {
    Ok(serde_json::from_value(github.request("GET", path, None)?)?)
}

pub(crate) fn http_status(error: &dyn std::error::Error) -> Option<u16> {
    let message = error.to_string();
    let (_, status) = message.rsplit_once("(HTTP ")?;
    status.strip_suffix(')')?.parse().ok()
}

pub(crate) fn pages<T: DeserializeOwned>(
    github: &mut impl GitHub,
    path: &str,
    key: Option<&str>,
) -> Result<Vec<T>> {
    let separator = if path.contains('?') { '&' } else { '?' };
    let mut result = Vec::new();
    for page in 1..=10 {
        let mut response = github.request(
            "GET",
            &format!("{path}{separator}per_page=100&page={page}"),
            None,
        )?;
        let values = if let Some(key) = key {
            response
                .get_mut(key)
                .ok_or("GitHub response lacks its page collection")?
                .take()
        } else {
            response
        };
        let page: Vec<T> = serde_json::from_value(values)?;
        let done = page.len() < 100;
        result.extend(page);
        if done {
            return Ok(result);
        }
    }
    Err("GitHub pagination exceeds the reviewed limit".into())
}
