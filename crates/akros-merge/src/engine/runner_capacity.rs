use super::*;

const ATTEMPT_LIMIT: u64 = 3;
const RETRY_INTERVAL: time::Duration = time::Duration::minutes(15);
const RERUN_WINDOW: time::Duration = time::Duration::days(30);
const CAPACITY_MESSAGE: &str =
    "The job was not acquired by Runner of type hosted even after multiple attempts";

impl<G: GitHub> Engine<'_, G> {
    /// Recover CI without changing which pull requests Akros may merge.
    pub fn retry_runner_capacity(
        &mut self,
        authority: &str,
        completed: Option<(u64, u64)>,
    ) -> Result<()> {
        if self.main()? != authority {
            return Ok(());
        }
        let Some(workflow) = self.active_workflow("ci.yml")? else {
            return Ok(());
        };
        if let Some((id, attempt)) = completed {
            let run = self.capacity_run(id)?;
            if run.id == id
                && run.run_attempt == attempt
                && run.is_own_ci(&workflow, self.repository)
                && run.is_retry_source()
                && run.can_retry_capacity(OffsetDateTime::now_utc())
                && self.target_is_current(&run, authority)?
            {
                let history = self.capacity_history(&workflow, &run.head_sha)?;
                self.retry_capacity_job(&workflow, &run, &history, authority)?;
            }
            return Ok(());
        }

        // A scheduled or manual sweep can recover a run after a missed completion event.
        let pulls: Vec<Pull> = pages(
            self.github,
            &format!("repos/{}/pulls?state=open&base={BASE}", self.repository),
            None,
        )?;
        let mut heads = BTreeMap::<&str, BTreeSet<&str>>::new();
        heads.entry(authority).or_default();
        for pull in pulls
            .iter()
            .filter(|pull| pull.open_for_main(self.repository))
        {
            heads
                .entry(&pull.head.sha)
                .or_default()
                .insert(&pull.head.name);
        }
        for (head, branches) in heads {
            self.sweep_capacity(&workflow, head, &branches, authority)?;
        }
        Ok(())
    }

    fn sweep_capacity(
        &mut self,
        workflow: &Workflow,
        head: &str,
        branches: &BTreeSet<&str>,
        authority: &str,
    ) -> Result<()> {
        let history = self.capacity_history(workflow, head)?;
        let run = history
            .iter()
            .filter(|run| run.is_retry_source())
            .filter(|run| {
                if run.event == "pull_request" {
                    run.head_branch
                        .as_deref()
                        .is_some_and(|branch| branches.contains(branch))
                } else {
                    run.is_main_ci(authority)
                }
            })
            .max_by_key(|run| run.id);
        if let Some(run) = run {
            self.retry_capacity_job(workflow, run, &history, authority)?;
        }
        Ok(())
    }

    fn retry_capacity_job(
        &mut self,
        workflow: &Workflow,
        run: &Run,
        history: &[Run],
        authority: &str,
    ) -> Result<()> {
        if !run.can_retry_capacity(OffsetDateTime::now_utc()) || !retry_budget(run, history) {
            return Ok(());
        }
        let Some(job) = self.capacity_job(run)? else {
            return Ok(());
        };
        if !self.independent_jobs(workflow, &run.head_sha)? {
            return Ok(());
        }

        // merge.yml serializes Akros writers. Recheck all runs for this commit and the
        // individual run because a manual retry or a new run can happen in parallel.
        if self.main()? != authority
            || !self.target_is_current(run, authority)?
            || !retry_budget(run, &self.capacity_history(workflow, &run.head_sha)?)
        {
            return Ok(());
        }
        let fresh = self.capacity_run(run.id)?;
        if !fresh.same_attempt(run)
            || !fresh.is_own_ci(workflow, self.repository)
            || !fresh.is_retry_source()
            || !fresh.can_retry_capacity(OffsetDateTime::now_utc())
        {
            return Ok(());
        }
        self.github.request(
            "POST",
            &format!("repos/{}/actions/jobs/{job}/rerun", self.repository),
            None,
        )?;
        println!(
            "Requested CI attempt {} for {} after GitHub could not assign a hosted runner (run {}, job {job})",
            run.run_attempt + 1,
            run.head_sha,
            run.id
        );
        Ok(())
    }

    fn capacity_history(&mut self, workflow: &Workflow, head: &str) -> Result<Vec<Run>> {
        let runs: Vec<Run> = pages(
            self.github,
            &format!(
                "repos/{}/actions/workflows/{}/runs?head_sha={head}",
                self.repository, workflow.id
            ),
            Some("workflow_runs"),
        )?;
        Ok(runs
            .into_iter()
            .filter(|run| run.head_sha == head && run.is_own_ci(workflow, self.repository))
            .collect())
    }

    fn capacity_run(&mut self, id: u64) -> Result<Run> {
        get(
            self.github,
            &format!("repos/{}/actions/runs/{id}", self.repository),
        )
    }

    fn target_is_current(&mut self, run: &Run, authority: &str) -> Result<bool> {
        if run.event != "pull_request" {
            return Ok(run.is_main_ci(authority));
        }
        let pulls: Vec<Pull> = pages(
            self.github,
            &format!("repos/{}/commits/{}/pulls", self.repository, run.head_sha),
            None,
        )?;
        let mut matching = pulls.iter().filter(|pull| {
            pull.head.sha == run.head_sha
                && Some(pull.head.name.as_str()) == run.head_branch.as_deref()
                && pull
                    .head
                    .repo
                    .as_ref()
                    .is_some_and(|repo| repo.matches(self.repository))
                && date(pull.created_at.as_deref())
                    .zip(date(run.created_at.as_deref()))
                    .is_some_and(|(opened, queued)| opened <= queued)
        });
        Ok(matching
            .next()
            .is_some_and(|pull| pull.open_for_main(self.repository) && pull.base.sha == authority)
            && matching.next().is_none())
    }

    fn independent_jobs(&mut self, workflow: &Workflow, head: &str) -> Result<bool> {
        // GitHub's job rerun endpoint also reruns dependent jobs. Read the workflow at
        // the run's revision and require independent jobs with no nested workflow graph.
        let source = self.file_at(&workflow.path, head)?;
        let document = parse_yaml(&workflow.path, &source)?;
        Ok(document
            .get("jobs")
            .and_then(Value::as_object)
            .is_some_and(|jobs| {
                !jobs.is_empty()
                    && jobs.values().all(|job| {
                        job.is_object()
                            && job
                                .get("needs")
                                .is_none_or(|needs| needs.as_array().is_some_and(Vec::is_empty))
                            && job.get("uses").is_none()
                    })
            }))
    }

    fn capacity_job(&mut self, run: &Run) -> Result<Option<u64>> {
        let repository = self.repository;
        let mut jobs: Vec<CapacityJob> = pages(
            self.github,
            &format!("repos/{repository}/actions/runs/{}/jobs?filter=all", run.id),
            Some("jobs"),
        )?;
        if jobs.iter().any(|job| {
            job.run_id != run.id
                || job.head_sha != run.head_sha
                || !(1..=run.run_attempt).contains(&job.run_attempt)
                || job.status != "completed"
        }) {
            return Ok(None);
        }
        // GitHub can carry jobs from earlier attempts. Include their last results so an
        // earlier failure cannot disappear when a manual rerun selects a different job.
        jobs.sort_by(|a, b| a.name.cmp(&b.name).then(b.run_attempt.cmp(&a.run_attempt)));
        if jobs
            .windows(2)
            .any(|pair| pair[0].name == pair[1].name && pair[0].run_attempt == pair[1].run_attempt)
        {
            return Ok(None);
        }
        jobs.dedup_by(|a, b| a.name == b.name);
        let mut unsuccessful = jobs
            .iter()
            .filter(|job| !matches!(job.conclusion.as_deref(), Some("success" | "skipped")));
        let Some(job) = unsuccessful.next() else {
            return Ok(None);
        };
        if unsuccessful.next().is_some()
            || job.run_attempt != run.run_attempt
            || job.conclusion.as_deref() != Some("cancelled")
            || job.runner_id != Some(0)
            || !job.steps.is_empty()
        {
            return Ok(None);
        }

        let endpoint = format!("repos/{repository}/check-runs/{}", job.id);
        let check: CheckRun = get(self.github, &endpoint)?;
        let job_url = format!(
            "https://github.com/{repository}/actions/runs/{}/job/{}",
            run.id, job.id
        );
        if check.id != job.id
            || check.head_sha != run.head_sha
            || check.status != "completed"
            || check.conclusion.as_deref() != Some("cancelled")
            || check.details_url.as_deref() != Some(&job_url)
            || check.app.is_none_or(|app| app.slug != "github-actions")
        {
            return Ok(None);
        }

        let annotations: Vec<Value> = pages(self.github, &format!("{endpoint}/annotations"), None)?;
        let mut failures = annotations
            .iter()
            .filter(|note| note["annotation_level"] == "failure");
        Ok(failures
            .next()
            .filter(|note| note["path"] == ".github" && note["message"] == CAPACITY_MESSAGE)
            .filter(|_| failures.next().is_none())
            .map(|_| job.id))
    }
}

fn retry_budget(run: &Run, history: &[Run]) -> bool {
    let now = OffsetDateTime::now_utc();
    let mut count = 0_u64;
    let mut found = false;
    for other in history {
        if other.id == run.id {
            found |= other.same_attempt(run) && other.can_retry_capacity(now);
        }
        if (other.id == run.id && !other.same_attempt(run))
            || (other.is_retry_source()
                && (other.id > run.id || other.conclusion.as_deref() == Some("success")))
            || other.status != "completed"
            || other.run_attempt == 0
            || !other.cooled_down(now)
        {
            return false;
        }
        count = count.saturating_add(other.run_attempt);
    }
    found && count < ATTEMPT_LIMIT
}

impl Run {
    fn is_own_ci(&self, workflow: &Workflow, repository: &str) -> bool {
        self.workflow_id == workflow.id
            && self.path == workflow.path
            && self.repository.matches(repository)
            && self
                .head_repository
                .as_ref()
                .is_some_and(|repo| repo.matches(repository))
            && valid_sha(&self.head_sha)
    }

    fn is_retry_source(&self) -> bool {
        (self.event == "pull_request"
            || (matches!(self.event.as_str(), "push" | "workflow_dispatch")
                && self.head_branch.as_deref() == Some(BASE)))
            && !self.validation_dispatch()
    }

    fn is_main_ci(&self, authority: &str) -> bool {
        self.event != "pull_request"
            && self.head_branch.as_deref() == Some(BASE)
            && self.head_sha == authority
    }

    fn can_retry_capacity(&self, now: OffsetDateTime) -> bool {
        (1..ATTEMPT_LIMIT).contains(&self.run_attempt)
            && self.status == "completed"
            && matches!(self.conclusion.as_deref(), Some("failure" | "cancelled"))
            && date(self.created_at.as_deref()).is_some_and(|queued| now - queued < RERUN_WINDOW)
            && self.cooled_down(now)
    }

    fn cooled_down(&self, now: OffsetDateTime) -> bool {
        date(self.run_started_at.as_deref()).is_some_and(|started| now - started >= RETRY_INTERVAL)
    }

    fn same_attempt(&self, previous: &Self) -> bool {
        self.id == previous.id
            && self.run_attempt == previous.run_attempt
            && self.head_sha == previous.head_sha
            && self.head_branch == previous.head_branch
            && self.event == previous.event
            && self.run_started_at == previous.run_started_at
    }
}

fn date(value: Option<&str>) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(value?, &Rfc3339).ok()
}

#[derive(Deserialize)]
struct CapacityJob {
    id: u64,
    name: String,
    run_id: u64,
    head_sha: String,
    run_attempt: u64,
    status: String,
    conclusion: Option<String>,
    runner_id: Option<u64>,
    steps: Vec<Value>,
}
