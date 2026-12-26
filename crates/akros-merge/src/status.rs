//! Finds what needs somebody in many repositories with about one request for each.

use crate::{GitHub, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::fmt::Write;
use time::{Duration, OffsetDateTime, serde::rfc3339};

mod detail;
pub use detail::{PullDetail, PullSelection, pull_detail};

/// The robot runs each day, and GitHub can start a scheduled run some hours late.
const ROBOT_LIMIT: Duration = Duration::hours(48);
const ROBOT: &str = ".github/workflows/merge.yml";
const PULL_LIMIT: Duration = Duration::days(7);
/// A workflow that fails on some days needs somebody, also on the day after a good run.
const RECENT_RUNS: usize = 7;
const RECENT_LIMIT: Duration = Duration::days(7);
/// GitHub ends a query after 10 seconds, so ask for a few repositories at a time.
const BATCH: usize = 10;

const REPOSITORIES: &str = r#"query($owner: String!, $after: String) {
  repositoryOwner(login: $owner) {
    repositories(first: 100, after: $after, isArchived: false, ownerAffiliations: [OWNER]) {
      pageInfo { hasNextPage endCursor }
      nodes {
        nameWithOwner
        config: object(expression: "HEAD:akros.toml") { id }
        workflows: object(expression: "HEAD:.github/workflows") {
          ... on Tree { entries { path } }
        }
      }
    }
  }
}"#;

const PULLS: &str = "
fragment Pulls on Repository {
  pullRequests(first: 100, states: OPEN, orderBy: {field: CREATED_AT, direction: ASC}) {
    pageInfo { hasNextPage }
    nodes {
      number title createdAt url author { login }
      commits(last: 1) { nodes { commit { oid statusCheckRollup { state } } } }
    }
  }
}";

const ANNOTATIONS: &str = "query($run: URI!) {
  resource(url: $run) { ... on WorkflowRun { checkSuite { checkRuns(first: 50) { nodes {
    annotations(first: 20) { nodes { annotationLevel title message } }
  } } } } }
}";

#[derive(Debug, Serialize)]
pub struct Attention {
    pub repository: String,
    pub kind: &'static str,
    pub reason: String,
    pub url: String,
    #[serde(flatten)]
    pub pull_request: Option<PullObservation>,
}

#[derive(Debug, Serialize)]
pub struct PullObservation {
    pub number: u64,
    pub age_days: i64,
    pub head_sha: Option<String>,
    pub check_rollup: Option<String>,
}

#[derive(Debug)]
pub struct Status {
    pub repositories: usize,
    pub attention: Vec<Attention>,
}

/// Lists workflows whose newest scheduled run failed, or that failed two or more times recently, in
/// each repository with workflows. For repositories with a merge
/// robot, also lists robots that do not run and old Dependabot pull requests. Any request that
/// fails ends the search, so an empty list means that nothing needs attention.
pub fn status(github: &mut impl GitHub, owners: &[impl AsRef<str>]) -> Result<Status> {
    let mut repositories = Vec::new();
    for owner in owners {
        repositories.extend(with_workflows(github, owner.as_ref())?);
    }
    let mut attention = Vec::new();
    for batch in repositories.chunks(BATCH) {
        inspect(github, batch, &mut attention)?;
    }
    Ok(Status {
        repositories: repositories.len(),
        attention,
    })
}

fn with_workflows(github: &mut impl GitHub, owner: &str) -> Result<Vec<Listed>> {
    let mut repositories = Vec::new();
    let mut after = None;
    loop {
        let mut data = query(
            github,
            REPOSITORIES,
            json!({"owner": owner, "after": after}),
        )?;
        if data["repositoryOwner"].is_null() {
            return Err(format!("GitHub has no owner {owner}").into());
        }
        let page: Page<Listed> = take(&mut data["repositoryOwner"]["repositories"])?;
        repositories.extend(
            page.nodes
                .into_iter()
                .filter(|listed| listed.workflows.is_some()),
        );
        if !page.info.more {
            return Ok(repositories);
        }
        after = page.info.end;
    }
}

fn inspect(
    github: &mut impl GitHub,
    repositories: &[Listed],
    attention: &mut Vec<Attention>,
) -> Result<()> {
    let mut text = String::from("query {");
    for (index, Listed { name, .. }) in repositories.iter().enumerate() {
        let (owner, short) = name
            .split_once('/')
            .ok_or("GitHub sent a repository without an owner")?;
        write!(
            text,
            "\n  pulls{index}: repository(owner: \"{owner}\", name: \"{short}\") {{ ...Pulls }}\
             \n  robot{index}: resource(url: \"{}\") {{ ... on Workflow {{ state }} }}",
            robot_url(name)
        )?;
    }
    let mut data = query(github, &format!("{text}\n}}{PULLS}"), json!({}))?;
    let now = OffsetDateTime::now_utc();
    for (index, listed) in repositories.iter().enumerate() {
        let repository = &listed.name;
        let mut report = |kind, reason, url, pull_request| {
            attention.push(Attention {
                repository: repository.clone(),
                kind,
                reason,
                url,
                pull_request,
            });
        };
        let path = format!("repos/{repository}/actions/runs?event=schedule&per_page=100");
        let mut runs: Vec<Run> = take(&mut github.request("GET", &path, None)?["workflow_runs"])?;
        // A cancelled run proves nothing: a newer one replaced it, or the robot cannot finish and
        // is soon without a scheduled run. A workflow that is gone needs nobody.
        runs.retain(|run| run.conclusion.as_deref() != Some("cancelled") && listed.has(&run.path));

        let mut workflows: Vec<(&str, Vec<&Run>)> = Vec::new();
        for run in runs.iter().filter(|run| run.status == "completed") {
            match workflows.iter_mut().find(|(path, _)| *path == run.path) {
                // Leave out old runs, or a weekly workflow stays in the list for weeks.
                Some((_, recent)) => {
                    if recent.len() < RECENT_RUNS && now - run.created_at <= RECENT_LIMIT {
                        recent.push(run);
                    }
                }
                None => workflows.push((&run.path, vec![run])),
            }
        }
        for (path, recent) in workflows {
            let failures: Vec<_> = recent.iter().filter(|run| run.failed()).collect();
            let newest_failed = recent[0].failed();
            if !newest_failed && failures.len() < 2 {
                continue;
            }
            let name = path.rsplit('/').next().unwrap_or_default();
            let count = match recent.len() {
                1 => String::new(),
                total => format!(" {} of the last {total} runs", failures.len()),
            };
            let (kind, newest) = if newest_failed {
                ("failed-run", "")
            } else {
                ("frequent-failure", ", but not the newest")
            };
            let url = &failures[0].html_url;
            let reason = format!("{name} failed{count}{newest}: {}", annotation(github, url)?);
            report(kind, reason, url.clone(), None);
        }
        if !listed.robot() {
            continue;
        }
        let state = data[format!("robot{index}")]["state"].as_str();
        let stopped = match runs.iter().find(|run| run.path == ROBOT) {
            _ if state.is_some_and(|state| state != "ACTIVE") => Some("is disabled".to_owned()),
            None => Some("has no recent scheduled run".to_owned()),
            Some(run) if now - run.created_at > ROBOT_LIMIT => Some(format!(
                "has had no scheduled run since {}",
                run.created_at.date()
            )),
            _ => None,
        };
        if let Some(reason) = stopped {
            report(
                "robot-stopped",
                format!("merge.yml {reason}"),
                robot_url(repository),
                None,
            );
        }
        let pulls: Page<Pull> = take(&mut data[format!("pulls{index}")]["pullRequests"])?;
        for pull in old_dependency_pulls(pulls, now, repository)? {
            let commit = pull
                .commits
                .nodes
                .into_iter()
                .next()
                .flatten()
                .and_then(|node| node.commit);
            let (head_sha, check_rollup) = commit
                .map(|commit| (commit.oid, commit.rollup.map(|rollup| rollup.state)))
                .unwrap_or_default();
            let age_days = (now - pull.created).whole_days();
            let checks = check_rollup
                .as_deref()
                .map_or("none".to_owned(), str::to_lowercase);
            report(
                "old-pull-request",
                format!(
                    "#{} is {age_days} days old, checks: {checks}: {}",
                    pull.number, pull.title
                ),
                pull.url,
                Some(PullObservation {
                    number: pull.number,
                    age_days,
                    head_sha,
                    check_rollup,
                }),
            );
        }
    }
    Ok(())
}

fn old_dependency_pulls(
    pulls: Page<Pull>,
    now: OffsetDateTime,
    repository: &str,
) -> Result<Vec<Pull>> {
    let mut old = pulls
        .nodes
        .into_iter()
        .take_while(|pull| now - pull.created > PULL_LIMIT)
        .collect::<Vec<_>>();
    if pulls.info.more && old.len() == 100 {
        return Err(format!("{repository} has more than 100 old pull requests").into());
    }
    old.retain(|pull| {
        pull.author
            .as_ref()
            .is_some_and(|author| author.login == "dependabot")
    });
    Ok(old)
}

/// The reason that the failed run gives for itself.
fn annotation(github: &mut impl GitHub, run: &str) -> Result<String> {
    let mut data = query(github, ANNOTATIONS, json!({"run": run}))?;
    let checks: Nodes<Check> = take(&mut data["resource"]["checkSuite"]["checkRuns"])?;
    let failures: Vec<_> = checks
        .nodes
        .into_iter()
        .flat_map(|check| check.annotations.nodes)
        .filter(|note| note.level == "FAILURE")
        .collect();
    // Each failed step also has a general annotation with only its exit code.
    let best = failures
        .iter()
        .find(|note| !note.message.starts_with("Process completed with exit code"))
        .or(failures.first());
    Ok(best.map_or("no annotation".to_owned(), |note| {
        let message = note.message.lines().next().unwrap_or_default();
        match note.title.as_deref() {
            Some(title) if !title.is_empty() => format!("{title}: {message}"),
            _ => message.to_owned(),
        }
    }))
}

fn robot_url(repository: &str) -> String {
    format!("https://github.com/{repository}/actions/workflows/merge.yml")
}

fn query(github: &mut impl GitHub, text: &str, variables: Value) -> Result<Value> {
    let body = json!({"query": text, "variables": variables});
    let mut response = github.request("POST", "graphql", Some(&body))?;
    if let Some(errors) = response.get("errors") {
        return Err(format!("GitHub could not answer: {errors}").into());
    }
    Ok(response["data"].take())
}

fn take<T: DeserializeOwned>(value: &mut Value) -> Result<T> {
    Ok(serde_json::from_value(value.take())?)
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
struct Page<T> {
    nodes: Vec<T>,
    #[serde(rename = "pageInfo")]
    info: PageInfo,
}

#[derive(Deserialize)]
struct PageInfo {
    #[serde(rename = "hasNextPage")]
    more: bool,
    #[serde(rename = "endCursor")]
    end: Option<String>,
}

#[derive(Deserialize)]
struct Listed {
    #[serde(rename = "nameWithOwner")]
    name: String,
    config: Option<Value>,
    workflows: Option<Tree>,
}

impl Listed {
    fn robot(&self) -> bool {
        self.config.is_some() && self.has(ROBOT)
    }

    fn has(&self, workflow: &str) -> bool {
        self.workflows
            .as_ref()
            .is_some_and(|tree| tree.entries.iter().any(|entry| entry.path == workflow))
    }
}

#[derive(Deserialize)]
struct Tree {
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    path: String,
}

#[derive(Deserialize)]
struct Run {
    path: String,
    #[serde(with = "rfc3339")]
    created_at: OffsetDateTime,
    html_url: String,
    status: String,
    conclusion: Option<String>,
}

impl Run {
    /// Only for a completed run.
    fn failed(&self) -> bool {
        !matches!(
            self.conclusion.as_deref(),
            Some("success" | "skipped" | "neutral")
        )
    }
}

#[derive(Deserialize)]
struct Pull {
    number: u64,
    title: String,
    #[serde(rename = "createdAt", with = "rfc3339")]
    created: OffsetDateTime,
    url: String,
    author: Option<Author>,
    commits: Nodes<Option<PullCommit>>,
}

#[derive(Deserialize)]
struct Author {
    login: String,
}

#[derive(Deserialize)]
struct PullCommit {
    commit: Option<Commit>,
}

#[derive(Deserialize)]
struct Commit {
    oid: Option<String>,
    #[serde(rename = "statusCheckRollup")]
    rollup: Option<Rollup>,
}

#[derive(Deserialize)]
struct Rollup {
    state: String,
}

#[derive(Deserialize)]
struct Check {
    annotations: Nodes<Note>,
}

#[derive(Deserialize)]
struct Note {
    #[serde(rename = "annotationLevel")]
    level: String,
    title: Option<String>,
    message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_pull_age_excludes_exactly_seven_days() {
        let now = OffsetDateTime::UNIX_EPOCH + Duration::days(100);
        let exactly_seven_days = now - PULL_LIMIT;
        let pulls = [
            exactly_seven_days - Duration::seconds(1),
            exactly_seven_days,
            exactly_seven_days + Duration::seconds(1),
        ];
        let page = serde_json::from_value(json!({
            "pageInfo": { "hasNextPage": false },
            "nodes": pulls.iter().enumerate().map(|(index, created)| json!({
                "number": index + 1, "createdAt": created.format(&time::format_description::well_known::Rfc3339).unwrap(),
                "title": "Bump fixture", "url": "pull-1",
                "author": {"login": "dependabot"}, "commits": {"nodes": []},
            })).collect::<Vec<_>>()
        })).unwrap();
        let old = old_dependency_pulls(page, now, "example/fixture").unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].number, 1);
        assert_eq!((now - old[0].created).whole_days(), 7);
    }
}
