//! Pull request ownership for Spec Ticket accounting, Delivery and Review
//! readiness. Numbered observations, checklist edits, capture transitions,
//! readiness and merge reconciliation stay behind this interface.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};

use crate::child_run::SpecPr;
use crate::failed_run::PolicyRefusal;
use crate::github::review::ReviewPullRequest;
use crate::github::{GitHub, Mergeable, PrSnapshot, PrState, PullRequest as Record};
use crate::harness::Choice;
use crate::harness::built_with::MARKER as BUILT_WITH_MARKER;
use crate::issue::IssueUrl;
use crate::{poll, progress};

mod findings;
pub(crate) use findings::UnaddressedFindings;

/// Immutable information for reporting and confirmed Self-merge finishing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Identified {
    pub number: u64,
    pub url: String,
}

/// A terminal observation stops all Delivery mutations. Delivery may report
/// this as completion only after checking that no local work is left out.
#[derive(Debug)]
pub(crate) struct AlreadyMerged {
    pub pr: Identified,
    pub head: String,
}

impl std::fmt::Display for AlreadyMerged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PR {} is merged, not open", self.pr.url)
    }
}

impl std::error::Error for AlreadyMerged {}

/// The Spec PR a Spec run captured was closed, merged or retargeted under
/// it: no further Ticket may start, land or Self-merge on its Spec branch,
/// and no Recovery command may resume it.
#[derive(Debug)]
pub(crate) struct SpecPrChanged {
    pub url: String,
    pub change: SpecPrChange,
}

/// How a Spec PR changed under its Spec run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SpecPrChange {
    /// It is closed or merged.
    NotOpen(PrState),
    /// It targets `to`, not the Base branch `from` the Spec run chose.
    Retargeted { from: String, to: String },
}

impl SpecPrChange {
    /// How `pr`, a Spec PR into `base`, changed, if it did.
    fn of(pr: &Record, base: &str) -> Option<Self> {
        if !pr.is_open() {
            Some(Self::NotOpen(pr.state))
        } else if pr.base != base {
            Some(Self::Retargeted {
                from: base.to_string(),
                to: pr.base.clone(),
            })
        } else {
            None
        }
    }
}

impl std::fmt::Display for SpecPrChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the Spec PR {} was ", self.url)?;
        match &self.change {
            SpecPrChange::NotOpen(state) => write!(f, "{state}")?,
            SpecPrChange::Retargeted { from, to } => write!(f, "retargeted from {from} to {to}")?,
        }
        f.write_str(" under this Spec run")
    }
}

impl std::error::Error for SpecPrChanged {}

/// A gate error is terminal (`Err`). A refused request or moved Base returns
/// to the Repair loop. A successful guarded command needs no additional read.
pub(crate) enum MergeAttempt {
    Merged,
    Held(String),
    BaseMoved,
    Refused(anyhow::Error),
}

#[derive(Debug)]
struct SelfMergeGate;

impl std::fmt::Display for SelfMergeGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("checking Self-merge eligibility")
    }
}

/// Ticket accounting binds on resume or creation. Delivery binds lazily on
/// the first successful observation of the repository's own Issue branch. A wrong Base
/// branch still binds identity so Failed run salvage can draft that PR.
pub(crate) struct PullRequest<A = GitHub> {
    issue: IssueUrl,
    branch: String,
    base: String,
    identified: Option<Identified>,
    start_bodies: BTreeMap<u64, Option<String>>,
    look_up_opening_body: bool,
    scope: CaptureScope,
    security_review_count: Option<usize>,
    /// The Spec PR a Ticket's Self-merge into its Spec branch depends on.
    spec_pr: Option<SpecPr>,
    /// An adopted head needs recorded agent review before Self-merge.
    merge_hold: Option<String>,
    merge_label: Option<Box<crate::merge_label::MergeLabel>>,
    merged_by_label: bool,
    require_unstacked_base: bool,
    adapter: A,
}

/// How a readiness check differs by caller. Ordinary Delivery and Fix may
/// see a new head and wait for mergeability only within the grace period.
/// Review stands behind one exact head, rereads Review eligibility around
/// each numbered observation and waits until GitHub answers.
#[derive(Clone, Copy)]
enum Readiness<'h> {
    Delivery,
    Review {
        head: &'h str,
        label: Option<&'h str>,
    },
}

/// Settle mergeability on the same eligible head. When the caller requests a
/// hold label, stop waiting if it disappears.
pub(crate) fn settled_hold_snapshot(
    head: &str,
    mut observe: impl FnMut() -> Result<Option<PrSnapshot>>,
) -> Result<Option<PrSnapshot>> {
    let deadline = std::time::Instant::now() + poll::grace_period();
    let mut waiting_line = poll::WaitingLine::new();
    let mut backoff = poll::Backoff::new();
    while let Some(snapshot) = observe()?.filter(|snapshot| snapshot.head_commit == head) {
        if !snapshot.has_required_label
            || snapshot.mergeable != Mergeable::Unknown
            || std::time::Instant::now() >= deadline
        {
            return Ok(Some(snapshot));
        }
        if waiting_line.should_report(()) {
            progress::step(format!(
                "waiting for GitHub to calculate mergeability of PR {}",
                snapshot.pr.url
            ));
        }
        poll::sleep(backoff.observe((), std::time::Instant::now()))?;
    }
    Ok(None)
}

#[derive(PartialEq, Eq)]
enum CaptureScope {
    TicketAccounting,
    Delivery,
}

impl<A: Adapter> PullRequest<A> {
    pub fn new(issue: &IssueUrl, branch: &str, base: &str, adapter: A) -> Self {
        Self {
            issue: issue.clone(),
            branch: branch.to_string(),
            base: base.to_string(),
            identified: None,
            start_bodies: BTreeMap::new(),
            look_up_opening_body: false,
            scope: CaptureScope::Delivery,
            security_review_count: None,
            spec_pr: None,
            merge_hold: None,
            merge_label: None,
            merged_by_label: false,
            require_unstacked_base: false,
            adapter,
        }
    }

    /// Retain the body read during branch selection. Delivery still captures
    /// the PR identity at its normal observation.
    pub(crate) fn for_selection(
        issue: &IssueUrl,
        selection: &crate::branch::Selection,
        base: &str,
        adapter: A,
    ) -> Self {
        let mut target = Self::new(issue, selection.branch(), base, adapter);
        if let crate::branch::Selection::Continuation { first_bodies, .. } = selection {
            for (number, body) in first_bodies {
                target.remember_body(*number, body);
            }
        }
        target
    }

    /// Capture an explicit pull request before any publication or Repair.
    pub fn on_pull_request(
        pr: &crate::review::PullRequestUrl,
        branch: &str,
        base: &str,
        adapter: A,
    ) -> Self {
        let mut target = Self::new(&pr.issue, branch, base, adapter);
        target.identified = Some(Identified {
            number: pr.issue.number,
            url: pr.url.clone(),
        });
        target
    }

    pub fn hold_self_merge(&mut self, reason: String) {
        self.merge_hold = Some(reason);
    }

    pub(crate) fn remember_body(&mut self, number: u64, body: &str) {
        self.start_bodies
            .entry(number)
            .or_insert_with(|| Some(body.to_owned()));
    }

    /// Record a PR already present without binding Delivery's identity.
    pub(crate) fn observe_start_body(&mut self) -> Result<bool> {
        let selector = self.selector();
        let Some(snapshot) = self
            .adapter
            .observe(&self.issue, &selector, false, None)?
            .filter(|snapshot| snapshot.pr.is_open())
        else {
            return Ok(false);
        };
        self.check_ownership(
            &snapshot,
            &self.branch,
            self.identified.as_ref().map(|pr| pr.number),
        )?;
        self.remember_observed_body(&snapshot.pr);
        Ok(true)
    }

    pub(crate) fn before_opening_session(&mut self) -> Result<()> {
        // Recheck absence immediately before launching. A PR that appeared
        // during preflight belongs to the first observation, even if the
        // same GitHub account published it through another action.
        if !self.observe_start_body()? {
            self.observe_start_body()?;
        }
        self.look_up_opening_body = true;
        Ok(())
    }

    fn remember_observed_body(&mut self, pr: &Record) {
        let Some(body) = &pr.body else { return };
        self.start_bodies.entry(pr.number).or_insert_with(|| {
            if self.look_up_opening_body && pr.is_open() {
                match self.adapter.opening_body(&self.issue, pr.number) {
                    Ok(Some(opening_body)) => return Some(opening_body),
                    Ok(None) => {}
                    Err(error) => {
                        progress::warn(
                            &error,
                            format_args!("could not recover the PR's opening body"),
                        );
                        return None;
                    }
                }
            }
            Some(body.clone())
        });
    }

    pub(crate) fn use_merge_label(&mut self, label: Option<crate::merge_label::MergeLabel>) {
        self.merge_label = label.map(Box::new);
    }

    pub(crate) fn check_merge_label(&self) -> Result<()> {
        if let Some(label) = &self.merge_label {
            self.adapter.check_merge_label(&self.issue, label)?;
        }
        Ok(())
    }

    pub(crate) fn take_merged_label(&mut self) -> Option<Box<crate::merge_label::MergeLabel>> {
        if self.merged_by_label {
            self.merge_label.take()
        } else {
            None
        }
    }

    /// Review runs opt into checking this again immediately before each merge.
    pub(crate) fn require_unstacked_base(&mut self) {
        self.require_unstacked_base = true;
    }

    /// Resume accounting with an ordinary discovery, then draft the observed
    /// number only after a fresh numbered gate. Closed PRs allow a new landing.
    pub fn resume_spec(&mut self) -> Result<()> {
        self.scope = CaptureScope::TicketAccounting;
        let snapshot = self
            .adapter
            .observe(&self.issue, &self.branch, false, None)?;
        let Some(snapshot) = snapshot.filter(|snapshot| snapshot.pr.is_open()) else {
            return Ok(());
        };
        self.capture(&snapshot)?;
        self.validate(&snapshot, false)?;
        if !snapshot.pr.is_draft {
            let snapshot = self.accounting_snapshot(false)?;
            if !snapshot.pr.is_draft {
                self.adapter.draft(&self.issue, snapshot.pr.number, false)?;
            }
        }
        Ok(())
    }

    /// End Ticket accounting once, before Delivery's opening work. That
    /// session may replace the PR; the first later observation captures it.
    pub fn begin_delivery(&mut self) {
        if self.scope == CaptureScope::TicketAccounting {
            self.identified = None;
            self.scope = CaptureScope::Delivery;
        }
    }

    /// Progress text is optional. Failed reads and writes warn without
    /// replacing identity or granting readiness/merge authority; a captured
    /// Spec PR changed under the Spec run is [`SpecPrChanged`].
    pub fn show_checklist(&mut self, checklist: &str) -> Result<()> {
        if self.identified.is_none() {
            return Ok(());
        }
        if let Err(error) = self.restore_checklist(checklist, true) {
            if error.is::<SpecPrChanged>() {
                return Err(error);
            }
            Self::warn_checklist(&error);
        }
        Ok(())
    }

    /// A Ticket's PR into its Spec branch: every Self-merge first reobserves
    /// `spec_pr`, and one changed under the Spec run is [`SpecPrChanged`].
    pub fn gate_self_merge_on(&mut self, spec_pr: SpecPr) {
        self.spec_pr = Some(spec_pr);
    }

    /// The Spec PR Ticket accounting captured, as a Ticket started now is
    /// given it to check before its Self-merge.
    pub fn captured_spec_pr(&self) -> Option<SpecPr> {
        let pr = self.identified.as_ref()?;
        (self.scope == CaptureScope::TicketAccounting).then(|| SpecPr {
            number: pr.number,
            base: self.base.clone(),
        })
    }

    /// The Spec PR this PR's Self-merge depends on, for a Base fix it starts
    /// into the same Spec branch.
    pub fn spec_pr(&self) -> Option<&SpecPr> {
        self.spec_pr.as_ref()
    }

    /// Before a Ticket starts, reobserve the captured Spec PR: one changed
    /// under the Spec run is [`SpecPrChanged`]. A failed read only warns;
    /// the landing's identity gate still decides.
    pub fn ensure_spec_pr_unchanged(&mut self) -> Result<()> {
        if self.identified.is_none() || self.scope != CaptureScope::TicketAccounting {
            return Ok(());
        }
        match self.accounting_snapshot(true) {
            Ok(_) => Ok(()),
            Err(error) if error.is::<SpecPrChanged>() => Err(error),
            Err(error) => {
                progress::step(format!("could not check the Spec PR: {error:#}"));
                Ok(())
            }
        }
    }

    /// A landing's identity gate is decisive; its body write is optional.
    /// Creation binds the returned URL before any numbered observation, so
    /// neither missing information nor a replacement can trigger discovery.
    pub fn land_spec(&mut self, checklist: &str) -> Result<String> {
        if self.identified.is_none() {
            progress::step(format!("opening the Spec PR into {} as a draft", self.base));
            let title = self.adapter.spec_title(&self.issue)?;
            let body = format!(
                "The work on Spec #{number}, gathered from its Tickets on {branch}.\n\n\
                 Closes #{number}\n\n{checklist}",
                number = self.issue.number,
                branch = self.branch,
                checklist = between_markers(checklist),
            );
            let url =
                self.adapter
                    .create_draft(&self.issue, &self.branch, &self.base, &title, &body)?;
            let url = url.trim().to_string();
            let number = self.number_from_url(&url)?;
            self.remember_body(number, &body);
            self.identified = Some(Identified { number, url });
            let snapshot = self.accounting_snapshot(true)?;
            if !snapshot.pr.is_draft {
                bail!("the Spec PR just opened is not a draft");
            }
        } else {
            let snapshot = self.accounting_snapshot(true)?;
            if let Err(error) = self.write_checklist(snapshot.pr.number, checklist, true) {
                Self::warn_checklist(&error);
            }
        }
        Ok(self
            .identified
            .as_ref()
            .expect("landing captured identity")
            .url
            .clone())
    }

    fn warn_checklist(error: &anyhow::Error) {
        progress::step(format!(
            "could not update the Spec PR's Tickets checklist: {error:#}"
        ));
    }

    fn accounting_snapshot(&mut self, completion: bool) -> Result<PrSnapshot> {
        let snapshot = self
            .observe(completion)?
            .context("the Spec PR is not found")?;
        if self.scope == CaptureScope::TicketAccounting
            && let Some(change) = SpecPrChange::of(&snapshot.pr, &self.base)
        {
            return Err(SpecPrChanged {
                url: snapshot.pr.url,
                change,
            }
            .into());
        }
        self.validate(&snapshot, false)?;
        Ok(snapshot)
    }

    /// A Ticket's Self-merge into its Spec branch, this PR's Base branch,
    /// needs the Spec PR still open from that branch into the Spec run's
    /// Base branch. Any failure to show that holds the merge.
    fn ensure_spec_pr_allows_merge(&mut self) -> Result<()> {
        let Some(spec_pr) = &self.spec_pr else {
            return Ok(());
        };
        let selector = spec_pr.number.to_string();
        let snapshot = self
            .adapter
            .observe(&self.issue, &selector, false, None)?
            .with_context(|| format!("the Spec PR #{selector} is not found"))?;
        self.check_ownership(&snapshot, &self.base, Some(spec_pr.number))?;
        let pr = &snapshot.pr;
        if let Some(change) = SpecPrChange::of(pr, &spec_pr.base) {
            return Err(SpecPrChanged {
                url: pr.url.clone(),
                change,
            }
            .into());
        }
        Ok(())
    }

    fn restore_checklist(&mut self, checklist: &str, completion: bool) -> Result<()> {
        let snapshot = self.accounting_snapshot(completion)?;
        self.write_checklist(snapshot.pr.number, checklist, completion)
    }

    fn write_checklist(&mut self, number: u64, checklist: &str, completion: bool) -> Result<()> {
        let body = self.adapter.body(&self.issue, number, completion)?;
        let updated = with_checklist(&body, checklist);
        if updated != body {
            progress::step("updating the Spec PR's Tickets checklist");
            self.adapter
                .set_body(&self.issue, number, &updated, completion)?;
        }
        Ok(())
    }

    /// Gate further Delivery work on this identity. Before the opening
    /// session has produced a PR, absence is allowed; a captured PR may not
    /// disappear. Drafts are allowed only before initial readiness.
    pub fn ensure_actionable(&mut self, ready: bool) -> Result<()> {
        self.actionable_head(ready, None).map(|_| ())
    }

    /// The head seen by the same actionability observation, for waits that
    /// must reset their cadence when another writer moves the PR. If a label
    /// is required, return the head only when that same observation has it.
    pub fn actionable_head(&mut self, ready: bool, label: Option<&str>) -> Result<Option<String>> {
        let captured = self.identified.is_some();
        match self.observe_with_label(false, label)? {
            Some(snapshot) => {
                self.validate(&snapshot, ready)?;
                Ok(snapshot.has_required_label.then_some(snapshot.head_commit))
            }
            None if !captured => Ok(None),
            None => bail!("no PR found"),
        }
    }

    /// Mergeability of the ready, watched head while it still has the label.
    pub fn sign_off_mergeability(&mut self, head: &str, label: &str) -> Result<Option<Mergeable>> {
        let snapshot = settled_hold_snapshot(head, || self.observe_ready(Some(label)).map(Some))?;
        Ok(snapshot
            .filter(|snapshot| snapshot.has_required_label)
            .map(|snapshot| snapshot.mergeable))
    }

    /// Failed run preservation must never resurrect a terminal PR's branch.
    /// Completion reads still finish after interruption. A failed observation
    /// leaves publication uncertain, so the caller retains local work.
    pub fn ensure_preservable(&mut self) -> Result<()> {
        if let Some(snapshot) = self.observe(true)?
            && !snapshot.pr.is_open()
        {
            bail!("PR {} is {}, not open", snapshot.pr.url, snapshot.pr.state);
        }
        Ok(())
    }

    /// Missing PRs are a no-op; the caller warns on errors, then readiness
    /// supplies the decisive gate. Body reads and edits always use the number.
    pub fn write_built_with(&mut self, choice: &Choice) -> Result<()> {
        let Some(snapshot) = self.observe(false)? else {
            return Ok(());
        };
        self.validate(&snapshot, false)?;
        let body = self.adapter.body(&self.issue, snapshot.pr.number, false)?;
        let choice = &crate::logs::implemented_on(choice);
        let owner = crate::logs::captured_owner().ok();
        let version = crate::harness::version::detected(
            choice.harness,
            owner.as_ref().and_then(|owner| owner.log_path()),
        );
        let line = choice.built_with(&version);
        let written = with_built_with(&body, &line);
        if written != body {
            progress::step(format!("writing \"{line}\" in the pull request's body"));
            self.adapter
                .set_body(&self.issue, snapshot.pr.number, &written, false)?;
        }
        Ok(())
    }

    /// Retain a deterministic review outcome even if the session refused
    /// before it could edit the body. Keep the agent's detailed evidence.
    pub fn record_security_review(&mut self, entry: &str) -> Result<()> {
        let snapshot = self.observe(false)?.context("no PR found")?;
        self.validate(&snapshot, true)?;
        let body = self.adapter.body(&self.issue, snapshot.pr.number, false)?;
        let section = "## Unaddressed findings";
        let start = "<!-- thirdshift:security-review -->";
        let end = "<!-- /thirdshift:security-review -->";
        let summary = format!("{start}\n### Security review outcome\n\n{entry}\n{end}\n");
        let previous = body
            .find(start)
            .and_then(|at| body[at..].find(end).map(|last| (at, at + last + end.len())));
        let updated = if let Some((first, last)) = previous {
            format!("{}{}{}", &body[..first], summary.trim_end(), &body[last..])
        } else if let Some(at) = body.find(section) {
            let after = at + section.len();
            let end = body[after..]
                .find("\n## ")
                .map_or(body.len(), |next| after + next);
            format!("{}\n\n{summary}\n{}", body[..end].trim_end(), &body[end..])
        } else {
            format!("{}\n\n{section}\n\n{summary}", body.trim_end())
        };
        if updated != body {
            self.adapter
                .set_body(&self.issue, snapshot.pr.number, &updated, false)?;
        }
        Ok(())
    }

    /// Observe afresh and validate the expected branches and open state
    /// before marking this number ready. Already-ready PRs need no request.
    pub fn mark_ready(&mut self, checklist: Option<&str>) -> Result<Identified> {
        // Annotation normally captured identity already. If it was absent or
        // unreadable, discover before restoring any checklist.
        if self.identified.is_none() {
            self.observe(false)?.context("no PR found")?;
        }
        let identified = self.info().expect("observation captured identity");
        if let Some(checklist) = checklist {
            self.restore_checklist(checklist, false)?;
        }
        progress::step("checking the PR");
        let snapshot = self.observe(false)?.context("no PR found")?;
        self.validate(&snapshot, false)?;
        if snapshot.pr.is_draft {
            self.adapter.ready(&self.issue, snapshot.pr.number)?;
        }
        Ok(identified)
    }

    /// Open a draft pull request from this Issue branch when the branch has
    /// none. An existing pull request, draft or ready, is left to
    /// [`PullRequest::mark_ready`].
    pub fn open_if_absent(&mut self, title: &str, body: &str) -> Result<()> {
        self.open_draft_if_absent(title, body, false)
    }

    /// A failed Base CI opening session still publishes its preserved work as
    /// a draft. Completion observations finish this after interruption too.
    pub(crate) fn open_failed_fix(&mut self, title: &str, body: &str) -> Result<()> {
        self.open_draft_if_absent(title, body, true)
    }

    fn open_draft_if_absent(&mut self, title: &str, body: &str, completion: bool) -> Result<()> {
        if self.observe(completion)?.is_some() {
            return Ok(());
        }
        progress::step(format!("opening a draft pull request into {}", self.base));
        let url = self
            .adapter
            .create_draft(&self.issue, &self.branch, &self.base, title, body)?;
        let url = url.trim().to_string();
        let number = self.number_from_url(&url)?;
        self.remember_body(number, body);
        self.identified = Some(Identified { number, url });
        let snapshot = self
            .observe(completion)?
            .context("the pull request just opened is not found")?;
        self.validate(&snapshot, false)?;
        Ok(())
    }

    /// Immutable information for Delivery's final accounting, including
    /// identity captured only by Failed run completion discovery.
    pub fn info(&self) -> Option<Identified> {
        self.identified.clone()
    }

    /// Read only the captured PR, after publication and any Repairs. Completion
    /// reads also work after interruption or a merge; metrics grant no authority.
    pub fn unaddressed_findings(&mut self) -> Option<UnaddressedFindings> {
        let pr = self.identified.as_ref()?;
        let mut counts = match self.adapter.body(&self.issue, pr.number, true) {
            Ok(body) => UnaddressedFindings::from_body(&body),
            Err(error) => {
                progress::step(format!(
                    "warning: could not read Unaddressed findings for Run metrics: {error:#}"
                ));
                return self
                    .security_review_count
                    .map(UnaddressedFindings::from_security_review);
            }
        };
        if let Some(count) = self.security_review_count {
            counts.include_security_review(count);
        }
        Some(counts)
    }

    /// The review's own count survives a failed body write or later publication.
    pub fn security_reviewed(&mut self, count: usize) {
        self.security_review_count = Some(count);
    }

    /// Every unknown-mergeability poll repeats all readiness checks on one
    /// coherent numbered observation. Waiting remains interruptible.
    pub fn ensure_ready_and_mergeable(&mut self) -> Result<()> {
        progress::step("checking the PR is open, ready and mergeable");
        self.mergeable_snapshot().map(drop)
    }

    fn mergeable_snapshot(&mut self) -> Result<PrSnapshot> {
        let (snapshot, _) = self.settled_ready_snapshot(Readiness::Delivery)?;
        let url = &snapshot.pr.url;
        match snapshot.mergeable {
            Mergeable::Yes => Ok(snapshot),
            Mergeable::No => bail!("PR {url} is not mergeable"),
            Mergeable::Unknown => {
                bail!("GitHub has not worked out whether PR {url} is mergeable")
            }
        }
    }

    /// Whether GitHub reports this open, ready PR mergeable, as
    /// [`Self::ensure_ready_and_mergeable`] polls it. Mergeability GitHub has
    /// not worked out within the grace period is not mergeable.
    pub fn is_mergeable(&mut self) -> Result<bool> {
        let (snapshot, _) = self.settled_ready_snapshot(Readiness::Delivery)?;
        Ok(snapshot.mergeable == Mergeable::Yes)
    }

    /// Review readiness for the exact `head` a Review run reviewed or pushed.
    /// Each poll reads Review eligibility, observes and validates this
    /// numbered PR, then reads eligibility again before deciding. Branch
    /// names stay fixed; the Base branch tip may advance. Unknown
    /// mergeability waits, interruptibly, until GitHub answers. This never
    /// marks ready, merges, pushes or comments, and a merged target is a
    /// failed check, never [`AlreadyMerged`].
    pub fn ensure_review_ready(&mut self, head: &str) -> Result<()> {
        self.review_ready(head, None).map(drop)
    }

    /// Review readiness with the hold label on the same numbered observation.
    /// A withdrawn label or a wait for mergeability sends Delivery back to CI watch.
    pub fn review_sign_off_is_ready(&mut self, head: &str, label: &str) -> Result<bool> {
        self.review_ready(head, Some(label))
    }

    fn review_ready(&mut self, head: &str, label: Option<&str>) -> Result<bool> {
        let (snapshot, waited_for_mergeability) =
            self.settled_ready_snapshot(Readiness::Review { head, label })?;
        if label.is_some() && !snapshot.has_required_label {
            return Ok(false);
        }
        match snapshot.mergeable {
            Mergeable::Yes => Ok(label.is_none() || !waited_for_mergeability),
            Mergeable::No => bail!(
                "pull request needs updating before merge; the author must resolve the conflict with {}",
                self.base
            ),
            // Review waits out Unknown; it never reaches this decision.
            Mergeable::Unknown => bail!(
                "GitHub has not worked out whether PR {} is mergeable",
                snapshot.pr.url
            ),
        }
    }

    /// An observation of this open, ready PR, polled while its mergeability
    /// is unknown: until the grace period ends for ordinary Delivery, and
    /// until GitHub answers or the wait is interrupted for Review.
    fn settled_ready_snapshot(&mut self, readiness: Readiness) -> Result<(PrSnapshot, bool)> {
        let deadline = std::time::Instant::now() + self.adapter.grace_period();
        let mut waiting_line = poll::WaitingLine::new();
        let mut backoff = poll::Backoff::new();
        let mut waited = false;
        loop {
            self.ensure_review_eligible(readiness)?;
            let snapshot = self.ready_snapshot(readiness)?;
            self.ensure_review_eligible(readiness)?;
            let before_deadline = std::time::Instant::now() < deadline;
            let wait = match readiness {
                Readiness::Delivery => before_deadline,
                Readiness::Review { label, .. } => label.is_none() || snapshot.has_required_label,
            };
            if snapshot.mergeable != Mergeable::Unknown || !wait {
                return Ok((snapshot, waited));
            }
            if !matches!(readiness, Readiness::Review { .. }) && waiting_line.should_report(()) {
                progress::step(format!(
                    "waiting for GitHub to calculate mergeability of PR {}",
                    snapshot.pr.url
                ));
            }
            let state = (snapshot.head_commit, snapshot.mergeable);
            self.adapter
                .pause(backoff.observe(state, std::time::Instant::now()))?;
            waited = true;
        }
    }

    fn observe_ready(&mut self, label: Option<&str>) -> Result<PrSnapshot> {
        let snapshot = self
            .observe_with_label(false, label)?
            .context("no PR found")?;
        self.validate(&snapshot, true)?;
        Ok(snapshot)
    }

    /// One numbered observation, validated as an open, ready PR of this
    /// owner. Review also requires the exact captured URL and `head`, and
    /// reports a merged target as a failed check.
    fn ready_snapshot(&mut self, readiness: Readiness) -> Result<PrSnapshot> {
        let Readiness::Review { head, label } = readiness else {
            return self.observe_ready(None);
        };
        let snapshot = self
            .adapter
            .observe(&self.issue, &self.selector(), false, label)?
            .context("captured pull request disappeared during Review run")?;
        let pr = &snapshot.pr;
        let refused = self.capture(&snapshot).is_err()
            // Checked before `validate`, which reports a merged target as
            // ordinary Delivery's `AlreadyMerged` completion.
            || !pr.is_open()
            || self.validate(&snapshot, true).is_err()
            || self.identified.as_ref().is_none_or(|captured| captured.url != pr.url)
            || snapshot.head_commit != head;
        // Review's diagnostic is this one line, whatever changed.
        if refused {
            bail!("pull request changed during Review run readiness");
        }
        Ok(snapshot)
    }

    /// For Review, a fresh read of the existing Review eligibility, with its
    /// Trusted account checks, at the captured branch names and exact `head`.
    fn ensure_review_eligible(&mut self, readiness: Readiness) -> Result<()> {
        let Readiness::Review { head, .. } = readiness else {
            return Ok(());
        };
        let target = self.review_target()?;
        let current = self.adapter.review_eligibility(&target)?;
        if current.branch != self.branch || current.base != self.base {
            bail!("pull request changed during Review run");
        }
        if current.head != head {
            bail!("pull request changed during Review run CI watch");
        }
        Ok(())
    }

    fn review_target(&self) -> Result<crate::review::PullRequestUrl> {
        let pr = self
            .identified
            .as_ref()
            .context("Review readiness needs a captured pull request")?;
        Ok(crate::review::PullRequestUrl {
            url: pr.url.clone(),
            issue: self.issue.clone(),
        })
    }

    /// A fresh gate and best-effort review decision read precede each numbered
    /// request. A blocking review is a terminal policy refusal. GitHub guards
    /// its head; a retarget between the gate and server merge remains a remote
    /// race because the request has no expected-base precondition.
    #[cfg(test)]
    fn merge(
        &mut self,
        watched: &str,
        base_current: impl FnMut() -> Result<bool>,
    ) -> Result<MergeAttempt> {
        self.merge_with_check(watched, base_current, None)
    }

    pub fn merge_with_check(
        &mut self,
        watched: &str,
        mut base_current: impl FnMut() -> Result<bool>,
        check: Option<(&crate::self_merge_check::Check, &crate::git::Git)>,
    ) -> Result<MergeAttempt> {
        self.ensure_ready_and_mergeable()?;
        let number = self
            .identified
            .as_ref()
            .expect("gate captured identity")
            .number;
        let label_gated = self.merge_label.is_some();
        if !label_gated {
            self.check_merge_policy(number)?;
        }
        let issue = self.issue.clone();
        // The request's transport retries after quota waits. Use another
        // handle so the gate can re-observe the captured PR before a retry.
        let mut transport = self.adapter.clone();
        let mut first_attempt = true;
        let mut first_failure = None;
        loop {
            let mut stopped = None;
            let error = match transport.merge(&issue, number, watched, &mut || {
                let mut gate = || -> Result<bool> {
                    self.check_merge_label()?;
                    // Label reads can wait or retry. Reobserve the PR and Base
                    // after them before sending the guarded merge request.
                    if label_gated || !std::mem::take(&mut first_attempt) {
                        self.ensure_ready_and_mergeable()?;
                        self.check_merge_policy(number)?;
                    }
                    let current = base_current()?;
                    if current {
                        // That reobservation is its own wait. A removal or an
                        // untrusted edit during it still cancels the request.
                        self.check_merge_label()?;
                    }
                    if current && let Some((check, git)) = check {
                        let snapshot = self.mergeable_snapshot()?;
                        if snapshot.head_commit != watched {
                            stopped = Some(MergeAttempt::Refused(anyhow::anyhow!(
                                "the PR head changed before the Self-merge check"
                            )));
                            return Ok(false);
                        }
                        let Some(Some(start_body)) = self.start_bodies.get(&number) else {
                            stopped =
                                Some(MergeAttempt::Held("PR body at start is unavailable".into()));
                            return Ok(false);
                        };
                        if let Some(reason) = check.run(
                            git,
                            &issue.repo_slug(),
                            &self.base,
                            &snapshot.pr,
                            start_body,
                        )? {
                            stopped = Some(MergeAttempt::Held(reason));
                            return Ok(false);
                        }
                        self.check_merge_label()?;
                        self.check_merge_policy(number)?;
                        if !base_current()? {
                            return Ok(false);
                        }
                        self.check_merge_label()?;
                        let rechecked = self.mergeable_snapshot()?;
                        if rechecked.head_commit != watched {
                            stopped = Some(MergeAttempt::Refused(anyhow::anyhow!(
                                "the PR head changed during the Self-merge check"
                            )));
                            return Ok(false);
                        }
                        if rechecked.pr.body != snapshot.pr.body {
                            stopped = Some(MergeAttempt::Held(
                                "PR body changed during the Self-merge check".into(),
                            ));
                            return Ok(false);
                        }
                    }
                    Ok(current)
                };
                gate().context(SelfMergeGate)
            }) {
                Ok(true) => return Ok(self.confirm_self_merge()),
                Ok(false) => return Ok(stopped.unwrap_or(MergeAttempt::BaseMoved)),
                Err(error) if error.is::<SelfMergeGate>() => return Err(error),
                Err(error) => error,
            };
            // Completion never clears or changes the recorded interruption. Only
            // this PR, merged at the watched head and expected branches, counts.
            // Count the Connection wait from the first lost answer, before
            // the read that settles it, which can wait itself.
            let lost = crate::github::connection_failure(&error);
            let first_failure = *first_failure.get_or_insert_with(std::time::Instant::now);
            let observed = self.observe(true);
            if let Ok(Some(snapshot)) = &observed
                && snapshot.pr.state == PrState::Merged
                && snapshot.pr.base == self.base
                && snapshot.head_commit == watched
            {
                return Ok(self.confirm_self_merge());
            }
            // A request the connection lost the answer to, on a pull request
            // the read shows still open at the watched head, did not take
            // effect: send it again, after its gate, within the Connection wait.
            if let Some(lost) = lost
                && let Ok(Some(snapshot)) = &observed
                && snapshot.pr.is_open()
                && snapshot.head_commit == watched
                && crate::connection::wait(
                    first_failure,
                    &format!("gh pr merge: {}", lost.cause),
                    crate::process::Interruption::Ordinary,
                )?
            {
                first_attempt = false;
                continue;
            }
            return Ok(MergeAttempt::Refused(error));
        }
    }

    fn confirm_self_merge(&mut self) -> MergeAttempt {
        if let Some(label) = &self.merge_label {
            self.merged_by_label = true;
            crate::progress::step(crate::merge_label::requested_by(&label.actor));
        }
        MergeAttempt::Merged
    }

    fn check_merge_policy(&mut self, number: u64) -> Result<()> {
        self.ensure_spec_pr_allows_merge()?;
        if let Some(reason) = &self.merge_hold {
            return Err(crate::failed_run::MergeHold {
                reason: reason.clone(),
            }
            .into());
        }
        if self.require_unstacked_base && self.adapter.base_is_open_pr(&self.issue, &self.base)? {
            return Err(crate::failed_run::MergeHold {
                reason: format!(
                    "base {} is another open pull request; the PR stays ready for review",
                    self.base
                ),
            }
            .into());
        }
        if self.adapter.review_blocks_merge(&self.issue, number) {
            return Err(PolicyRefusal::ReviewRequired {
                pr_url: self
                    .identified
                    .as_ref()
                    .expect("gate captured identity")
                    .url
                    .clone(),
            }
            .into());
        }
        Ok(())
    }

    /// After Worktree preservation, finish on the captured identity. Before
    /// any capture, make one completion discovery. A wrong target may be
    /// drafted for salvage; it never authorizes readiness or Self-merge.
    pub fn finish_failed_run(&mut self, keep_ready: bool) -> Result<Option<String>> {
        let Some(snapshot) = self.observe(true)? else {
            return Ok(None);
        };
        if !snapshot.pr.is_open() {
            return Ok(None);
        }
        if !snapshot.pr.is_draft && !keep_ready {
            self.adapter.draft(&self.issue, snapshot.pr.number, true)?;
        }
        Ok(Some(
            self.identified
                .as_ref()
                .expect("observation captured identity")
                .url
                .clone(),
        ))
    }

    /// The captured number, or this Issue branch before capture.
    fn selector(&self) -> String {
        self.identified
            .as_ref()
            .map(|pr| pr.number.to_string())
            .unwrap_or_else(|| self.branch.clone())
    }

    fn observe(&mut self, completion: bool) -> Result<Option<PrSnapshot>> {
        self.observe_with_label(completion, None)
    }

    fn observe_with_label(
        &mut self,
        completion: bool,
        label: Option<&str>,
    ) -> Result<Option<PrSnapshot>> {
        let selector = self.selector();
        let snapshot = self
            .adapter
            .observe(&self.issue, &selector, completion, label)?;
        if let Some(snapshot) = &snapshot {
            self.capture(snapshot)?;
        }
        Ok(snapshot)
    }

    fn capture(&mut self, snapshot: &PrSnapshot) -> Result<()> {
        let number = self.identified.as_ref().map(|pr| pr.number);
        self.check_ownership(snapshot, &self.branch, number)?;
        self.remember_observed_body(&snapshot.pr);
        if self.identified.is_none() {
            self.identified = Some(Identified {
                number: snapshot.pr.number,
                url: snapshot.pr.url.clone(),
            });
        }
        Ok(())
    }

    /// Whether `snapshot` is this repository's own PR from `head`, numbered
    /// `number` when that is known.
    fn check_ownership(
        &self,
        snapshot: &PrSnapshot,
        head: &str,
        number: Option<u64>,
    ) -> Result<()> {
        if snapshot.from_fork {
            bail!("PR {} is from a fork", snapshot.pr.url);
        }
        if snapshot.pr.head != head {
            bail!("PR head is {}, not {head}", snapshot.pr.head);
        }
        if let Some(number) = number
            && snapshot.pr.number != number
        {
            bail!(
                "PR identity changed from #{number} to #{}",
                snapshot.pr.number
            );
        }
        if self.number_from_url(&snapshot.pr.url)? != snapshot.pr.number {
            bail!(
                "PR URL does not match observed number #{}",
                snapshot.pr.number
            );
        }
        Ok(())
    }

    fn number_from_url(&self, url: &str) -> Result<u64> {
        let parts = url
            .strip_prefix("https://github.com/")
            .map(|path| path.trim_end_matches('/').split('/').collect::<Vec<_>>());
        if let Some(parts) = parts
            && let [owner, repo, "pull", number] = parts.as_slice()
            && owner.eq_ignore_ascii_case(&self.issue.owner)
            && repo.eq_ignore_ascii_case(&self.issue.repo)
            && number.bytes().all(|byte| byte.is_ascii_digit())
            && let Ok(number) = number.parse::<u64>()
            && number > 0
        {
            return Ok(number);
        }
        bail!(
            "PR URL {url:?} does not identify a PR in {}",
            self.issue.repo_slug()
        )
    }

    fn validate(&self, snapshot: &PrSnapshot, ready: bool) -> Result<()> {
        let pr = &snapshot.pr;
        if pr.state == PrState::Merged && pr.base == self.base {
            return Err(AlreadyMerged {
                pr: self
                    .identified
                    .as_ref()
                    .expect("observation captured identity")
                    .clone(),
                head: snapshot.head_commit.clone(),
            }
            .into());
        }
        if !pr.is_open() {
            bail!("PR {} is {}, not open", pr.url, pr.state);
        }
        if pr.base != self.base {
            bail!("PR targets {}, not {}", pr.base, self.base);
        }
        if ready && pr.is_draft {
            bail!("PR {} is a draft", pr.url);
        }
        Ok(())
    }
}

/// The existing GitHub transport and a scripted test adapter vary here.
/// Selection and transition policy stay in PullRequest.
pub(crate) trait Adapter: Clone {
    fn observe(
        &mut self,
        issue: &IssueUrl,
        selector: &str,
        completion: bool,
        label: Option<&str>,
    ) -> Result<Option<PrSnapshot>>;
    fn opening_body(&mut self, issue: &IssueUrl, number: u64) -> Result<Option<String>>;
    fn body(&mut self, issue: &IssueUrl, number: u64, completion: bool) -> Result<String>;
    fn set_body(
        &mut self,
        issue: &IssueUrl,
        number: u64,
        body: &str,
        completion: bool,
    ) -> Result<()>;
    fn ready(&mut self, issue: &IssueUrl, number: u64) -> Result<()>;
    fn draft(&mut self, issue: &IssueUrl, number: u64, completion: bool) -> Result<()>;
    fn spec_title(&mut self, issue: &IssueUrl) -> Result<String>;
    fn create_draft(
        &mut self,
        issue: &IssueUrl,
        branch: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<String>;
    fn review_blocks_merge(&mut self, issue: &IssueUrl, number: u64) -> bool;
    fn check_merge_label(
        &self,
        issue: &IssueUrl,
        label: &crate::merge_label::MergeLabel,
    ) -> Result<()>;
    fn base_is_open_pr(&mut self, issue: &IssueUrl, base: &str) -> Result<bool>;
    fn merge(
        &mut self,
        issue: &IssueUrl,
        number: u64,
        head: &str,
        base_current: &mut dyn FnMut() -> Result<bool>,
    ) -> Result<bool>;
    /// The existing Review eligibility read, with its Trusted account and
    /// repository checks.
    fn review_eligibility(
        &mut self,
        pr: &crate::review::PullRequestUrl,
    ) -> Result<ReviewPullRequest>;
    fn pause(&mut self, delay: std::time::Duration) -> Result<()> {
        poll::sleep(delay)
    }
    fn grace_period(&self) -> std::time::Duration {
        poll::grace_period()
    }
}

impl Adapter for GitHub {
    fn observe(
        &mut self,
        issue: &IssueUrl,
        selector: &str,
        completion: bool,
        label: Option<&str>,
    ) -> Result<Option<PrSnapshot>> {
        if completion {
            self.completion()
                .pr_snapshot_requiring_label(issue, selector, label)
        } else {
            self.pr_snapshot_requiring_label(issue, selector, label)
        }
    }
    fn opening_body(&mut self, issue: &IssueUrl, number: u64) -> Result<Option<String>> {
        self.pr_opening_body(issue, number)
    }
    fn body(&mut self, issue: &IssueUrl, number: u64, completion: bool) -> Result<String> {
        if completion {
            self.completion().pr_body(issue, number)
        } else {
            self.pr_body(issue, number)
        }
    }
    fn set_body(
        &mut self,
        issue: &IssueUrl,
        number: u64,
        body: &str,
        completion: bool,
    ) -> Result<()> {
        if completion {
            self.completion().set_pr_body(issue, number, body)
        } else {
            self.set_pr_body(issue, number, body)
        }
    }
    fn ready(&mut self, issue: &IssueUrl, number: u64) -> Result<()> {
        self.mark_ready(issue, &number.to_string())
    }
    fn draft(&mut self, issue: &IssueUrl, number: u64, completion: bool) -> Result<()> {
        if completion {
            self.completion()
                .convert_to_draft(issue, &number.to_string())
        } else {
            self.convert_to_draft(issue, &number.to_string())
        }
    }
    fn spec_title(&mut self, issue: &IssueUrl) -> Result<String> {
        self.completion().issue_title(issue)
    }
    fn create_draft(
        &mut self,
        issue: &IssueUrl,
        branch: &str,
        base: &str,
        title: &str,
        body: &str,
    ) -> Result<String> {
        self.completion()
            .create_draft_pr(issue, branch, base, title, body)
    }
    fn review_blocks_merge(&mut self, issue: &IssueUrl, number: u64) -> bool {
        GitHub::review_blocks_merge(self, issue, number)
    }
    fn check_merge_label(
        &self,
        issue: &IssueUrl,
        label: &crate::merge_label::MergeLabel,
    ) -> Result<()> {
        label.check(self, issue)
    }
    fn base_is_open_pr(&mut self, issue: &IssueUrl, base: &str) -> Result<bool> {
        self.review_base_is_open_pr(issue, base)
    }
    fn merge(
        &mut self,
        issue: &IssueUrl,
        number: u64,
        head: &str,
        base_current: &mut dyn FnMut() -> Result<bool>,
    ) -> Result<bool> {
        self.merge_if_base_current(issue, number, head, base_current)
    }
    fn review_eligibility(
        &mut self,
        pr: &crate::review::PullRequestUrl,
    ) -> Result<ReviewPullRequest> {
        self.review_pull_request(pr)
    }
}

const CHECKLIST_START: &str = "<!-- thirdshift:tickets -->";
const CHECKLIST_END: &str = "<!-- /thirdshift:tickets -->";

/// `checklist` wrapped in the Tickets checklist markers.
fn between_markers(checklist: &str) -> String {
    format!("{CHECKLIST_START}\n{checklist}{CHECKLIST_END}\n")
}

/// `body` with its Tickets checklist, the text from its first start marker
/// to the next end marker, replaced by `checklist` between the markers, or
/// with that appended if it has no such pair of markers.
fn with_checklist(body: &str, checklist: &str) -> String {
    let checklist = between_markers(checklist);
    if let Some(start) = body.find(CHECKLIST_START)
        && let Some(end) = body[start..].find(CHECKLIST_END)
    {
        let end = start + end + CHECKLIST_END.len();
        let end = if body[end..].starts_with('\n') {
            end + 1
        } else {
            end
        };
        return format!("{}{checklist}{}", &body[..start], &body[end..]);
    }
    if body.is_empty() {
        return checklist;
    }
    format!("{}\n\n{checklist}", body.trim_end())
}

/// Preserve unrelated text and replace only thirdshift's annotation line.
fn with_built_with(body: &str, line: &str) -> String {
    let line = format!("{line} {BUILT_WITH_MARKER}");
    if body.contains(BUILT_WITH_MARKER) {
        return body
            .split_inclusive('\n')
            .map(|old| {
                if old.trim_end().ends_with(BUILT_WITH_MARKER) {
                    let end = &old[old.trim_end_matches(['\r', '\n']).len()..];
                    format!("{line}{end}")
                } else {
                    old.to_string()
                }
            })
            .collect();
    }
    if body.trim().is_empty() {
        return format!("{line}\n");
    }
    format!("{}\n\n{line}\n", body.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::PullRequest as Record;
    use std::{cell::RefCell, collections::VecDeque, rc::Rc, time::Duration};

    const URL: &str = "https://github.com/acme/widgets/pull/12";
    type Answer = std::result::Result<Option<PrSnapshot>, &'static str>;

    fn snapshot() -> PrSnapshot {
        PrSnapshot {
            pr: Record {
                number: 12,
                url: URL.to_string(),
                state: PrState::Open,
                head: "issue-7".to_string(),
                base: "main".to_string(),
                is_draft: false,
                body: Some(String::new()),
            },
            mergeable: Mergeable::Yes,
            head_commit: "watched".to_string(),
            from_fork: false,
            has_required_label: true,
        }
    }

    /// Scripted GitHub observations and affected PRs. Outcomes are inspected
    /// at the external transport, never through the owner's private identity.
    struct World {
        observations: VecDeque<Answer>,
        completion: VecDeque<Answer>,
        selected: Vec<(String, bool)>,
        ready: Vec<u64>,
        draft: Vec<u64>,
        merges: Vec<(u64, String)>,
        edits: Vec<(u64, String)>,
        body: String,
        refused: bool,
        merge_signal: Option<i32>,
        body_error: bool,
        write_error: bool,
        draft_error: bool,
        title: std::result::Result<String, &'static str>,
        creation: std::result::Result<String, &'static str>,
        created: Vec<(String, String, String, String)>,
        effects: Vec<(String, bool)>,
        retarget_after_edit: bool,
        grace: Duration,
        /// Review eligibility reads, answered like `observations`.
        eligibility: VecDeque<Eligibility>,
        /// Review eligibility reads, numbered observations and pauses, in order.
        reads: Vec<&'static str>,
        /// The pause after this many pauses is interrupted.
        interrupt_pause: Option<usize>,
    }
    impl Default for World {
        fn default() -> Self {
            Self {
                observations: VecDeque::from([Ok(Some(snapshot()))]),
                completion: VecDeque::from([Ok(Some(snapshot()))]),
                selected: Vec::new(),
                ready: Vec::new(),
                draft: Vec::new(),
                merges: Vec::new(),
                edits: Vec::new(),
                body: "Closes #7\n".to_string(),
                refused: false,
                merge_signal: None,
                body_error: false,
                write_error: false,
                draft_error: false,
                title: Ok("Widgets".to_string()),
                creation: Ok(URL.to_string()),
                created: Vec::new(),
                effects: Vec::new(),
                retarget_after_edit: false,
                grace: Duration::ZERO,
                eligibility: VecDeque::from([Ok(eligible())]),
                reads: Vec::new(),
                interrupt_pause: None,
            }
        }
    }

    #[derive(Clone)]
    struct Scripted(Rc<RefCell<World>>);
    impl Adapter for Scripted {
        fn observe(
            &mut self,
            issue: &IssueUrl,
            selector: &str,
            completion: bool,
            _label: Option<&str>,
        ) -> Result<Option<PrSnapshot>> {
            if !completion {
                crate::process::Interruption::Ordinary.check()?;
            }
            assert_eq!(issue.repo_slug(), "acme/widgets");
            let mut world = self.0.borrow_mut();
            world.selected.push((selector.to_string(), completion));
            world.reads.push("observe");
            let answers = if completion {
                &mut world.completion
            } else {
                &mut world.observations
            };
            let answer = if answers.len() > 1 {
                answers.pop_front().unwrap()
            } else {
                answers.front().expect("no snapshot scripted").clone()
            };
            answer.map_err(anyhow::Error::msg)
        }
        fn opening_body(&mut self, _: &IssueUrl, _: u64) -> Result<Option<String>> {
            Ok(None)
        }
        fn body(&mut self, _: &IssueUrl, number: u64, completion: bool) -> Result<String> {
            if !completion {
                crate::process::Interruption::Ordinary.check()?;
            }
            let mut world = self.0.borrow_mut();
            world.effects.push((format!("body {number}"), completion));
            if world.body_error {
                bail!("body unavailable");
            }
            Ok(world.body.clone())
        }
        fn set_body(
            &mut self,
            _: &IssueUrl,
            number: u64,
            body: &str,
            completion: bool,
        ) -> Result<()> {
            if !completion {
                crate::process::Interruption::Ordinary.check()?;
            }
            let mut world = self.0.borrow_mut();
            world.effects.push((format!("edit {number}"), completion));
            if world.write_error {
                bail!("write failed");
            }
            if world.retarget_after_edit {
                let mut retargeted = snapshot();
                retargeted.pr.base = "develop".to_string();
                world.observations = VecDeque::from([Ok(Some(retargeted))]);
            }
            world.edits.push((number, body.to_string()));
            world.body = body.to_string();
            Ok(())
        }
        fn ready(&mut self, _: &IssueUrl, number: u64) -> Result<()> {
            self.0.borrow_mut().ready.push(number);
            Ok(())
        }
        fn draft(&mut self, _: &IssueUrl, number: u64, completion: bool) -> Result<()> {
            if !completion {
                crate::process::Interruption::Ordinary.check()?;
            }
            let mut world = self.0.borrow_mut();
            world.effects.push((format!("draft {number}"), completion));
            if world.draft_error {
                bail!("draft failed");
            }
            world.draft.push(number);
            Ok(())
        }
        fn spec_title(&mut self, _: &IssueUrl) -> Result<String> {
            let mut world = self.0.borrow_mut();
            world.effects.push(("title".to_string(), true));
            world.title.clone().map_err(anyhow::Error::msg)
        }
        fn create_draft(
            &mut self,
            _: &IssueUrl,
            branch: &str,
            base: &str,
            title: &str,
            body: &str,
        ) -> Result<String> {
            let mut world = self.0.borrow_mut();
            world.effects.push(("create".to_string(), true));
            world.created.push((
                branch.to_string(),
                base.to_string(),
                title.to_string(),
                body.to_string(),
            ));
            world.creation.clone().map_err(anyhow::Error::msg)
        }
        fn review_blocks_merge(&mut self, _: &IssueUrl, _: u64) -> bool {
            false
        }
        fn check_merge_label(
            &self,
            _: &IssueUrl,
            _: &crate::merge_label::MergeLabel,
        ) -> Result<()> {
            Ok(())
        }
        fn base_is_open_pr(&mut self, _: &IssueUrl, _: &str) -> Result<bool> {
            Ok(false)
        }
        fn merge(
            &mut self,
            _: &IssueUrl,
            number: u64,
            head: &str,
            base_current: &mut dyn FnMut() -> Result<bool>,
        ) -> Result<bool> {
            if !base_current()? {
                return Ok(false);
            }
            let mut world = self.0.borrow_mut();
            world.merges.push((number, head.to_string()));
            if let Some(signal) = world.merge_signal {
                signal_hook::low_level::raise(signal).unwrap();
                bail!("interrupted");
            }
            if world.refused {
                bail!("merge request failed");
            }
            Ok(true)
        }
        fn review_eligibility(
            &mut self,
            pr: &crate::review::PullRequestUrl,
        ) -> Result<ReviewPullRequest> {
            crate::process::Interruption::Ordinary.check()?;
            assert_eq!((pr.url.as_str(), pr.issue.number), (URL, 12));
            let mut world = self.0.borrow_mut();
            world.reads.push("eligibility");
            let answer = if world.eligibility.len() > 1 {
                world.eligibility.pop_front().unwrap()
            } else {
                world
                    .eligibility
                    .front()
                    .expect("no eligibility scripted")
                    .clone()
            };
            answer.map_err(anyhow::Error::msg)
        }
        fn pause(&mut self, _: Duration) -> Result<()> {
            let mut world = self.0.borrow_mut();
            world.reads.push("pause");
            let pauses = world.reads.iter().filter(|read| **read == "pause").count();
            if world.interrupt_pause.is_some_and(|after| pauses > after) {
                bail!("interrupted");
            }
            Ok(())
        }
        fn grace_period(&self) -> Duration {
            self.0.borrow().grace
        }
    }

    fn owner(world: World) -> (PullRequest<Scripted>, Rc<RefCell<World>>) {
        let world = Rc::new(RefCell::new(world));
        let issue = IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap();
        (
            PullRequest::new(&issue, "issue-7", "main", Scripted(world.clone())),
            world,
        )
    }

    fn numbered(number: u64) -> PrSnapshot {
        let mut observed = snapshot();
        observed.pr.number = number;
        observed.pr.url = format!("https://github.com/acme/widgets/pull/{number}");
        observed
    }

    type Eligibility = std::result::Result<ReviewPullRequest, &'static str>;

    /// The Review eligibility read of the PR [`snapshot`] observes.
    fn eligible() -> ReviewPullRequest {
        ReviewPullRequest {
            title: "Widgets".to_string(),
            body: String::new(),
            head: "watched".to_string(),
            branch: "issue-7".to_string(),
            base: "main".to_string(),
            base_head: "base".to_string(),
        }
    }

    /// A Review run's owner of the captured PR, as Review constructs it.
    fn review_owner(world: World) -> (PullRequest<Scripted>, Rc<RefCell<World>>) {
        let world = Rc::new(RefCell::new(world));
        let pr = crate::review::PullRequestUrl::parse(URL).unwrap();
        (
            PullRequest::on_pull_request(&pr, "issue-7", "main", Scripted(world.clone())),
            world,
        )
    }

    fn unknown() -> PrSnapshot {
        let mut unknown = snapshot();
        unknown.mergeable = Mergeable::Unknown;
        unknown
    }

    /// Readiness is read-only: no transition, body edit or merge request.
    fn assert_read_only(world: &World) {
        assert!(world.ready.is_empty() && world.draft.is_empty());
        assert!(world.merges.is_empty() && world.edits.is_empty());
        assert!(world.effects.is_empty() && world.created.is_empty());
    }

    #[derive(Clone, Copy, Debug)]
    enum ObservationChange {
        WrongBase,
        WrongHead,
        Fork,
        WrongRepository,
        Replacement,
        Closed,
        Merged,
        Missing,
        Unreadable,
        Ready,
        Draft,
    }

    impl ObservationChange {
        fn answer(self, mut observed: PrSnapshot) -> Answer {
            match self {
                Self::WrongBase => observed.pr.base = "develop".to_string(),
                Self::WrongHead => observed.pr.head = "other".to_string(),
                Self::Fork => observed.from_fork = true,
                Self::WrongRepository => {
                    observed.pr.url = "https://github.com/other/widgets/pull/12".to_string()
                }
                Self::Replacement => {
                    observed.pr.number = 13;
                    observed.pr.url = "https://github.com/acme/widgets/pull/13".to_string();
                }
                Self::Closed => observed.pr.state = PrState::Closed,
                Self::Merged => observed.pr.state = PrState::Merged,
                Self::Missing => return Ok(None),
                Self::Unreadable => return Err("read failed"),
                Self::Ready => observed.pr.is_draft = false,
                Self::Draft => observed.pr.is_draft = true,
            }
            Ok(Some(observed))
        }
    }

    #[test]
    fn resume_drafts_the_observed_number_even_when_branch_discovery_would_find_a_replacement() {
        let (mut pr, world) = owner(World {
            observations: VecDeque::from([
                Ok(Some(snapshot())),
                Ok(Some(snapshot())),
                Ok(Some(numbered(13))),
            ]),
            ..World::default()
        });
        pr.resume_spec().unwrap();
        assert_eq!(world.borrow().draft, [12]);
        assert_eq!(
            world.borrow().selected,
            [("issue-7".to_string(), false), ("12".to_string(), false)]
        );
        assert_eq!(world.borrow().effects, [("draft 12".to_string(), false)]);
    }

    #[test]
    fn resume_revalidates_before_drafting_and_never_follows_a_replacement() {
        for change in [
            ObservationChange::WrongBase,
            ObservationChange::WrongHead,
            ObservationChange::Fork,
            ObservationChange::WrongRepository,
            ObservationChange::Replacement,
            ObservationChange::Closed,
            ObservationChange::Missing,
            ObservationChange::Unreadable,
        ] {
            let next = change.answer(snapshot());
            let (mut pr, world) = owner(World {
                observations: VecDeque::from([Ok(Some(snapshot())), next]),
                ..World::default()
            });
            assert!(pr.resume_spec().is_err(), "{change:?}");
            assert!(world.borrow().draft.is_empty(), "{change:?}");
            assert_eq!(
                world.borrow().selected.last(),
                Some(&("12".to_string(), false))
            );
        }
    }

    #[test]
    fn resume_rejects_initial_wrong_branches_forks_and_repository_before_any_transition() {
        for change in [
            ObservationChange::WrongBase,
            ObservationChange::WrongHead,
            ObservationChange::Fork,
            ObservationChange::WrongRepository,
        ] {
            let (mut pr, world) = owner(World {
                observations: VecDeque::from([change.answer(snapshot())]),
                ..World::default()
            });
            assert!(pr.resume_spec().is_err(), "{change:?}");
            assert!(world.borrow().draft.is_empty());
            assert!(world.borrow().edits.is_empty());
        }
    }

    #[test]
    fn absent_or_closed_resume_has_no_active_pr_and_first_landing_uses_the_creation_number() {
        let mut closed = snapshot();
        closed.pr.state = PrState::Closed;
        for resumed in [None, Some(closed)] {
            let mut created = numbered(13);
            created.pr.is_draft = true;
            let (mut pr, world) = owner(World {
                observations: VecDeque::from([Ok(resumed)]),
                completion: VecDeque::from([Ok(Some(created))]),
                creation: Ok("  https://github.com/ACME/Widgets/pull/13\n".to_string()),
                ..World::default()
            });
            pr.resume_spec().unwrap();
            pr.show_checklist("- [ ] #8 running\n").unwrap();
            assert_eq!(pr.info(), None);
            assert_eq!(
                pr.land_spec("- [x] #8 landed\n").unwrap(),
                "https://github.com/ACME/Widgets/pull/13"
            );
            assert_eq!(
                world.borrow().selected,
                [("issue-7".to_string(), false), ("13".to_string(), true)]
            );
            assert_eq!(world.borrow().created, [(
                "issue-7".to_string(), "main".to_string(), "Widgets".to_string(),
                "The work on Spec #7, gathered from its Tickets on issue-7.\n\nCloses #7\n\n<!-- thirdshift:tickets -->\n- [x] #8 landed\n<!-- /thirdshift:tickets -->\n".to_string(),
            )]);
            assert!(world.borrow().draft.is_empty());
            assert!(world.borrow().ready.is_empty());
            assert!(world.borrow().merges.is_empty());
        }
    }

    #[test]
    fn unreadable_title_creation_or_invalid_creation_url_fails_without_discovery() {
        for problem in [
            "title",
            "creation",
            "",
            "garbage",
            "https://github.com/acme/other/pull/12",
            "https://github.com/acme/widgets/pull/0",
            "https://github.com/acme/widgets/pull/+12",
            "https://github.com/acme/widgets/issues/12",
            "https://github.com/acme/widgets/pull/12?x=1",
        ] {
            let (mut pr, world) = owner(World {
                observations: VecDeque::from([Ok(None)]),
                title: if problem == "title" {
                    Err("title unreadable")
                } else {
                    Ok("Widgets".to_string())
                },
                creation: if problem == "creation" {
                    Err("creation unreadable")
                } else {
                    Ok(problem.to_string())
                },
                ..World::default()
            });
            pr.resume_spec().unwrap();
            assert!(pr.land_spec("landed\n").is_err(), "{problem}");
            assert_eq!(world.borrow().selected, [("issue-7".to_string(), false)]);
            assert!(world.borrow().edits.is_empty());
        }
    }

    #[test]
    fn creation_requires_an_open_draft_with_the_returned_number_and_expected_ownership() {
        for change in [
            ObservationChange::Missing,
            ObservationChange::Unreadable,
            ObservationChange::Replacement,
            ObservationChange::WrongBase,
            ObservationChange::WrongHead,
            ObservationChange::Fork,
            ObservationChange::WrongRepository,
            ObservationChange::Closed,
            ObservationChange::Ready,
        ] {
            let mut created = snapshot();
            created.pr.is_draft = true;
            let observation = change.answer(created);
            let (mut pr, world) = owner(World {
                observations: VecDeque::from([Ok(None)]),
                completion: VecDeque::from([observation]),
                ..World::default()
            });
            pr.resume_spec().unwrap();
            assert!(pr.land_spec("landed\n").is_err(), "{change:?}");
            assert_eq!(
                world.borrow().selected.last(),
                Some(&("12".to_string(), true))
            );
            assert!(world.borrow().edits.is_empty());
        }
    }

    #[test]
    fn accounting_never_edits_or_lands_an_invalid_numbered_observation() {
        for change in [
            ObservationChange::WrongBase,
            ObservationChange::WrongHead,
            ObservationChange::Fork,
            ObservationChange::WrongRepository,
            ObservationChange::Replacement,
            ObservationChange::Closed,
            ObservationChange::Merged,
            ObservationChange::Missing,
            ObservationChange::Unreadable,
        ] {
            let observation = change.answer(snapshot());
            let (mut pr, world) = owner(World {
                completion: VecDeque::from([observation]),
                ..World::default()
            });
            pr.resume_spec().unwrap();
            let shown = pr.show_checklist("new\n");
            let changed = matches!(
                change,
                ObservationChange::WrongBase
                    | ObservationChange::Closed
                    | ObservationChange::Merged
            );
            assert_eq!(
                shown.is_err_and(|error| error.is::<SpecPrChanged>()),
                changed,
                "{change:?}"
            );
            assert!(pr.land_spec("new\n").is_err(), "{change:?}");
            assert_eq!(world.borrow().body, "Closes #7\n");
            assert!(world.borrow().edits.is_empty());
            assert!(world.borrow().created.is_empty());
            assert!(
                world.borrow().selected[1..]
                    .iter()
                    .all(|(selector, _)| selector == "12")
            );
        }
    }

    #[test]
    fn a_spec_pr_changed_under_accounting_fails_the_checklist_and_the_ticket_start_check() {
        for (change, said) in [
            (ObservationChange::Closed, "closed"),
            (ObservationChange::Merged, "merged"),
            (
                ObservationChange::WrongBase,
                "retargeted from main to develop",
            ),
        ] {
            let (mut pr, world) = owner(World {
                completion: VecDeque::from([change.answer(snapshot()), change.answer(snapshot())]),
                ..World::default()
            });
            pr.resume_spec().unwrap();
            let expected = format!("the Spec PR {URL} was {said} under this Spec run");
            let started = pr.ensure_spec_pr_unchanged().unwrap_err();
            assert!(started.is::<SpecPrChanged>(), "{change:?}");
            assert_eq!(format!("{started:#}"), expected);
            let shown = pr.show_checklist("new\n").unwrap_err();
            assert_eq!(format!("{shown:#}"), expected);
            assert!(world.borrow().edits.is_empty());
        }
    }

    #[test]
    fn the_ticket_start_check_skips_before_capture_and_lets_a_failed_read_through() {
        let (mut pr, world) = owner(World {
            observations: VecDeque::from([Ok(None)]),
            completion: VecDeque::from([Err("read failed")]),
            ..World::default()
        });
        pr.resume_spec().unwrap();
        pr.ensure_spec_pr_unchanged().unwrap();
        assert_eq!(world.borrow().selected, [("issue-7".to_string(), false)]);

        let (mut pr, _) = owner(World {
            completion: VecDeque::from([Err("read failed")]),
            ..World::default()
        });
        pr.resume_spec().unwrap();
        pr.ensure_spec_pr_unchanged().unwrap();
    }

    #[test]
    fn checklist_preserves_surrounding_text_is_idempotent_and_never_marks_ready_or_merges() {
        let (mut pr, world) = owner(World {
            body:
                "Summary\n\n<!-- thirdshift:tickets -->\nold\n<!-- /thirdshift:tickets -->\nTail\n"
                    .to_string(),
            ..World::default()
        });
        pr.resume_spec().unwrap();
        pr.show_checklist("- [x] #8 done\n").unwrap();
        pr.show_checklist("- [x] #8 done\n").unwrap();
        assert_eq!(pr.land_spec("- [x] #8 done\n").unwrap(), URL);
        assert_eq!(
            world.borrow().body,
            "Summary\n\n<!-- thirdshift:tickets -->\n- [x] #8 done\n<!-- /thirdshift:tickets -->\nTail\n"
        );
        assert_eq!(world.borrow().edits.len(), 1);
        assert_eq!(world.borrow().edits[0].0, 12);
        assert!(world.borrow().ready.is_empty());
        assert!(world.borrow().merges.is_empty());
    }

    #[test]
    fn checklist_read_and_write_failures_warn_during_accounting_but_fail_before_readiness() {
        for read in [false, true] {
            let (mut pr, world) = owner(World {
                body_error: read,
                write_error: !read,
                ..World::default()
            });
            pr.resume_spec().unwrap();
            pr.show_checklist("new\n").unwrap();
            assert_eq!(pr.land_spec("new\n").unwrap(), URL);
            pr.begin_delivery();
            assert!(pr.mark_ready(Some("new\n")).is_err());
            assert!(world.borrow().ready.is_empty());
            assert_eq!(world.borrow().body, "Closes #7\n");
        }
    }

    #[test]
    fn delivery_capture_replaces_accounting_once_and_final_checklists_use_that_same_owner() {
        for opening_failed in [false, true] {
            let (mut pr, world) = owner(World::default());
            pr.resume_spec().unwrap();
            pr.begin_delivery();
            assert_eq!(pr.info(), None);
            let mut replacement = numbered(13);
            replacement.pr.is_draft = true;
            world.borrow_mut().observations = VecDeque::from([Ok(Some(replacement.clone()))]);
            world.borrow_mut().completion = VecDeque::from([Ok(Some(replacement))]);
            if opening_failed {
                assert_eq!(
                    pr.finish_failed_run(false).unwrap().as_deref(),
                    Some("https://github.com/acme/widgets/pull/13")
                );
            } else {
                assert_eq!(pr.mark_ready(Some("done\n")).unwrap().number, 13);
            }
            pr.begin_delivery(); // A later call cannot reset a Delivery capture.
            pr.show_checklist("final\n").unwrap();
            assert_eq!(world.borrow().edits.last().unwrap().0, 13);
            assert_eq!(
                world.borrow().selected.last(),
                Some(&("13".to_string(), true))
            );
            assert_eq!(pr.info().unwrap().number, 13);
        }
    }

    #[test]
    fn checklist_appends_to_unmarked_empty_or_incomplete_bodies_without_removing_text() {
        for (body, expected) in [
            (
                "",
                "<!-- thirdshift:tickets -->\nnew\n<!-- /thirdshift:tickets -->\n",
            ),
            (
                "Closes #7\n",
                "Closes #7\n\n<!-- thirdshift:tickets -->\nnew\n<!-- /thirdshift:tickets -->\n",
            ),
            (
                "Intro\n<!-- thirdshift:tickets -->\nold\n",
                "Intro\n<!-- thirdshift:tickets -->\nold\n\n<!-- thirdshift:tickets -->\nnew\n<!-- /thirdshift:tickets -->\n",
            ),
        ] {
            let (mut pr, world) = owner(World {
                body: body.to_string(),
                ..World::default()
            });
            pr.resume_spec().unwrap();
            pr.show_checklist("new\n").unwrap();
            assert_eq!(world.borrow().body, expected);
        }
    }

    #[test]
    fn accounting_finishes_after_interruption_without_enabling_ordinary_delivery() {
        crate::test_support::with_recorded_signal(
            "pull_request::tests::accounting_finishes_after_interruption_without_enabling_ordinary_delivery",
            |signal| {
                let mut created = snapshot();
                created.pr.is_draft = true;
                let (mut first_landing, first_world) = owner(World {
                    observations: VecDeque::from([Ok(None)]),
                    completion: VecDeque::from([Ok(Some(created))]),
                    ..World::default()
                });
                let (mut existing, existing_world) = owner(World::default());
                first_landing.resume_spec().unwrap();
                existing.resume_spec().unwrap();
                existing_world.borrow_mut().effects.clear();
                signal_hook::low_level::raise(signal).unwrap();
                for (pr, world) in [
                    (&mut first_landing, first_world),
                    (&mut existing, existing_world),
                ] {
                    assert_eq!(pr.land_spec("done\n").unwrap(), URL);
                    pr.show_checklist("final\n").unwrap();
                    assert!(
                        world
                            .borrow()
                            .effects
                            .iter()
                            .all(|(_, completion)| *completion)
                    );
                    assert!(world.borrow().body.contains("final\n"));
                    pr.begin_delivery();
                    assert_eq!(
                        pr.mark_ready(Some("final\n")).unwrap_err().to_string(),
                        "interrupted"
                    );
                    assert!(crate::interrupt::requested());
                    assert!(world.borrow().ready.is_empty());
                }
                let (mut cancelled_resume, _) = owner(World::default());
                assert_eq!(
                    cancelled_resume.resume_spec().unwrap_err().to_string(),
                    "interrupted"
                );
            },
        );
    }

    #[test]
    fn draft_failure_on_resume_is_terminal() {
        let (mut pr, world) = owner(World {
            draft_error: true,
            ..World::default()
        });
        assert_eq!(pr.resume_spec().unwrap_err().to_string(), "draft failed");
        assert!(world.borrow().draft.is_empty());
    }

    #[test]
    fn annotation_preserves_text_is_idempotent_and_replaces_the_previous_choice() {
        let (mut pr, world) = owner(World::default());
        let choice = Choice {
            model: Some("opus".to_string()),
            effort: Some("high".to_string()),
            ..Choice::default()
        };
        pr.write_built_with(&Choice::default()).unwrap();
        pr.write_built_with(&Choice::default()).unwrap();
        pr.write_built_with(&choice).unwrap();
        let expected =
            "Closes #7\n\nBuilt with claude unknown · opus · high <!-- thirdshift:built-with -->\n";
        assert_eq!(world.borrow().body, expected);
        assert_eq!(world.borrow().edits.len(), 2);
        assert!(world.borrow().edits.iter().all(|(number, _)| *number == 12));
    }

    #[test]
    fn annotation_replaces_its_line_in_place_preserving_unrelated_text_and_line_endings() {
        let body = "Summary\r\nBuilt with old <!-- thirdshift:built-with -->\r\n\r\nCloses #7\r\n";
        let (mut pr, world) = owner(World {
            body: body.to_string(),
            ..World::default()
        });
        pr.write_built_with(&Choice::default()).unwrap();
        assert_eq!(
            world.borrow().body,
            "Summary\r\nBuilt with claude unknown · default model · default effort <!-- thirdshift:built-with -->\r\n\r\nCloses #7\r\n"
        );
    }

    #[test]
    fn missing_or_failed_initial_observations_allow_discovery_at_readiness() {
        for first in [Ok(None), Err("transport failed")] {
            let (mut pr, world) = owner(World {
                observations: VecDeque::from([first, Ok(Some(snapshot()))]),
                ..World::default()
            });
            let _ = pr.write_built_with(&Choice::default());
            assert_eq!(pr.mark_ready(None).unwrap().url, URL);
            assert_eq!(
                world.borrow().selected[..2],
                [
                    ("issue-7".to_string(), false),
                    ("issue-7".to_string(), false)
                ]
            );
            assert!(
                world.borrow().selected[2..]
                    .iter()
                    .all(|(selector, _)| selector == "12")
            );
        }
    }

    #[test]
    fn a_body_read_failure_still_binds_identity_for_readiness_and_failure_finishing() {
        let (mut pr, world) = owner(World {
            body_error: true,
            ..World::default()
        });
        assert!(pr.write_built_with(&Choice::default()).is_err());
        pr.mark_ready(None).unwrap();
        assert_eq!(pr.finish_failed_run(false).unwrap().as_deref(), Some(URL));
        assert_eq!(world.borrow().draft, [12]);
        assert_eq!(
            world.borrow().selected[1..],
            [("12".to_string(), false), ("12".to_string(), true)]
        );
    }

    #[test]
    fn initial_wrong_target_binds_identity_but_never_marks_ready_and_can_be_drafted() {
        let mut wrong = snapshot();
        wrong.pr.base = "develop".to_string();
        let (mut pr, world) = owner(World {
            observations: VecDeque::from([Ok(Some(wrong.clone()))]),
            completion: VecDeque::from([Ok(Some(wrong))]),
            ..World::default()
        });
        assert_eq!(
            pr.mark_ready(None).unwrap_err().to_string(),
            "PR targets develop, not main"
        );
        assert_eq!(pr.finish_failed_run(false).unwrap().as_deref(), Some(URL));
        assert!(world.borrow().ready.is_empty());
        assert_eq!(world.borrow().draft, [12]);
        assert_eq!(
            world.borrow().selected.last(),
            Some(&("12".to_string(), true))
        );
    }

    #[test]
    fn discovery_rejects_fork_and_unexpected_issue_branch() {
        for fork in [false, true] {
            let mut wrong = snapshot();
            if fork {
                wrong.from_fork = true;
            } else {
                wrong.pr.head = "other".to_string();
            }
            let (mut pr, world) = owner(World {
                observations: VecDeque::from([Ok(Some(wrong))]),
                ..World::default()
            });
            assert!(pr.mark_ready(None).is_err());
            assert!(world.borrow().ready.is_empty());
        }
    }

    #[test]
    fn readiness_marks_only_a_draft_and_returns_immutable_identity() {
        for draft in [false, true] {
            let mut observed = snapshot();
            observed.pr.is_draft = draft;
            let (mut pr, world) = owner(World {
                observations: VecDeque::from([Ok(Some(observed))]),
                ..World::default()
            });
            assert_eq!(
                pr.mark_ready(None).unwrap(),
                Identified {
                    number: 12,
                    url: URL.to_string()
                }
            );
            assert_eq!(
                world.borrow().ready,
                if draft { vec![12] } else { Vec::new() }
            );
        }
    }

    #[test]
    fn checklist_restoration_rechecks_readiness_after_the_body_edit() {
        let (mut pr, world) = owner(World {
            retarget_after_edit: true,
            ..World::default()
        });
        pr.write_built_with(&Choice::default()).unwrap();
        // Retarget on the checklist write, rather than the annotation write.
        world.borrow_mut().observations = VecDeque::from([Ok(Some(snapshot()))]);
        let error = pr.mark_ready(Some("- [x] #8 done\n")).unwrap_err();
        assert_eq!(error.to_string(), "PR targets develop, not main");
        assert!(world.borrow().ready.is_empty());
    }

    #[test]
    fn every_unknown_mergeability_snapshot_revalidates_target_state_and_ownership() {
        // First UNKNOWN is followed immediately by the changed snapshot;
        // no pause is needed to script a change during polling.
        for change in [
            ObservationChange::WrongBase,
            ObservationChange::Closed,
            ObservationChange::Draft,
            ObservationChange::WrongHead,
            ObservationChange::Fork,
            ObservationChange::Replacement,
        ] {
            let mut unknown = snapshot();
            unknown.mergeable = Mergeable::Unknown;
            let changed = change.answer(unknown.clone());
            let (mut pr, world) = owner(World {
                observations: VecDeque::from([
                    Ok(Some(snapshot())),
                    Ok(Some(snapshot())),
                    Ok(Some(unknown)),
                    changed,
                ]),
                grace: Duration::from_secs(60),
                ..World::default()
            });
            pr.mark_ready(None).unwrap();
            assert!(pr.ensure_ready_and_mergeable().is_err(), "{change:?}");
            assert!(
                world.borrow().selected[1..]
                    .iter()
                    .all(|(selector, _)| selector == "12")
            );
        }
    }

    #[test]
    fn missing_closed_draft_conflicting_and_unknown_prs_fail_final_readiness() {
        let mut closed = snapshot();
        closed.pr.state = PrState::Closed;
        let mut draft = snapshot();
        draft.pr.is_draft = true;
        let mut conflicting = snapshot();
        conflicting.mergeable = Mergeable::No;
        let mut unknown = snapshot();
        unknown.mergeable = Mergeable::Unknown;
        for (answer, message) in [
            (Ok(None), "no PR found"),
            (Ok(Some(closed)), "is closed, not open"),
            (Ok(Some(draft)), "is a draft"),
            (Ok(Some(conflicting)), "is not mergeable"),
            (Ok(Some(unknown)), "has not worked out"),
        ] {
            let (mut pr, _) = owner(World {
                observations: VecDeque::from([Ok(Some(snapshot())), Ok(Some(snapshot())), answer]),
                ..World::default()
            });
            pr.mark_ready(None).unwrap();
            assert!(
                pr.ensure_ready_and_mergeable()
                    .unwrap_err()
                    .to_string()
                    .contains(message)
            );
        }
    }

    #[test]
    fn only_a_pr_github_reports_mergeable_is_mergeable_and_only_an_unready_one_fails() {
        let mut conflicting = snapshot();
        conflicting.mergeable = Mergeable::No;
        let mut unknown = snapshot();
        unknown.mergeable = Mergeable::Unknown;
        let mut draft = snapshot();
        draft.pr.is_draft = true;
        for (answer, mergeable) in [
            (snapshot(), Some(true)),
            (conflicting, Some(false)),
            (unknown, Some(false)),
            (draft, None),
        ] {
            let (mut pr, _) = owner(World {
                observations: VecDeque::from([
                    Ok(Some(snapshot())),
                    Ok(Some(snapshot())),
                    Ok(Some(answer)),
                ]),
                ..World::default()
            });
            pr.mark_ready(None).unwrap();
            assert_eq!(pr.is_mergeable().ok(), mergeable);
        }
    }

    #[test]
    fn disappearance_or_transport_failure_after_capture_never_rediscovers_by_branch() {
        for missing in [Ok(None), Err("gone")] {
            let (mut pr, world) = owner(World {
                observations: VecDeque::from([
                    Ok(Some(snapshot())),
                    Ok(Some(snapshot())),
                    missing.clone(),
                ]),
                completion: VecDeque::from([missing]),
                ..World::default()
            });
            pr.mark_ready(None).unwrap();
            assert!(pr.ensure_ready_and_mergeable().is_err());
            let _ = pr.finish_failed_run(false);
            assert_eq!(
                world.borrow().selected[2..],
                [("12".to_string(), false), ("12".to_string(), true)]
            );
            assert!(world.borrow().draft.is_empty());
        }
    }

    #[test]
    fn closed_original_or_unexpected_replacement_cannot_be_reported_or_modified() {
        for replaced in [false, true] {
            let mut original = snapshot();
            if replaced {
                original.pr.number = 13;
            } else {
                original.pr.state = PrState::Closed;
            }
            let (mut pr, world) = owner(World {
                completion: VecDeque::from([Ok(Some(original))]),
                ..World::default()
            });
            pr.mark_ready(None).unwrap();
            assert!(pr.finish_failed_run(false).ok().flatten().is_none());
            assert!(world.borrow().draft.is_empty());
        }
    }

    #[test]
    fn a_fresh_invalid_or_unreadable_merge_gate_issues_no_request() {
        let mut wrong = snapshot();
        wrong.pr.base = "develop".to_string();
        for gate in [Ok(Some(wrong)), Err("unreadable")] {
            let (mut pr, world) = owner(World {
                observations: VecDeque::from([Ok(Some(snapshot())), Ok(Some(snapshot())), gate]),
                ..World::default()
            });
            pr.mark_ready(None).unwrap();
            assert!(pr.merge("watched", || Ok(true)).is_err());
            assert!(world.borrow().merges.is_empty());
        }
    }

    #[test]
    fn a_tickets_self_merge_waits_on_its_spec_pr_still_open_into_the_spec_runs_base() {
        let spec_pr = || {
            let mut spec_pr = snapshot();
            spec_pr.pr.number = 20;
            spec_pr.pr.url = "https://github.com/acme/widgets/pull/20".to_string();
            spec_pr.pr.head = "main".to_string();
            spec_pr.pr.base = "release".to_string();
            spec_pr
        };
        let changed = |change: fn(&mut PrSnapshot)| {
            let mut spec_pr = spec_pr();
            change(&mut spec_pr);
            Ok(Some(spec_pr))
        };
        for (answer, said) in [
            (Ok(Some(spec_pr())), None),
            (
                changed(|spec_pr| spec_pr.pr.state = PrState::Closed),
                Some(
                    "the Spec PR https://github.com/acme/widgets/pull/20 was closed under this Spec run",
                ),
            ),
            (
                changed(|spec_pr| spec_pr.pr.state = PrState::Merged),
                Some(
                    "the Spec PR https://github.com/acme/widgets/pull/20 was merged under this Spec run",
                ),
            ),
            (
                changed(|spec_pr| spec_pr.pr.base = "develop".to_string()),
                Some(
                    "the Spec PR https://github.com/acme/widgets/pull/20 was retargeted from release to develop under this Spec run",
                ),
            ),
            (
                changed(|spec_pr| spec_pr.pr.head = "other".to_string()),
                Some("PR head is other, not main"),
            ),
            (Ok(None), Some("the Spec PR #20 is not found")),
            (Err("unreadable"), Some("unreadable")),
        ] {
            let (mut pr, world) = owner(World {
                observations: VecDeque::from([
                    Ok(Some(snapshot())),
                    Ok(Some(snapshot())),
                    Ok(Some(snapshot())),
                    answer,
                ]),
                ..World::default()
            });
            pr.gate_self_merge_on(SpecPr {
                number: 20,
                base: "release".to_string(),
            });
            pr.mark_ready(None).unwrap();
            let attempt = pr.merge("watched", || Ok(true));
            assert_eq!(world.borrow().selected.last().unwrap().0, "20");
            match said {
                None => {
                    assert!(matches!(attempt.unwrap(), MergeAttempt::Merged));
                    assert_eq!(world.borrow().merges, [(12, "watched".to_string())]);
                }
                Some(said) => {
                    let Err(error) = attempt else {
                        panic!("merged despite: {said}");
                    };
                    assert_eq!(format!("{error:#}"), said);
                    assert!(world.borrow().merges.is_empty(), "{said}");
                }
            }
        }
    }

    #[test]
    fn successful_guarded_merge_requires_no_completion_observation() {
        let (mut pr, world) = owner(World {
            completion: VecDeque::from([Err("completion unavailable")]),
            ..World::default()
        });
        pr.mark_ready(None).unwrap();
        assert!(matches!(
            pr.merge("watched", || Ok(true)).unwrap(),
            MergeAttempt::Merged
        ));
        assert_eq!(world.borrow().merges, [(12, "watched".to_string())]);
        assert!(
            world
                .borrow()
                .selected
                .iter()
                .all(|(_, completion)| !completion)
        );
    }

    #[test]
    fn failed_requests_are_confirmed_only_for_the_same_pr_head_and_expected_branches() {
        for change in [
            "none",
            "number",
            "head",
            "base",
            "branch",
            "fork",
            "open",
            "closed",
            "missing",
            "unreadable",
        ] {
            let mut merged = snapshot();
            merged.pr.state = PrState::Merged;
            match change {
                "number" => merged.pr.number = 13,
                "head" => merged.head_commit = "foreign".to_string(),
                "base" => merged.pr.base = "develop".to_string(),
                "branch" => merged.pr.head = "other".to_string(),
                "fork" => merged.from_fork = true,
                "open" => merged.pr.state = PrState::Open,
                "closed" => merged.pr.state = PrState::Closed,
                _ => (),
            }
            let completion = match change {
                "missing" => Ok(None),
                "unreadable" => Err("unreadable"),
                _ => Ok(Some(merged)),
            };
            let (mut pr, world) = owner(World {
                refused: true,
                completion: VecDeque::from([completion]),
                ..World::default()
            });
            pr.mark_ready(None).unwrap();
            let attempt = pr.merge("watched", || Ok(true)).unwrap();
            assert_eq!(
                matches!(attempt, MergeAttempt::Merged),
                change == "none",
                "{change}"
            );
            if let MergeAttempt::Refused(error) = attempt {
                assert_eq!(error.to_string(), "merge request failed");
            }
            assert_eq!(
                world.borrow().selected.last(),
                Some(&("12".to_string(), true))
            );
        }
    }

    #[test]
    fn failed_run_can_discover_before_capture_and_policy_refusal_keeps_ready() {
        for keep_ready in [false, true] {
            let (mut pr, world) = owner(World::default());
            assert_eq!(
                pr.finish_failed_run(keep_ready).unwrap().as_deref(),
                Some(URL)
            );
            assert_eq!(world.borrow().selected, [("issue-7".to_string(), true)]);
            assert_eq!(
                world.borrow().draft,
                if keep_ready { Vec::new() } else { vec![12] }
            );
        }
        let mut draft = snapshot();
        draft.pr.is_draft = true;
        let (mut pr, world) = owner(World {
            completion: VecDeque::from([Ok(Some(draft))]),
            ..World::default()
        });
        assert_eq!(pr.finish_failed_run(false).unwrap().as_deref(), Some(URL));
        assert!(world.borrow().draft.is_empty());
    }
    fn interrupted_merge(name: &str, confirmed: bool) {
        crate::test_support::with_recorded_signal(name, |signal| {
            let mut completion = snapshot();
            if confirmed {
                completion.pr.state = PrState::Merged;
            }
            let (mut pr, world) = owner(World {
                merge_signal: Some(signal),
                completion: VecDeque::from([Ok(Some(completion))]),
                ..World::default()
            });
            pr.mark_ready(None).unwrap();
            let attempt = pr.merge("watched", || Ok(true)).unwrap();
            assert_eq!(matches!(attempt, MergeAttempt::Merged), confirmed);
            if let MergeAttempt::Refused(error) = attempt {
                assert_eq!(error.to_string(), "interrupted");
            }
            assert!(crate::interrupt::requested());
            assert_eq!(
                pr.ensure_ready_and_mergeable().unwrap_err().to_string(),
                "interrupted"
            );
            assert!(world.borrow().selected.contains(&("12".to_string(), true)));
        });
    }

    #[test]
    fn an_interrupted_request_can_be_confirmed_without_clearing_interruption() {
        interrupted_merge(
            "pull_request::tests::an_interrupted_request_can_be_confirmed_without_clearing_interruption",
            true,
        );
    }

    #[test]
    fn an_unconfirmed_interrupted_request_keeps_its_failure_and_interruption() {
        interrupted_merge(
            "pull_request::tests::an_unconfirmed_interrupted_request_keeps_its_failure_and_interruption",
            false,
        );
    }

    #[test]
    fn review_readiness_reads_eligibility_around_one_validated_numbered_observation() {
        let (mut pr, world) = review_owner(World::default());
        pr.ensure_review_ready("watched").unwrap();
        let world = world.borrow();
        assert_eq!(world.reads, ["eligibility", "observe", "eligibility"]);
        assert_eq!(world.selected, [("12".to_string(), false)]);
        assert_read_only(&world);
    }

    #[test]
    fn review_readiness_requires_the_exact_head_and_url_that_ordinary_readiness_does_not() {
        let mut moved = snapshot();
        moved.head_commit = "later".to_string();
        let mut spelled = snapshot();
        spelled.pr.url = format!("{URL}/");
        for observed in [moved, spelled] {
            let (mut ordinary, _) = owner(World {
                observations: VecDeque::from([Ok(Some(observed.clone()))]),
                ..World::default()
            });
            ordinary.ensure_ready_and_mergeable().unwrap();
            let (mut review, world) = review_owner(World {
                observations: VecDeque::from([Ok(Some(observed))]),
                ..World::default()
            });
            let error = review.ensure_review_ready("watched").unwrap_err();
            assert_eq!(
                error.to_string(),
                "pull request changed during Review run readiness"
            );
            // Validation failure stops before the final eligibility read.
            assert_eq!(world.borrow().reads, ["eligibility", "observe"]);
        }
    }

    #[test]
    fn review_eligibility_changes_before_the_numbered_observation_stop_without_observing() {
        let mut moved = eligible();
        moved.head = "later".to_string();
        let mut renamed = eligible();
        renamed.branch = "renamed".to_string();
        let mut retargeted = eligible();
        retargeted.base = "develop".to_string();
        for (answer, message) in [
            (Ok(moved), "pull request changed during Review run CI watch"),
            (Ok(renamed), "pull request changed during Review run"),
            (Ok(retargeted), "pull request changed during Review run"),
            (
                Err("author is not a Trusted account"),
                "author is not a Trusted account",
            ),
            (Err("pull request is merged"), "pull request is merged"),
        ] {
            let (mut pr, world) = review_owner(World {
                eligibility: VecDeque::from([answer]),
                ..World::default()
            });
            let error = pr.ensure_review_ready("watched").unwrap_err();
            assert_eq!(error.to_string(), message);
            assert_eq!(world.borrow().reads, ["eligibility"]);
            assert_read_only(&world.borrow());
        }
    }

    #[test]
    fn review_eligibility_changes_after_a_valid_numbered_observation_refuse_readiness() {
        let mut moved = eligible();
        moved.head = "later".to_string();
        let mut retargeted = eligible();
        retargeted.base = "develop".to_string();
        for after in [
            Ok(moved),
            Ok(retargeted),
            Err("author is not a Trusted account"),
        ] {
            let (mut pr, world) = review_owner(World {
                eligibility: VecDeque::from([Ok(eligible()), after]),
                ..World::default()
            });
            assert!(pr.ensure_review_ready("watched").is_err());
            assert_eq!(
                world.borrow().reads,
                ["eligibility", "observe", "eligibility"]
            );
        }
    }

    #[test]
    fn every_unknown_review_poll_refuses_each_common_snapshot_change() {
        for change in [
            ObservationChange::WrongBase,
            ObservationChange::WrongHead,
            ObservationChange::Fork,
            ObservationChange::WrongRepository,
            ObservationChange::Replacement,
            ObservationChange::Closed,
            ObservationChange::Merged,
            ObservationChange::Missing,
            ObservationChange::Unreadable,
            ObservationChange::Draft,
        ] {
            let (mut pr, world) = review_owner(World {
                observations: VecDeque::from([Ok(Some(unknown())), change.answer(unknown())]),
                ..World::default()
            });
            let error = pr.ensure_review_ready("watched").unwrap_err();
            let refusal = match change {
                ObservationChange::Missing => "captured pull request disappeared during Review run",
                ObservationChange::Unreadable => "read failed",
                ObservationChange::WrongBase
                | ObservationChange::WrongHead
                | ObservationChange::Fork
                | ObservationChange::WrongRepository
                | ObservationChange::Replacement
                | ObservationChange::Closed
                | ObservationChange::Merged
                | ObservationChange::Ready
                | ObservationChange::Draft => "pull request changed during Review run readiness",
            };
            assert_eq!(format!("{error:#}"), refusal, "{change:?}");
            // A merged target fails Review; it is never merged completion.
            assert!(!error.is::<AlreadyMerged>(), "{change:?}");
            assert!(
                error.chain().all(|cause| !cause.is::<AlreadyMerged>()),
                "{change:?}"
            );
            let world = world.borrow();
            assert_eq!(
                world.reads,
                [
                    "eligibility",
                    "observe",
                    "eligibility",
                    "pause",
                    "eligibility",
                    "observe"
                ],
                "{change:?}"
            );
            assert!(world.selected.iter().all(|(selector, _)| selector == "12"));
            assert_read_only(&world);
        }
    }

    #[test]
    fn review_readiness_allows_the_base_branch_tip_to_advance() {
        let mut advanced = eligible();
        advanced.base_head = "newer-base".to_string();
        let (mut pr, _) = review_owner(World {
            eligibility: VecDeque::from([Ok(eligible()), Ok(advanced)]),
            ..World::default()
        });
        pr.ensure_review_ready("watched").unwrap();
    }

    #[test]
    fn review_waits_through_unknown_mergeability_that_ordinary_readiness_does_not() {
        let observations = || {
            VecDeque::from([
                Ok(Some(unknown())),
                Ok(Some(unknown())),
                Ok(Some(unknown())),
                Ok(Some(snapshot())),
            ])
        };
        let (mut ordinary, _) = owner(World {
            observations: observations(),
            ..World::default()
        });
        let error = ordinary.ensure_ready_and_mergeable().unwrap_err();
        assert!(error.to_string().contains("has not worked out"), "{error}");
        let (mut review, world) = review_owner(World {
            observations: observations(),
            ..World::default()
        });
        review.ensure_review_ready("watched").unwrap();
        let world = world.borrow();
        assert_eq!(
            world.reads.iter().filter(|read| **read == "pause").count(),
            3
        );
        assert_eq!(
            world
                .reads
                .iter()
                .filter(|read| **read == "eligibility")
                .count(),
            8
        );
        assert_read_only(&world);
    }

    #[test]
    fn an_interrupted_review_wait_stops_without_another_read() {
        let (mut pr, world) = review_owner(World {
            observations: VecDeque::from([Ok(Some(unknown()))]),
            interrupt_pause: Some(1),
            ..World::default()
        });
        let error = pr.ensure_review_ready("watched").unwrap_err();
        assert_eq!(error.to_string(), "interrupted");
        let reads = world.borrow().reads.clone();
        assert_eq!(reads.last(), Some(&"pause"));
        assert_eq!(reads.iter().filter(|read| **read == "pause").count(), 2);
    }

    #[test]
    fn a_conflict_asks_the_review_author_to_update_the_branch() {
        let mut conflicting = snapshot();
        conflicting.mergeable = Mergeable::No;
        let (mut pr, world) = review_owner(World {
            observations: VecDeque::from([Ok(Some(conflicting))]),
            ..World::default()
        });
        let error = pr.ensure_review_ready("watched").unwrap_err();
        assert_eq!(
            error.to_string(),
            "pull request needs updating before merge; the author must resolve the conflict with main"
        );
        assert_eq!(
            world.borrow().reads,
            ["eligibility", "observe", "eligibility"]
        );
        assert_read_only(&world.borrow());
    }

    #[test]
    fn review_readiness_refusal_keeps_its_single_line_diagnostic() {
        let mut moved = snapshot();
        moved.head_commit = "later".to_string();
        let (mut pr, _) = review_owner(World {
            observations: VecDeque::from([Ok(Some(moved))]),
            ..World::default()
        });
        let error = pr.ensure_review_ready("watched").unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "pull request changed during Review run readiness"
        );
    }

    #[test]
    fn a_head_commit_moved_during_unknown_review_polling_refuses_readiness() {
        let mut moved = unknown();
        moved.head_commit = "later".to_string();
        let (mut pr, world) = review_owner(World {
            observations: VecDeque::from([Ok(Some(unknown())), Ok(Some(moved))]),
            ..World::default()
        });
        let error = pr.ensure_review_ready("watched").unwrap_err();
        assert_eq!(
            error.to_string(),
            "pull request changed during Review run readiness"
        );
        assert_eq!(
            world.borrow().reads,
            [
                "eligibility",
                "observe",
                "eligibility",
                "pause",
                "eligibility",
                "observe"
            ]
        );
    }
}
