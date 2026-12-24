//! Base branch CI maintenance shared by Pickup and the unscoped Fix Pass.

use super::*;
use crate::git::Git;
use crate::labels::{FLAKY_TEST, Label, NEEDS_INFO, READY_FOR_AGENT};
use crate::reservation::Reservation;
use sha2::{Digest, Sha256};

const TITLE_PREFIX: &str = "CI red on ";
const FLAKY_PREFIX: &str = "Flaky CI on ";
const GRACE: chrono::Duration = chrono::Duration::minutes(30);

struct BaseCiEvidence {
    base: String,
    run: PushRun,
    failed: Vec<Job>,
    previous: Option<PushRun>,
}

pub(crate) enum BaseCiAction {
    Nothing,
    RerunRequested,
    CiRedFiled(IssueUrl),
    FlakyFiled(IssueUrl),
    Commented(IssueUrl),
}

pub(crate) enum RepairOutcome {
    Clear,
    Skipped(String),
    Run(crate::run::Ended),
}

pub(crate) struct Repair<'a> {
    pub branch: String,
    pub unchanged: &'a UnchangedAttempt<'a>,
    pub failed: Vec<Check>,
    pub repository: &'a IssueUrl,
}

fn repair_branch(base: &str, tip: &str) -> String {
    format!("fix-{base}-{}", crate::ci::short(tip))
}

// Remember attempts with no changes locally, without an empty branch on origin.
pub(crate) struct UnchangedAttempt<'a> {
    git: &'a Git,
    reference: String,
    tip: &'a str,
}

impl<'a> UnchangedAttempt<'a> {
    fn new(git: &'a Git, base: &str, tip: &'a str) -> Self {
        // Hash the Base branch so slashes and long names cannot collide with
        // the commit segment or ref limits.
        let reference = format!(
            "refs/thirdshift/base-ci-unchanged/{:x}/{tip}",
            Sha256::digest(base.as_bytes())
        );
        Self {
            git,
            reference,
            tip,
        }
    }

    fn recorded(&self) -> Result<bool> {
        Ok(!self
            .git
            .run(&["for-each-ref", "--format=%(refname)", &self.reference])?
            .is_empty())
    }

    pub(crate) fn record(&self) -> Result<()> {
        self.git.run(&["update-ref", &self.reference, self.tip])?;
        Ok(())
    }
}

enum CiRead {
    Preliminary,
    Reserved,
}

enum Observation<Outcome, Work> {
    Done(Outcome),
    Act {
        rerun: Option<Rerun<Outcome>>,
        fallback: Work,
    },
}

struct Rerun<Outcome> {
    run: u64,
    success: Outcome,
    progress: String,
    refusal: String,
}

enum RerunDecision {
    Reported(u64),
    Rerun(u64, Vec<Job>),
    NoJobs,
    Ineligible,
}

impl GitHub {
    // The first observation can only rule work out. Another Pass can publish
    // evidence or request a re-run before we acquire the origin ref.
    fn maintain_base_ci<Outcome, Work>(
        &self,
        git: &Git,
        repo: &Repo,
        reserved: Outcome,
        observe: impl Fn(CiRead) -> Result<Observation<Outcome, Work>>,
        fallback: impl FnOnce(Work) -> Result<Outcome>,
    ) -> Result<Outcome> {
        if let Observation::Done(outcome) = observe(CiRead::Preliminary)? {
            return Ok(outcome);
        }
        let Some(_held) = Reservation::ci_red(git)? else {
            return Ok(reserved);
        };
        let (rerun, work) = match observe(CiRead::Reserved)? {
            Observation::Done(outcome) => return Ok(outcome),
            Observation::Act { rerun, fallback } => (rerun, fallback),
        };
        if let Some(request) = rerun {
            match self.rerun_failed_jobs_in(repo, request.run) {
                Ok(()) => {
                    crate::progress::step(request.progress);
                    return Ok(request.success);
                }
                Err(error) => crate::progress::warn(&error, format_args!("{}", request.refusal)),
            }
        }
        // Hold the reservation through all publication, including Delivery.
        fallback(work)
    }

    fn rerun_decision(
        &self,
        repo: &Repo,
        base: &str,
        failure: Option<&PushRun>,
    ) -> Result<RerunDecision> {
        let Some(run) = failure.filter(|run| run.run_attempt == 1) else {
            return Ok(RerunDecision::Ineligible);
        };
        let failed = self.failed_push_jobs(repo, run)?;
        if failed.is_empty() {
            return Ok(RerunDecision::NoJobs);
        }
        if self.base_ci_rerun_reported(repo, base, run)? {
            return Ok(RerunDecision::Reported(run.id));
        }
        Ok(RerunDecision::Rerun(run.id, failed))
    }
}

impl BaseCiEvidence {
    fn flaky(&self) -> bool {
        self.run.conclusion.as_deref() == Some("success")
    }

    fn failed_attempt_marker(&self) -> String {
        format!(
            "<!-- thirdshift:base-ci-flaky {}/{} -->",
            self.run.id,
            self.run.run_attempt - 1
        )
    }
}

#[derive(Deserialize)]
struct PushRun {
    id: u64,
    status: String,
    conclusion: Option<String>,
    updated_at: DateTime<Utc>,
    head_sha: String,
    html_url: String,
    run_attempt: u64,
}

#[derive(Deserialize)]
struct Job {
    id: u64,
    name: String,
    conclusion: Option<String>,
}

struct CiReport {
    title: String,
    body: String,
    tests: Vec<String>,
}

fn failing_test_name(line: &str) -> Option<&str> {
    if let Some((_, rest)) = line.split_once("test ")
        && let Some((name, _)) = rest.split_once(" ...")
    {
        return Some(name.trim());
    }
    if let Some((_, rest)) = line.split_once("FAIL [")
        && let Some((_, test)) = rest.split_once("] ")
    {
        return test.split_whitespace().last();
    }
    for marker in ["✕", "×", "✖"] {
        if let Some((_, name)) = line.split_once(marker) {
            if name.trim() == "failing tests:" {
                return None;
            }
            return Some(name.trim().split(" (").next().unwrap());
        }
    }
    line.split_once("not ok ")?
        .1
        .split_once(" - ")
        .map(|(_, name)| name.trim())
}

impl GitHub {
    /// Outsiders can open an issue or comment with any text. Only a Trusted
    /// author's report is dedup evidence, and only that issue may receive the
    /// owner's CI comment.
    fn trusted_report(&self, record: &serde_json::Value) -> Result<bool> {
        self.trusted_commenter(
            record["author_association"].as_str().unwrap_or(""),
            record["user"]["login"].as_str(),
        )
    }
}

fn mentions_test(text: &str, test: &str) -> bool {
    fn continues_name(mut characters: impl Iterator<Item = char>) -> bool {
        let name_character =
            |character: char| character.is_alphanumeric() || "_:/-".contains(character);
        match characters.next() {
            // An internal dot joins an identifier; a sentence's final period
            // still delimits a test named in prose.
            Some('.') => characters.next().is_some_and(name_character),
            Some(character) => name_character(character),
            None => false,
        }
    }
    text.match_indices(test).any(|(start, _)| {
        !continues_name(text[..start].chars().rev())
            && !continues_name(text[start + test.len()..].chars())
    })
}

fn attempt_line(run: &PushRun) -> String {
    format!(
        "\nAttempt {} ({}): {}/attempts/{}\n",
        run.run_attempt,
        run.conclusion.as_deref().unwrap_or("unfinished"),
        run.html_url,
        run.run_attempt
    )
}

fn job_log_failure_reason(error: &anyhow::Error) -> String {
    // Only publish fixed descriptions and status codes. gh can include private
    // request details in its diagnostics.
    if let Some(CommandFailure::Rejected { stderr, .. }) = error.downcast_ref::<CommandFailure>()
        && let Some(status) = check_read::http_status(stderr)
    {
        return format!("GitHub returned HTTP {status}");
    }
    operational_cause(error)
        .unwrap_or("GitHub CLI read failed")
        .into()
}

/// A CI-red report a person can investigate without job names or log lines.
/// The same text is the body of a new Ticket and the comment on an open one.
fn ci_red_report(failure: &BaseCiEvidence) -> CiReport {
    let BaseCiEvidence {
        base,
        run,
        previous,
        ..
    } = failure;
    let mut body = format!(
        "The latest push CI on `{base}` failed.\n\nFailing commit: `{}`\nRun: {}\n",
        run.head_sha, run.html_url,
    );
    if let Some(previous) = previous {
        body.push_str(&attempt_line(previous));
    }
    body.push_str(&attempt_line(run));
    body.push_str(&format!(
        "\n<!-- thirdshift:base-ci-commit {} -->\n",
        run.head_sha
    ));
    CiReport {
        title: format!("{TITLE_PREFIX}{base}"),
        body,
        tests: Vec::new(),
    }
}

impl GitHub {
    fn latest_push_run(&self, repo: &Repo, base: &str) -> Result<Option<PushRun>> {
        let query =
            serde_urlencoded::to_string([("branch", base), ("event", "push"), ("per_page", "1")])?;
        let runs = self.gh_json(&[
            "api",
            &format!("repos/{}/actions/runs?{query}", repo.slug()),
        ])?;
        runs["workflow_runs"]
            .as_array()
            .context("CI response has no workflow_runs")?
            .first()
            .map(|run| serde_json::from_value(run.clone()).map_err(Into::into))
            .transpose()
    }

    /// Keep the reservation until Fix has finished Delivery and recorded its outcome.
    pub(crate) fn repair_base_ci(
        &self,
        launch: &crate::launch::Launch,
        repair: impl FnOnce(Repair) -> Result<crate::run::Ended>,
    ) -> Result<RepairOutcome> {
        let repo = &launch.repo;
        let base = launch.base.name();
        let tip = launch.base.origin_commit();
        let git = launch.directory.git();
        let unchanged = UnchangedAttempt::new(git, base, tip);
        // Delivery and the check reader take an IssueUrl. BaseBranch context
        // must never read or close this repository-only anchor.
        let repository = IssueUrl {
            url: format!("https://github.com/{}", repo.slug()),
            owner: repo.owner.clone(),
            repo: repo.name.clone(),
            number: 0,
        };
        let reserved = || RepairOutcome::Skipped("Base branch CI is reserved on origin".into());
        self.maintain_base_ci(
            git,
            repo,
            reserved(),
            |read| {
                if unchanged.recorded()? {
                    return Ok(Observation::Done(RepairOutcome::Skipped(format!(
                        "CI-fix already found nothing to change on {base} at {tip}"
                    ))));
                }
                match self.base_tip_ci(&repository, base, tip) {
                    Err(_)
                        if matches!(read, CiRead::Preliminary)
                            && Reservation::ci_red_is_held(git).unwrap_or(false) =>
                    {
                        Ok(Observation::Done(reserved()))
                    }
                    result => result,
                }
            },
            |failed| {
                let branch = repair_branch(base, tip);
                if self.base_fix_pr_exists(repo, &branch)? || git.on_origin(&branch)? {
                    return Ok(RepairOutcome::Skipped(format!(
                        "a repair branch or pull request from {branch} already exists"
                    )));
                }
                repair(Repair {
                    branch,
                    unchanged: &unchanged,
                    failed,
                    repository: &repository,
                })
                .map(RepairOutcome::Run)
            },
        )
    }

    fn base_tip_ci(
        &self,
        repository: &IssueUrl,
        base: &str,
        tip: &str,
    ) -> Result<Observation<RepairOutcome, Vec<Check>>> {
        let pending = || RepairOutcome::Skipped(format!("CI on {base} is pending or re-running"));
        let repo = repository.repo();
        let run = self
            .latest_push_run(&repo, base)?
            .filter(|run| run.head_sha == tip);
        if run.as_ref().is_some_and(|run| run.status != "completed") {
            return Ok(Observation::Done(pending()));
        }
        let mut checks = self.checks_on(repository, tip)?;
        if crate::ci::has_pending(&checks) {
            return Ok(Observation::Done(pending()));
        }
        let failed_run = run.filter(|run| run.conclusion.as_deref() == Some("failure"));
        if let Some(run) = &failed_run
            && !checks.iter().any(|check| {
                let workflow = check
                    .workflow_run
                    .map(|run| run.id)
                    .or_else(|| check.job.map(|job| job.workflow_run));
                workflow == Some(run.id) && crate::ci::needs_repair(std::slice::from_ref(check))
            })
        {
            checks.push(Check {
                name: "push workflow".into(),
                conclusion: Conclusion::Failure,
                url: Some(run.html_url.clone()),
                job: None,
                workflow_run: None,
            });
        }
        let checks = crate::ci::base_failures(checks);
        if checks.is_empty() {
            return Ok(Observation::Done(RepairOutcome::Clear));
        }
        let rerun = match self.rerun_decision(&repo, base, failed_run.as_ref())? {
            RerunDecision::Reported(id) => {
                return Ok(Observation::Done(RepairOutcome::Skipped(format!(
                    "CI run {id} on {base} already has a report or repair"
                ))));
            }
            RerunDecision::Rerun(id, _) => Some(Rerun {
                run: id,
                success: pending(),
                progress: format!("re-running failed jobs of run {id} on {base}"),
                refusal: format!("could not re-run CI on {base}; checking failures for repair"),
            }),
            RerunDecision::NoJobs | RerunDecision::Ineligible => None,
        };
        Ok(Observation::Act {
            rerun,
            fallback: checks,
        })
    }

    /// Exact head matching across all states also suppresses retries of drafts
    /// left by a failed attempt. Forks with the same branch name do not cover it.
    fn base_fix_pr_exists(&self, repo: &Repo, branch: &str) -> Result<bool> {
        Ok(!self.base_fix_prs(repo, branch)?.is_empty())
    }

    fn base_fix_prs(&self, repo: &Repo, branch: &str) -> Result<Vec<Value>> {
        let listed = self.gh_json(&[
            "pr",
            "list",
            "--repo",
            &repo.slug(),
            "--head",
            branch,
            "--state",
            "all",
            "--limit",
            "1000",
            "--json",
            "isCrossRepository,body",
        ])?;
        Ok(listed
            .as_array()
            .context("PR listing is not an array")?
            .iter()
            .filter(|pr| pr["isCrossRepository"] == false)
            .cloned()
            .collect())
    }

    /// Either kind of Pass can leave a fallback after a refused re-run.
    /// Match the workflow run's link in that evidence so a distinct workflow
    /// failing on the same commit can still receive its first re-run.
    fn base_ci_rerun_reported(&self, repo: &Repo, base: &str, run: &PushRun) -> Result<bool> {
        let run_url = run.html_url.as_str();
        let job_url = format!("{run_url}/job/");
        let branch = repair_branch(base, &run.head_sha);
        if self.base_fix_prs(repo, &branch)?.iter().any(|pr| {
            pr["body"]
                .as_str()
                .unwrap_or_default()
                .lines()
                .filter_map(|line| line.strip_prefix("- ")?.split_ascii_whitespace().last())
                .any(|url| url == run_url || url.starts_with(&job_url))
        }) {
            return Ok(true);
        }

        let report_line = format!("Run: {run_url}");
        let has_run = |item: &Value| {
            item["body"]
                .as_str()
                .is_some_and(|body| body.lines().any(|line| line == report_line))
        };
        let issues = match self.base_ci_reports(repo, "open") {
            Err(_) if !self.has_issues(&repo.slug()).unwrap_or(true) => return Ok(false),
            result => result?,
        };
        for issue in issues {
            if issue.get("pull_request").is_some()
                || !issue["title"]
                    .as_str()
                    .is_some_and(|title| title.starts_with(TITLE_PREFIX))
                || issue["labels"]
                    .as_array()
                    .context("issue has no labels")?
                    .iter()
                    .any(|label| {
                        label["name"]
                            .as_str()
                            .is_some_and(|name| NEEDS_INFO.is_named(name))
                    })
                || !self.trusted_report(&issue)?
            {
                continue;
            }
            if has_run(&issue) {
                return Ok(true);
            }
            let number = issue["number"].as_u64().context("issue has no number")?;
            for comment in self.issue_comment_items(&repo.slug(), number)? {
                if has_run(&comment) && self.trusted_report(&comment)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn base_ci_reports(&self, repo: &Repo, state: &str) -> Result<Vec<Value>> {
        self.gh_api_items(
            &format!(
                "repos/{}/issues?state={state}&sort=created&direction=desc&per_page=100",
                repo.slug()
            ),
            "",
        )
    }

    pub(crate) fn close_base_ci_issues(&self, repo: &Repo, base: &str, pr: &str) -> Result<()> {
        let title = format!("CI red on {base}");
        // CI-red reports need no particular label; Base fixes are labelled.
        let issues = self.gh_api_items(
            &format!("repos/{}/issues?state=open&per_page=100", repo.slug()),
            "",
        )?;
        for issue in issues {
            if issue.get("pull_request").is_some() {
                continue;
            }
            let name = issue["title"].as_str().unwrap_or("");
            if name != title && !name.starts_with(&format!("{title}: ")) {
                continue;
            }
            let url = IssueUrl::parse(issue["html_url"].as_str().context("issue has no URL")?)?;
            self.close_issue(
                &url,
                &format!(
                    "Closed by {pr}, merged into {base} by a thirdshift Fix run with Self-merge."
                ),
            )?;
        }
        Ok(())
    }

    /// Read the latest push attempt and its preceding outcome. A pending latest
    /// run hides earlier failures. A failed evidence read never publishes a
    /// Ticket. Flaky reports read job logs before publication; a CI-red report
    /// does not.
    pub(crate) fn report_base_ci(
        &self,
        git: &Git,
        repo: &Repo,
        base: &str,
    ) -> Result<BaseCiAction> {
        self.maintain_base_ci(
            git,
            repo,
            BaseCiAction::Nothing,
            |_| self.observe_report(repo, base),
            |failure| self.publish_report(repo, failure),
        )
    }

    fn observe_report(
        &self,
        repo: &Repo,
        base: &str,
    ) -> Result<Observation<BaseCiAction, BaseCiEvidence>> {
        let Some(run) = self.latest_push_run(repo, base)? else {
            return Ok(Observation::Done(BaseCiAction::Nothing));
        };
        let flaky = run.conclusion.as_deref() == Some("success");
        if run.status != "completed"
            || !matches!(run.conclusion.as_deref(), Some("success" | "failure"))
            || (flaky && run.run_attempt == 1)
            || (!flaky
                && run.run_attempt > 1
                && Utc::now().signed_duration_since(run.updated_at) <= GRACE)
        {
            return Ok(Observation::Done(BaseCiAction::Nothing));
        }
        let previous: Option<PushRun> = if run.run_attempt > 1 {
            Some(serde_json::from_value(self.gh_json(&[
                "api",
                &format!(
                    "repos/{}/actions/runs/{}/attempts/{}",
                    repo.slug(),
                    run.id,
                    run.run_attempt - 1
                ),
            ])?)?)
        } else {
            None
        };
        if flaky
            && !previous
                .as_ref()
                .is_some_and(|run| run.conclusion.as_deref() == Some("failure"))
        {
            return Ok(Observation::Done(BaseCiAction::Nothing));
        }
        let (rerun, failed) = match self.rerun_decision(repo, base, (!flaky).then_some(&run))? {
            RerunDecision::Reported(_) => return Ok(Observation::Done(BaseCiAction::Nothing)),
            RerunDecision::NoJobs => (None, Vec::new()),
            RerunDecision::Rerun(id, jobs) => {
                let names = jobs
                    .iter()
                    .map(|job| job.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let request = Rerun {
                    run: id,
                    success: BaseCiAction::RerunRequested,
                    progress: format!("re-running failed jobs of run {id}: {names}"),
                    refusal: "could not re-run Base branch CI; falling back to CI-red filing"
                        .into(),
                };
                (Some(request), jobs)
            }
            RerunDecision::Ineligible => (
                None,
                self.failed_push_jobs(
                    repo,
                    if flaky {
                        previous.as_ref().unwrap()
                    } else {
                        &run
                    },
                )?,
            ),
        };
        Ok(Observation::Act {
            rerun,
            fallback: BaseCiEvidence {
                base: base.to_string(),
                run,
                failed,
                previous,
            },
        })
    }

    fn failed_push_jobs(&self, repo: &Repo, run: &PushRun) -> Result<Vec<Job>> {
        let jobs = self.gh_api_items(
            &format!(
                "repos/{}/actions/runs/{}/attempts/{}/jobs?per_page=100",
                repo.slug(),
                run.id,
                run.run_attempt
            ),
            "jobs",
        )?;
        let jobs: Vec<Job> = jobs
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<_, _>>()?;
        Ok(jobs
            .into_iter()
            .filter(|job| {
                matches!(
                    job.conclusion.as_deref(),
                    Some("failure" | "timed_out" | "action_required")
                )
            })
            .collect())
    }

    fn ci_report(&self, repo: &Repo, failure: &BaseCiEvidence) -> Result<CiReport> {
        if !failure.flaky() {
            // A CI-red Ticket names the commit and the attempts. Job names and
            // log lines stay out of the title and body, and out of a comment
            // on an open Ticket, which posts this same body. Logs are not read.
            return Ok(ci_red_report(failure));
        }
        let BaseCiEvidence {
            base,
            run,
            failed,
            previous,
        } = failure;
        // A failed workflow may have no jobs (for example an invalid workflow).
        // Its run still provides actionable evidence.
        let names = if failed.is_empty() {
            "workflow failure".to_string()
        } else {
            failed
                .iter()
                .map(|job| job.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut body = format!(
            "The same commit passed on re-run of the latest push CI on `{base}`. The recorded failure is the evidence; fix the test's dependence on timing or scheduling, or the race it exposes, without requiring reproduction on demand.\n\nFailing commit: `{}`\nFailed jobs: {names}\n\n{}\n",
            run.head_sha,
            failure.failed_attempt_marker(),
        );
        let mut tests = Vec::new();
        if let Some(previous) = previous {
            let jobs = self.failed_push_jobs(repo, previous)?;
            body.push_str(&self.push_attempt_evidence(repo, previous, &jobs, &mut tests)?);
        }
        body.push_str(&self.push_attempt_evidence(repo, run, &[], &mut tests)?);
        body.push_str(&format!(
            "\n<!-- thirdshift:base-ci-commit {} -->\n",
            run.head_sha
        ));
        Ok(CiReport {
            title: format!("{FLAKY_PREFIX}{base}: {names}"),
            body,
            tests,
        })
    }

    fn push_attempt_evidence(
        &self,
        repo: &Repo,
        run: &PushRun,
        failed: &[Job],
        tests: &mut Vec<String>,
    ) -> Result<String> {
        let mut body = attempt_line(run);
        for job in failed {
            body.push_str(&format!("\n### {}\n\n", job.name));
            let logs = match self.job_log(repo, job.id) {
                Ok(logs) => logs,
                Err(error) => {
                    self.interruption.check()?;
                    let reason = job_log_failure_reason(&error);
                    crate::progress::step(format_args!(
                        "warning: job {} log unavailable: {reason}.",
                        job.id
                    ));
                    body.push_str(&format!("Job log unavailable: {reason}.\n"));
                    continue;
                }
            };
            body.push_str("Recognizable failing test lines (up to 50):\n\n");
            // Preserve field separators and parse terminal strings across lines.
            let mut logs = strip_ansi_escapes::strip_str(logs.replace('\t', " "));
            logs.retain(|character| character == '\n' || !character.is_control());
            let mut found = false;
            for line in logs
                .lines()
                .filter(|line| {
                    line.contains("FAILED")
                        || line.contains("FAIL ")
                        || line.contains("✕")
                        || line.contains("×")
                        || line.contains("✖")
                        || line.contains("not ok ")
                })
                .take(50)
            {
                found = true;
                if let Some(test) = failing_test_name(line).filter(|name| !name.is_empty()) {
                    tests.push(test.to_string());
                }
                body.push_str("    ");
                body.extend(line.chars().take(500));
                body.push('\n');
            }
            if !found {
                body.push_str("No failing test names recognized in this job's logs.\n");
            }
        }
        Ok(body)
    }

    fn job_log(&self, repo: &Repo, job_id: u64) -> Result<String> {
        let path = format!("repos/{}/actions/jobs/{job_id}/logs", repo.slug());
        // API output is captured. Only the cleaned evidence goes into the Ticket.
        match self.gh_stdout(&["api", &path, "--allow-escape-sequences"]) {
            Err(error)
                if matches!(
                    error.downcast_ref::<CommandFailure>(),
                    Some(CommandFailure::Rejected { stderr, .. })
                        if stderr.lines().next() == Some("unknown flag: --allow-escape-sequences")
                ) =>
            {
                self.gh_stdout(&["api", &path])
            }
            result => result,
        }
    }

    /// Caller holds the repository-wide CI filing reservation. Use the REST
    /// issue list rather than the eventually indexed search API, and inspect
    /// every page irrespective of labels or Base branch.
    fn publish_report(&self, repo: &Repo, failure: BaseCiEvidence) -> Result<BaseCiAction> {
        if failure.run.run_attempt == 1 && failure.failed.is_empty() {
            crate::progress::step(format!(
                "warning: run {} has no failed jobs to re-run; falling back to CI-red filing",
                failure.run.id
            ));
        }
        let report = self.ci_report(repo, &failure)?;
        let state = if failure.flaky() { "all" } else { "open" };
        let issues = self.base_ci_reports(repo, state)?;
        // A title match on an outsider's issue still blocks a second CI-red
        // Ticket, as it did before evidence comments existed. It is not a
        // place to post that comment, and it is not a Flaky-test report.
        let mut untrusted_ci_red = false;
        for issue in issues {
            if issue.get("pull_request").is_some() {
                continue;
            }
            let title = issue["title"].as_str().context("issue has no title")?;
            let labels: Labels = issue["labels"]
                .as_array()
                .context("issue has no labels")?
                .iter()
                .map(|label| label["name"].as_str().context("label has no name"))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .collect();
            if !self.trusted_report(&issue)? {
                if !failure.flaky() && title.starts_with(TITLE_PREFIX) && !labels.has(NEEDS_INFO) {
                    untrusted_ci_red = true;
                }
                continue;
            }
            if failure.flaky() {
                let body = issue["body"].as_str().unwrap_or("");
                let open = issue["state"]
                    .as_str()
                    .is_some_and(|state| state.eq_ignore_ascii_case("open"));
                if body.contains(&failure.failed_attempt_marker())
                    || (open
                        && (title.starts_with(FLAKY_PREFIX) || labels.has(FLAKY_TEST))
                        && report
                            .tests
                            .iter()
                            .any(|test| mentions_test(body, test) || mentions_test(title, test)))
                {
                    return Ok(BaseCiAction::Nothing);
                }
            } else if title.starts_with(TITLE_PREFIX) && !labels.has(NEEDS_INFO) {
                let commit = format!("Failing commit: `{}`", failure.run.head_sha);
                if issue["body"].as_str().unwrap_or("").contains(&commit) {
                    return Ok(BaseCiAction::Nothing);
                }
                let number = issue["number"].as_u64().context("issue has no number")?;
                let comments = self.issue_comment_items(&repo.slug(), number)?;
                for comment in &comments {
                    if comment["body"].as_str().unwrap_or("").contains(&commit)
                        && self.trusted_report(comment)?
                    {
                        return Ok(BaseCiAction::Nothing);
                    }
                }
                let issue =
                    IssueUrl::parse(issue["html_url"].as_str().context("issue has no URL")?)?;
                self.comment_issue(&issue, &report.body)?;
                return Ok(BaseCiAction::Commented(issue));
            }
        }
        if untrusted_ci_red {
            return Ok(BaseCiAction::Nothing);
        }
        let mut labels = vec![Label::new("bug", "Something isn't working")];
        // A person writes the CI-red task, then applies ready-for-agent.
        // Flaky-test Tickets stay ready: their recorded failure is the task.
        if failure.flaky() {
            labels.push(FLAKY_TEST);
            labels.push(READY_FOR_AGENT);
        }
        let issue = self.create_issue_in(repo, &report.title, &report.body, &labels)?;
        Ok(if failure.flaky() {
            BaseCiAction::FlakyFiled(issue)
        } else {
            BaseCiAction::CiRedFiled(issue)
        })
    }
}
