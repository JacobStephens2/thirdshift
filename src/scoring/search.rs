//! Candidate search: a depth-first search over the configured owners and
//! half-open merge-date ranges. It decides and applies each page transition,
//! so weekly Scoring and first-run calibration resume through one interface.
//! A [`PageReader`] only reads the page it is asked for.
use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use super::{PullRequest, PullRequestKey};

/// GitHub's search returns at most this many results for one query.
const RESULT_CAP: usize = 1000;

/// Which fields a page read returns for each row.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ReadKind {
    /// Repository, number and merge time only.
    Identities,
    /// The identity with the PR URL and body for Built-with attribution.
    Attribution,
}

/// One page of an owner's merged pull requests in `[start, end)`.
#[derive(Debug)]
pub(crate) struct PageRequest<'a> {
    pub owner: &'a str,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub after: Option<&'a str>,
    pub read: ReadKind,
}

pub(crate) struct SearchPage {
    pub issue_count: usize,
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
    /// Each row keeps its own decode error, so an obsolete or oversized page
    /// is discarded on its metadata without failing on a bad row.
    pub rows: Vec<Result<Row>>,
}

pub(crate) struct Row {
    pub repository: String,
    pub number: u64,
    pub merged_at: DateTime<Utc>,
    /// Present for [`ReadKind::Attribution`].
    pub attribution: Option<Attribution>,
}

pub(crate) struct Attribution {
    pub url: String,
    pub body: String,
}

/// Reads one requested page, waiting on Scoring's Quota as needed.
pub(crate) trait PageReader {
    fn read_page(&self, request: &PageRequest) -> Result<SearchPage>;
}

/// The search state. Callers persist it as an opaque value; its serialized
/// shape is the calibration checkpoint's, so saved searches keep resuming.
#[derive(Serialize, Deserialize)]
pub(crate) struct CandidateSearch {
    pending: Vec<Partition>,
    candidates: Vec<PullRequest>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct SeenCandidate {
    key: PullRequestKey,
    merged_at: DateTime<Utc>,
}

impl Row {
    fn seen(&self) -> SeenCandidate {
        SeenCandidate {
            key: PullRequestKey::new(&self.repository, self.number),
            merged_at: self.merged_at,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Partition {
    owner: String,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    after: Option<String>,
    // Absent in a checkpoint saved before counts were kept, which forces
    // reconciliation at the saved cursor.
    #[serde(default)]
    issue_count: Option<usize>,
    #[serde(rename = "screened")]
    seen: BTreeSet<SeenCandidate>,
    // Previously fetched in an earlier pass or an ancestor range.
    overlap: BTreeSet<SeenCandidate>,
}

impl Partition {
    fn new(owner: &str, start: DateTime<Utc>, end: DateTime<Utc>) -> Self {
        Self {
            owner: owner.into(),
            start,
            end,
            after: None,
            issue_count: None,
            seen: BTreeSet::new(),
            overlap: BTreeSet::new(),
        }
    }

    fn request(&self, read: ReadKind) -> PageRequest<'_> {
        PageRequest {
            owner: &self.owner,
            start: self.start,
            end: self.end,
            after: self.after.as_deref(),
            read,
        }
    }

    fn includes(&self, merged_at: DateTime<Utc>) -> bool {
        self.start <= merged_at && merged_at < self.end
    }

    fn has_seen(&self, candidate: &SeenCandidate) -> bool {
        self.seen.contains(candidate) || self.overlap.contains(candidate)
    }

    /// Splits off the earlier half, leaving this partition as the later half.
    /// A count can grow past the cap mid-search. Both halves keep the
    /// identities from the parent's saved pages.
    fn split(&mut self) -> Result<Self> {
        let seconds = (self.end - self.start).num_seconds();
        if seconds <= 1 {
            bail!(
                "Scoring search exceeds GitHub's {RESULT_CAP}-result limit within one second; window was not advanced"
            );
        }
        let middle = self.start + TimeDelta::seconds(seconds / 2);
        let (earlier_overlap, later_overlap) = std::mem::take(&mut self.seen)
            .into_iter()
            .chain(std::mem::take(&mut self.overlap))
            .partition(|candidate| candidate.merged_at < middle);
        let earlier = Self {
            overlap: earlier_overlap,
            ..Self::new(&self.owner, self.start, middle)
        };
        self.start = middle;
        self.after = None;
        self.issue_count = None;
        self.overlap = later_overlap;
        Ok(earlier)
    }

    /// A changed result count can shift unread candidates ahead of the saved
    /// cursor. Reconcile against the saved identities from the start.
    fn restart(&mut self) {
        self.after = None;
        self.issue_count = None;
        self.overlap.append(&mut self.seen);
    }

    fn next_cursor(&self, page: &mut SearchPage) -> Result<Option<String>> {
        if !page.has_next_page {
            return Ok(None);
        }
        let cursor = page
            .end_cursor
            .take()
            .context("Scoring search has no cursor")?;
        if self.after.as_ref() == Some(&cursor) {
            bail!("Scoring search cursor did not advance");
        }
        Ok(Some(cursor))
    }

    /// The in-range identities on an identity page, or `None` when the page
    /// holds one not seen before and needs the attribution read.
    fn known_identities(&self, rows: Vec<Result<Row>>) -> Result<Option<Vec<SeenCandidate>>> {
        let mut seen = Vec::new();
        for row in rows {
            let row = row?;
            if self.includes(row.merged_at) {
                seen.push(row.seen());
            }
        }
        Ok(seen
            .iter()
            .all(|candidate| self.has_seen(candidate))
            .then_some(seen))
    }

    /// New attributed candidates in this range, and every in-range row
    /// screened, including rows with unusable Built-with attribution.
    fn screen(&self, rows: Vec<Result<Row>>) -> Result<(Vec<PullRequest>, Vec<SeenCandidate>)> {
        let mut candidates = Vec::new();
        let mut seen = Vec::new();
        for row in rows {
            let row = row?;
            if !self.includes(row.merged_at) {
                continue;
            }
            let key = row.seen();
            let attribution = row
                .attribution
                .context("Scoring page read has no attribution")?;
            if !self.has_seen(&key)
                && let Some(pr) = PullRequest::from_body(
                    row.repository,
                    row.number,
                    attribution.url,
                    row.merged_at,
                    &attribution.body,
                )
            {
                candidates.push(pr);
            }
            seen.push(key);
        }
        Ok((candidates, seen))
    }

    fn accept(&mut self, after: String, issue_count: usize, seen: Vec<SeenCandidate>) {
        self.after = Some(after);
        self.issue_count = Some(issue_count);
        for candidate in &seen {
            self.overlap.remove(candidate);
        }
        self.seen.extend(seen);
    }
}

impl CandidateSearch {
    /// A search of each owner, in the given order, over `[start, end)`.
    pub(crate) fn new(owners: &[String], start: DateTime<Utc>, end: DateTime<Utc>) -> Self {
        Self {
            pending: owners
                .iter()
                .rev()
                .map(|owner| Partition::new(owner, start, end))
                .collect(),
            candidates: Vec::new(),
        }
    }

    /// Complete each search in order and return each one's candidates.
    /// `checkpoint` receives every search after each accepted transition:
    /// a split, a restart or an accepted page, including a search's last.
    pub(crate) fn run<const N: usize>(
        reader: &impl PageReader,
        mut searches: [Self; N],
        mut checkpoint: impl FnMut(&[Self; N]) -> Result<()>,
    ) -> Result<[Vec<PullRequest>; N]> {
        for index in 0..N {
            while searches[index].step(reader)? {
                checkpoint(&searches)?;
            }
        }
        Ok(searches.map(|search| search.candidates))
    }

    /// Reads the next page and applies its transition. A page whose overlap
    /// may already be known tries the identity read first; when attribution
    /// is needed, the full response is a fresh result for the same request,
    /// so nothing advances on the first read of a two-read page.
    fn step(&mut self, reader: &impl PageReader) -> Result<bool> {
        let Some(partition) = self.pending.last_mut() else {
            return Ok(false);
        };
        let mut read = if partition.overlap.is_empty() {
            ReadKind::Attribution
        } else {
            ReadKind::Identities
        };
        loop {
            let mut page = reader.read_page(&partition.request(read))?;
            if page.issue_count > RESULT_CAP {
                let earlier = partition.split()?;
                self.pending.push(earlier);
                return Ok(true);
            }
            if partition.after.is_some() && partition.issue_count != Some(page.issue_count) {
                partition.restart();
                return Ok(true);
            }
            let after = partition.next_cursor(&mut page)?;
            let (candidates, seen) = match read {
                ReadKind::Identities => match partition.known_identities(page.rows)? {
                    Some(seen) => (Vec::new(), seen),
                    None => {
                        read = ReadKind::Attribution;
                        continue;
                    }
                },
                ReadKind::Attribution => partition.screen(page.rows)?,
            };
            self.candidates.extend(candidates);
            match after {
                Some(after) => partition.accept(after, page.issue_count, seen),
                None => {
                    self.pending.pop();
                }
            }
            return Ok(true);
        }
    }
}

#[cfg(test)]
mod tests;
