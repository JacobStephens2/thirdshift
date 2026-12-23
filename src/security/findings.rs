//! Private recording and reproduction shared by Security runs and catalogue Steps.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::{Recorded, RecordedFinding, audit, listed_severity, reproduction};
use crate::base_fix::Advice;
use crate::github::{DraftAdvisory, ReproductionUpdate, SecurityRecord, SecurityRecords};

/// Session ownership and the check repeated before a session and its Resume.
pub(crate) struct Session<'a> {
    pub logs: &'a crate::session::Logs,
    pub before_each: &'a dyn Fn(&Path) -> Result<()>,
}

/// The effects needed to record and reproduce findings, independent of dispatch.
pub(crate) trait Outside {
    fn security_records(&mut self) -> Result<SecurityRecords>;
    fn create_security_record(
        &mut self,
        records: &SecurityRecords,
        finding: &DraftAdvisory,
    ) -> Result<SecurityRecord>;
    fn reproduce(
        &mut self,
        record: &SecurityRecord,
        number: usize,
    ) -> (Result<reproduction::Reproduction>, Option<PathBuf>);
    fn update_security_record(
        &mut self,
        record: &SecurityRecord,
        reproduction: &reproduction::Reproduction,
        unreproduced_trace: Option<&Path>,
    ) -> Result<ReproductionUpdate>;
    fn step(&mut self, line: String);
}

impl<T: crate::pass::Outside> Outside for T {
    fn security_records(&mut self) -> Result<SecurityRecords> {
        crate::pass::Outside::security_records(self)
    }

    fn create_security_record(
        &mut self,
        records: &SecurityRecords,
        finding: &DraftAdvisory,
    ) -> Result<SecurityRecord> {
        crate::pass::Outside::create_security_record(self, records, finding)
    }

    fn reproduce(
        &mut self,
        record: &SecurityRecord,
        number: usize,
    ) -> (Result<reproduction::Reproduction>, Option<PathBuf>) {
        crate::pass::Outside::reproduce(self, record, number)
    }

    fn update_security_record(
        &mut self,
        record: &SecurityRecord,
        reproduction: &reproduction::Reproduction,
        unreproduced_trace: Option<&Path>,
    ) -> Result<ReproductionUpdate> {
        crate::pass::Outside::update_security_record(self, record, reproduction, unreproduced_trace)
    }

    fn step(&mut self, line: String) {
        crate::pass::Outside::step(self, line);
    }
}

#[derive(Default)]
pub(crate) struct Findings {
    pub recorded: Recorded,
    pub findings: Vec<RecordedFinding>,
    pub waiting: Vec<String>,
    pub advice: Vec<Advice>,
    pub log: Option<PathBuf>,
    pub failed_reproduction: Option<usize>,
    pending: Vec<(SecurityRecord, String)>,
    close_unreproduced: bool,
}

impl Findings {
    pub(crate) fn with_close_unreproduced(close_unreproduced: bool) -> Self {
        Self {
            close_unreproduced,
            ..Self::default()
        }
    }

    /// Whether this audit still has a record no reproduction has scored.
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Keep earlier records ahead of this audit's, in the order they were created.
    pub(crate) fn carry_unreproduced_from(&mut self, earlier: &mut Self) {
        let mut pending = std::mem::take(&mut earlier.pending);
        pending.append(&mut self.pending);
        self.pending = pending;
    }

    pub fn record(
        &mut self,
        outside: &mut impl Outside,
        audited: audit::Audited,
        offer_command: Option<&str>,
    ) -> Result<()> {
        if audited.findings.is_empty() && !self.close_unreproduced {
            return Ok(());
        }
        let mut known = outside.security_records()?;
        let mut seen = std::collections::HashSet::new();
        for finding in audited.findings {
            let resolved = known.record_or_reuse(&finding, |records, draft| {
                outside.create_security_record(records, draft)
            })?;
            if resolved.created {
                self.recorded.created += 1;
                outside.step("recorded a Security finding privately".to_string());
            } else {
                self.recorded.existing += 1;
            }
            let record = resolved.record;
            if record.untriaged() {
                self.waiting.push(record.metadata().url.clone());
            }
            let mut metadata = record.metadata().clone();
            let url = metadata.url.clone();
            let first = seen.insert(url.clone());
            // A new candidate's write-up may quote an outcome no reproduction wrote.
            let kept = (!resolved.created)
                .then(|| record.completed_reproduction())
                .flatten();
            match (record.untriaged(), kept) {
                (false, _) => outside.step(format!(
                    "keeping the Day shift's grade for {}",
                    record.name()
                )),
                (true, Some(reproduction::Outcome::NotReproduced)) if self.close_unreproduced => {
                    if first {
                        self.pending.push((record, url));
                    }
                }
                (true, Some(outcome)) => {
                    metadata.severity = listed_severity(&outcome, offer_command, &mut self.advice);
                    if first {
                        outside.step(format!(
                            "keeping the completed Security reproduction of {}: {outcome}",
                            record.name()
                        ));
                    }
                }
                (true, None) if first => self.pending.push((record, url)),
                (true, None) => {}
            }
            self.findings.push(metadata);
        }
        if self.close_unreproduced {
            // Select retries from the same fresh list as the audit's findings.
            // A record could have been triaged while the audit was running.
            for record in known.awaiting_unreproduced_retry() {
                let record = record?;
                let url = record.metadata().url.clone();
                if seen.insert(url.clone()) {
                    self.waiting.push(url.clone());
                    self.findings.push(record.metadata().clone());
                    self.pending.push((record, url));
                }
            }
        }
        Ok(())
    }

    pub fn reproduce(
        &mut self,
        outside: &mut impl Outside,
        offer_command: Option<&str>,
    ) -> Result<()> {
        for (index, (record, url)) in self.pending.iter().enumerate() {
            let number = index + 1;
            outside.step(format!(
                "starting Security reproduction {number} of {}",
                record.name()
            ));
            self.failed_reproduction = Some(number);
            let (reproduced, session_log) = outside.reproduce(record, number);
            if let Some(trace) = &session_log {
                self.log = Some(trace.clone());
            }
            let reproduced = reproduced?;
            let unreproduced_trace = if self.close_unreproduced
                && reproduced.outcome == reproduction::Outcome::NotReproduced
            {
                Some(session_log.as_deref().context(
                    "the Security reproduction has no Session trace; leaving the record unchanged",
                )?)
            } else {
                None
            };
            match outside.update_security_record(record, &reproduced, unreproduced_trace)? {
                ReproductionUpdate::Saved => {}
                ReproductionUpdate::Closed => {
                    self.waiting.retain(|waiting| waiting != url);
                    outside.step(format!(
                        "closed {} after two completed Security reproductions",
                        record.name()
                    ));
                }
                ReproductionUpdate::AlreadyTriaged => {
                    self.waiting.retain(|waiting| waiting != url);
                    outside.step(format!(
                        "keeping the Day shift's decision for {}",
                        record.name()
                    ));
                    continue;
                }
            }
            let severity = listed_severity(&reproduced.outcome, offer_command, &mut self.advice);
            for finding in self
                .findings
                .iter_mut()
                .filter(|finding| finding.url == *url)
            {
                finding.severity = severity.clone();
            }
            outside.step(format!(
                "Security reproduction {number}: {}",
                reproduced.outcome
            ));
        }
        self.pending.clear();
        self.failed_reproduction = None;
        Ok(())
    }
}
