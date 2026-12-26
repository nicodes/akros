use super::query;
use crate::GitHub;
use akros_config::is_commit_sha;
use serde::Serialize;
use serde_json::{Value, json};
use std::str::FromStr;

const DETAIL: &str = r#"query($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      state author { login } headRefOid
      labels(first: 100) { pageInfo { hasNextPage } nodes { name } }
      comments(last: 50) { nodes { author { __typename login } body } }
      commits(last: 1) { nodes { commit {
        oid
        statusCheckRollup { contexts(first: 100) {
          pageInfo { hasNextPage }
          nodes {
            __typename
            ... on CheckRun { name status conclusion isRequired(pullRequestNumber: $number) }
            ... on StatusContext { context state isRequired(pullRequestNumber: $number) }
          }
        } }
      } } }
    }
  }
}"#;

#[derive(Clone)]
pub struct PullSelection {
    repository: String,
    number: i32,
}

impl FromStr for PullSelection {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let error = "Expected one pull request as OWNER/REPOSITORY#NUMBER";
        let (repository, number) = text.split_once('#').ok_or(error)?;
        let (owner, name) = repository.split_once('/').ok_or(error)?;
        let valid = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part.len() <= 100
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        };
        let number = number.parse::<i32>().map_err(|_| error)?;
        if number <= 0 || !valid(owner) || !valid(name) {
            return Err(error);
        }
        Ok(Self {
            repository: repository.to_owned(),
            number,
        })
    }
}

#[derive(Serialize)]
pub struct PullDetail {
    pub version: u8,
    pub repository: String,
    pub number: i32,
    pub head_sha: Option<String>,
    pub review_label: Option<bool>,
    pub review_decision: &'static str,
    pub required_checks: &'static str,
    pub first_failing_required_check: Option<RequiredFailure>,
    pub error: Option<&'static str>,
}

#[derive(Serialize)]
pub struct RequiredFailure {
    pub name: String,
    pub state: String,
}

pub fn pull_detail(
    github: &mut impl GitHub,
    pull: &PullSelection,
    expected_head: Option<&str>,
) -> PullDetail {
    let mut detail = PullDetail {
        version: 1,
        repository: pull.repository.clone(),
        number: pull.number,
        head_sha: None,
        review_label: None,
        review_decision: "unknown",
        required_checks: "unknown",
        first_failing_required_check: None,
        error: None,
    };
    let (owner, repo) = pull.repository.split_once('/').unwrap();
    let Ok(data) = query(
        github,
        DETAIL,
        json!({"owner": owner, "repo": repo, "number": pull.number}),
    ) else {
        detail.error = Some("GitHub could not provide complete pull request data");
        return detail;
    };
    let pr = &data["repository"]["pullRequest"];
    if pr.is_null() {
        detail.error = Some("Pull request not found or not accessible");
        return detail;
    }
    detail.review_label = review_label(&pr["labels"]);
    let Some(head) = pr["headRefOid"].as_str().filter(|head| is_commit_sha(head)) else {
        return detail;
    };
    detail.head_sha = Some(head.to_owned());
    let commit = &pr["commits"]["nodes"][0]["commit"];
    if expected_head.is_some_and(|expected| !expected.eq_ignore_ascii_case(head))
        || commit["oid"].as_str() != Some(head)
        || pr["state"] != "OPEN"
        || !matches!(
            pr["author"]["login"].as_str(),
            Some("dependabot" | "dependabot[bot]")
        )
    {
        return detail;
    }
    let marker = format!("<!-- akros:review:{head} -->");
    if pr["comments"]["nodes"].as_array().is_some_and(|nodes| {
        nodes.iter().any(|comment| {
            let author = &comment["author"];
            author["__typename"] == "Bot"
                && matches!(
                    author["login"].as_str(),
                    Some("github-actions" | "github-actions[bot]")
                )
                && comment["body"]
                    .as_str()
                    .is_some_and(|body| body.contains(&marker))
        })
    }) {
        detail.review_decision = "current_head";
    }
    if let Some(failure) = required_failure(&commit["statusCheckRollup"]["contexts"]) {
        detail.required_checks = if failure.is_some() {
            "failure_observed"
        } else {
            "no_failure_observed"
        };
        detail.first_failing_required_check = failure;
    }
    detail
}

fn review_label(labels: &Value) -> Option<bool> {
    let names = labels["nodes"].as_array()?;
    if names.iter().any(|item| item["name"] == "akros:review") {
        return Some(true);
    }
    (labels["pageInfo"]["hasNextPage"] == false
        && names.iter().all(|item| item["name"].is_string()))
    .then_some(false)
}

// None means the evidence is incomplete. A complete list may contain no proven failures.
fn required_failure(contexts: &Value) -> Option<Option<RequiredFailure>> {
    if contexts["pageInfo"]["hasNextPage"] != false {
        return None;
    }
    let mut first = None;
    for check in contexts["nodes"].as_array()? {
        if !check["isRequired"].as_bool()? {
            continue;
        }
        let (name, state, failed) = match check["__typename"].as_str()? {
            "CheckRun" if check["status"].as_str()? == "COMPLETED" => {
                let state = check["conclusion"].as_str()?;
                (
                    check["name"].as_str()?,
                    state,
                    matches!(state, "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE"),
                )
            }
            "CheckRun" => continue,
            "StatusContext" => {
                let state = check["state"].as_str()?;
                (
                    check["context"].as_str()?,
                    state,
                    matches!(state, "FAILURE" | "ERROR"),
                )
            }
            _ => return None,
        };
        if failed && first.is_none() {
            first = Some(RequiredFailure {
                name: name.to_owned(),
                state: state.to_owned(),
            });
        }
    }
    Some(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "1111111111111111111111111111111111111111";
    const OLD: &str = "2222222222222222222222222222222222222222";

    struct Fixture {
        response: crate::Result<Value>,
        requests: usize,
    }

    impl GitHub for Fixture {
        fn request(
            &mut self,
            method: &str,
            path: &str,
            body: Option<&Value>,
        ) -> crate::Result<Value> {
            self.requests += 1;
            assert_eq!((method, path), ("POST", "graphql"));
            let body = body.unwrap();
            assert_eq!(
                body["variables"],
                json!({"owner": "example", "repo": "fixture", "number": 42})
            );
            let query = body["query"].as_str().unwrap();
            assert!(query.contains("comments(last: 50)"));
            assert!(query.contains("contexts(first: 100)"));
            assert!(query.contains("isRequired(pullRequestNumber: $number)"));
            std::mem::replace(&mut self.response, Err("unexpected extra request".into()))
        }
    }

    fn read(response: crate::Result<Value>, expected_head: Option<&str>) -> Value {
        let mut fixture = Fixture {
            response,
            requests: 0,
        };
        let pull = "example/fixture#42".parse().unwrap();
        let detail = pull_detail(&mut fixture, &pull, expected_head);
        assert_eq!(fixture.requests, 1);
        serde_json::to_value(detail).unwrap()
    }

    fn connection(nodes: Value) -> Value {
        json!({"pageInfo": {"hasNextPage": false}, "nodes": nodes})
    }

    fn response(head: &str, commit: &str, comments: Value, contexts: Value) -> Value {
        json!({"data": {"repository": {"pullRequest": {
            "state": "OPEN", "author": {"login": "dependabot"}, "headRefOid": head,
            "labels": connection(json!([{"name": "akros:review"}])),
            "comments": {"nodes": comments},
            "commits": {"nodes": [{"commit": {
                "oid": commit, "statusCheckRollup": {"contexts": contexts}
            }}]}
        }}}})
    }

    fn comment(kind: &str, login: &str, sha: &str) -> Value {
        json!({
            "author": {"__typename": kind, "login": login},
            "body": format!("Comment body must not appear.\n\n<!-- akros:review:{sha} -->"),
        })
    }

    #[test]
    fn detail_requires_a_current_bot_marker_and_does_not_echo_comments() {
        let checks = connection(json!([{
            "__typename": "CheckRun", "isRequired": true, "name": "Validate",
            "status": "COMPLETED", "conclusion": "SUCCESS"
        }]));
        let current = comment("Bot", "github-actions", HEAD);
        let report = read(
            Ok(response(HEAD, HEAD, json!([current]), checks.clone())),
            Some(HEAD),
        );
        assert_eq!(report["head_sha"], HEAD);
        assert_eq!(report["review_label"], true);
        assert_eq!(report["review_decision"], "current_head");
        assert_eq!(report["required_checks"], "no_failure_observed");
        assert!(!report.to_string().contains("Comment body"));

        for marker in [
            comment("Bot", "github-actions[bot]", OLD),
            comment("User", "github-actions", HEAD),
            comment("Bot", "example-bot", HEAD),
        ] {
            let report = read(
                Ok(response(HEAD, HEAD, json!([marker]), checks.clone())),
                None,
            );
            assert_eq!(report["review_label"], true);
            assert_eq!(report["review_decision"], "unknown");
        }
    }

    #[test]
    fn detail_reports_only_the_first_proven_required_failure() {
        let optional = json!({
            "__typename": "CheckRun", "isRequired": false, "name": "Optional",
            "status": "COMPLETED", "conclusion": "FAILURE"
        });
        let required = json!({
            "__typename": "StatusContext", "isRequired": true, "context": "Required CI",
            "state": "ERROR"
        });
        let other = json!({
            "__typename": "CheckRun", "isRequired": true, "name": "Other required",
            "status": "COMPLETED", "conclusion": "FAILURE"
        });
        let report = read(
            Ok(response(
                HEAD,
                HEAD,
                json!([]),
                connection(json!([optional, required, other])),
            )),
            None,
        );
        assert_eq!(report["required_checks"], "failure_observed");
        assert_eq!(
            report["first_failing_required_check"],
            json!({"name": "Required CI", "state": "ERROR"})
        );
        let report = read(
            Ok(response(
                HEAD,
                HEAD,
                json!([]),
                connection(json!([optional])),
            )),
            None,
        );
        assert_eq!(report["required_checks"], "no_failure_observed");
        assert!(report["first_failing_required_check"].is_null());
    }

    #[test]
    fn detail_does_not_infer_evidence_from_changed_heads_or_incomplete_queries() {
        let comments = json!([comment("Bot", "github-actions[bot]", HEAD)]);
        let check = json!({
            "__typename": "CheckRun", "isRequired": true, "name": "Validate",
            "status": "COMPLETED", "conclusion": "FAILURE"
        });
        let complete = connection(json!([check]));
        let mixed = json!({"pageInfo": {"hasNextPage": true}, "nodes": [check]});
        let ambiguous = connection(
            json!([{"__typename": "CheckRun", "status": "COMPLETED", "conclusion": "FAILURE"}]),
        );
        for (data, expected) in [
            (
                response(HEAD, HEAD, comments.clone(), complete.clone()),
                Some(OLD),
            ),
            (response(HEAD, OLD, comments.clone(), complete), None),
            (response(HEAD, HEAD, json!([]), mixed), None),
            (response(HEAD, HEAD, json!([]), ambiguous), None),
            (response(HEAD, HEAD, json!([]), Value::Null), None),
        ] {
            let report = read(Ok(data), expected);
            assert_eq!(report["review_decision"], "unknown");
            assert_eq!(report["required_checks"], "unknown");
            assert!(report["first_failing_required_check"].is_null());
        }
        let mut partial = response(HEAD, HEAD, comments, connection(json!([check])));
        partial["errors"] = json!([{"message": "Unavailable check context"}]);
        for result in [Ok(partial), Err("denied".into())] {
            let report = read(result, None);
            assert!(report["error"].is_string());
            assert!(report["review_label"].is_null());
            assert_eq!(report["review_decision"], "unknown");
            assert_eq!(report["required_checks"], "unknown");
        }
    }
}
