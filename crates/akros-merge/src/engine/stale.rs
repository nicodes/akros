use super::{
    Engine, Evaluation, Job, PROPOSED_MERGE_INPUTS, Pull, Run, State, Workflow, get, http_status,
    pages, valid_sha,
};
use crate::{GitHub, Result};
use serde_json::json;

impl<G: GitHub> Engine<'_, G> {
    pub(super) fn stale_validation(&mut self, evaluation: &mut Evaluation) -> Result<()> {
        let workflow = self.validation_workflow()?;
        let title = format!(
            "validate #{} {} {}",
            evaluation.number, evaluation.head, evaluation.base,
        );
        let runs: Vec<Run> = pages(
            self.github,
            &format!(
                "repos/{}/actions/workflows/{}/runs?branch=main&event=workflow_dispatch&head_sha={}",
                self.repository, workflow.id, evaluation.base
            ),
            Some("workflow_runs"),
        )?;
        let proof = runs
            .iter()
            .filter(|run| {
                run.workflow_id == workflow.id
                    && run.path == workflow.path
                    && run.validation_dispatch()
                    && run.head_sha == evaluation.base
                    && run.repository.matches(self.repository)
                    && run
                        .head_repository
                        .as_ref()
                        .is_some_and(|repository| repository.matches(self.repository))
                    && run
                        .actor
                        .as_ref()
                        .is_some_and(|actor| actor.login == "github-actions[bot]")
                    && run.display_title.as_deref() == Some(title.as_str())
            })
            .max_by_key(|run| (run.id, run.run_attempt));
        let Some(run) = proof else {
            return Ok(());
        };
        if run.status != "completed" {
            evaluation.state = State::Waiting;
            evaluation.reason = "Proposed merge validation is pending";
            return Ok(());
        }
        if run.conclusion.as_deref() != Some("success") {
            evaluation.state = State::Blocked;
            evaluation.reason = "Proposed merge validation failed";
            return Ok(());
        }
        let jobs: Vec<Job> = pages(
            self.github,
            &format!(
                "repos/{}/actions/runs/{}/attempts/{}/jobs",
                self.repository, run.id, run.run_attempt
            ),
            Some("jobs"),
        )?;
        let mut trees = jobs
            .iter()
            .filter(|job| {
                job.name == "Validate dependency merge"
                    && job.head_sha == evaluation.base
                    && job.run_attempt == run.run_attempt
                    && job.status == "completed"
                    && job.conclusion.as_deref() == Some("success")
            })
            .flat_map(|job| &job.steps)
            .filter(|step| {
                step.status == "completed" && step.conclusion.as_deref() == Some("success")
            })
            .filter_map(|step| {
                step.name
                    .strip_prefix("Validated tree ")
                    .filter(|tree| valid_sha(tree))
            });
        if let Some(tree) = trees.next()
            && trees.next().is_none()
        {
            evaluation.validated_tree = Some(tree.to_owned());
            evaluation.state = State::Ready;
            evaluation.reason = "Current head and base passed proposed merge validation";
        } else {
            evaluation.state = State::Blocked;
            evaluation.reason = "No unique successful receipt for the proposed merge tree";
        }
        Ok(())
    }

    pub(super) fn dispatch_validation(&mut self, evaluation: &mut Evaluation) -> Result<()> {
        let workflow = self.validation_workflow()?;
        if !self.workflow_accepts(&workflow, &evaluation.base, PROPOSED_MERGE_INPUTS)? {
            evaluation.state = State::Blocked;
            evaluation.reason = "Declare source, pr, and head under workflow_dispatch.inputs in ci.yml for proposed merge validation";
            return Ok(());
        }
        let fresh: Pull = get(
            self.github,
            &format!("repos/{}/pulls/{}", self.repository, evaluation.number),
        )?;
        if !fresh.eligible(self.repository)
            || fresh.head.sha != evaluation.head
            || fresh.mergeable == Some(false)
            || self.main()? != evaluation.base
        {
            evaluation.state = State::Waiting;
            evaluation.reason = "Pull request head or main changed before validation";
            return Ok(());
        }
        let payload = json!({
            "ref": "main",
            "inputs": {
                "source": evaluation.base,
                "pr": evaluation.number.to_string(),
                "head": evaluation.head,
            },
        });
        if let Err(error) = self.github.request(
            "POST",
            &format!(
                "repos/{}/actions/workflows/{}/dispatches",
                self.repository, workflow.id
            ),
            Some(&payload),
        ) {
            if http_status(error.as_ref()) != Some(422) {
                return Err(error);
            }
            evaluation.state = State::Blocked;
            evaluation.reason = "GitHub rejected the proposed merge dispatch. Check ci.yml workflow_dispatch inputs";
            return Ok(());
        }
        evaluation.state = State::ValidationRequested;
        evaluation.reason = "Dispatched validation for the exact proposed merge";
        Ok(())
    }

    fn validation_workflow(&mut self) -> Result<Workflow> {
        let workflow: Workflow = get(
            self.github,
            &format!("repos/{}/actions/workflows/ci.yml", self.repository),
        )?;
        if workflow.path != ".github/workflows/ci.yml" || workflow.state != "active" {
            return Err("The proposed merge requires the active ci.yml workflow".into());
        }
        Ok(workflow)
    }
}
