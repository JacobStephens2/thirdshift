//! The persisted private description protocol, inspected only as needed.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{FindingDraft, FindingProvenance, FixEnding};
use crate::issue::IssueUrl;
use crate::security::reproduction::{FixSize, Outcome, Reproduction, Severity};

const FIX_TICKET_MARKER: &str = "\n<!-- thirdshift:security-fix -->\nFix Ticket: ";
const REPRODUCTION_MARKER: &str = "\n<!-- thirdshift:security-reproduction -->\n";
const CLOSE_MARKER: &str = "\n<!-- thirdshift:security-close -->\n";
const FIRST_MISS_PREFIX: &str = "<!-- thirdshift:security-first-unreproduced ";
const FIRST_MISS_SUFFIX: &str = " -->\n";

pub(super) struct Description<'a>(pub(super) &'a str);

#[derive(Deserialize, Serialize)]
struct UnreproducedAttempt {
    trace: String,
    reason: String,
}

impl UnreproducedAttempt {
    fn note(&self) -> String {
        let reason = self
            .reason
            .lines()
            .map(|line| format!("> {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!("Session trace: `{}`\n\n{reason}", self.trace)
    }
}

enum FixStatus {
    Pending,
    Failed,
    Succeeded,
}

impl<'a> Description<'a> {
    pub(super) fn draft(input: &FindingDraft<'_>) -> String {
        let (source, review) = match input.provenance {
            FindingProvenance::Audit => ("run", String::new()),
            FindingProvenance::Review { issue_url } => {
                ("review", format!("Review issue: {issue_url}\n"))
            }
        };
        format!(
            "Found by thirdshift's Security {source}.\n\nFingerprint: `{}`\nAudited commit: `{}`\n{review}\n{}\n\n```json\n{}\n```\n",
            input.fingerprint, input.audited_commit, input.original_description, input.evidence
        )
    }

    pub(super) fn audited_commit(&self) -> Result<&'a str> {
        let commit = self
            .0
            .lines()
            .find_map(|line| {
                line.strip_prefix("Audited commit: `")
                    .and_then(|commit| commit.strip_suffix('`'))
            })
            .context("Security finding record has no audited commit")?;
        if ![40, 64].contains(&commit.len()) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            bail!("Security finding record has an invalid audited commit");
        }
        Ok(commit)
    }
    pub(super) fn matches_fingerprint(&self, fingerprint: &str) -> bool {
        let candidate = canonical_tokens(fingerprint);
        self.0.lines().any(|line| {
            let Some(recorded) = line
                .strip_prefix("Fingerprint: `")
                .and_then(|rest| rest.strip_suffix('`'))
            else {
                return false;
            };
            if candidate.is_empty() {
                recorded == fingerprint
            } else {
                canonical_tokens(recorded) == candidate
            }
        })
    }

    /// The first recorded outcome; a failed or unfinished reproduction writes none.
    pub(super) fn completed_reproduction(&self) -> Option<Outcome> {
        let (_, reproduction) = self.0.split_once(REPRODUCTION_MARKER)?;
        Outcome::parse(
            reproduction
                .lines()
                .find_map(|line| line.strip_prefix("Outcome: "))?,
        )
    }

    pub(super) fn reproduced_outcome(&self) -> Option<(Severity, FixSize)> {
        match self.completed_reproduction()? {
            Outcome::Reproduced { severity, size } => Some((severity, size)),
            Outcome::NotReproduced => None,
        }
    }

    fn first_miss_section(&self) -> Option<(&'a str, &'a str)> {
        // Audit and reproduction text occurs below the record's heading.
        // Only a marker at the start can be evidence written by thirdshift.
        self.0
            .strip_prefix(FIRST_MISS_PREFIX)?
            .split_once(FIRST_MISS_SUFFIX)
    }

    fn first_miss(&self) -> Option<(UnreproducedAttempt, &'a str)> {
        let (evidence, original) = self.first_miss_section()?;
        if self.completed_reproduction() != Some(Outcome::NotReproduced)
            || self.fix_link().is_some()
        {
            return None;
        }
        let attempt: UnreproducedAttempt = serde_json::from_str(evidence).ok()?;
        (!attempt.trace.is_empty() && !attempt.reason.trim().is_empty())
            .then_some((attempt, original))
    }

    pub(super) fn has_first_miss(&self) -> bool {
        self.first_miss().is_some()
    }

    /// Returns the new text and whether the record can close. A replay of
    /// the first trace needs no write.
    pub(super) fn record_unreproduced(
        &self,
        reproduction: &Reproduction,
        trace: &Path,
    ) -> Result<Option<(String, bool)>> {
        let attempt = UnreproducedAttempt {
            trace: trace.to_string_lossy().into_owned(),
            reason: reproduction.notes.clone(),
        };
        if let Some((first, original)) = self.first_miss() {
            if first.trace == attempt.trace {
                return Ok(None);
            }
            let closed = format!(
                "{}\n\n## Closed after two completed Security reproductions\n\n### First attempt\n\n{}\n\n### Second attempt\n\n{}\n",
                original.trim_end(),
                first.note(),
                attempt.note()
            );
            return Ok(Some((closed, true)));
        }
        let evidence = serde_json::to_string(&attempt)?
            .replace('<', "\\u003c")
            .replace('>', "\\u003e");
        let pending = format!(
            "{FIRST_MISS_PREFIX}{evidence}{FIRST_MISS_SUFFIX}{}",
            self.with_reproduction(reproduction)
        );
        Ok(Some((pending, false)))
    }

    pub(super) fn with_reproduction(&self, reproduction: &Reproduction) -> String {
        let original = self.first_miss_section().map_or(self.0, |(_, text)| text);
        // Replacing reproduction evidence must keep the dispatched fix's link.
        let (original, fix) = original
            .rsplit_once(FIX_TICKET_MARKER)
            .map_or((original, String::new()), |(original, ticket)| {
                (original, format!("{FIX_TICKET_MARKER}{ticket}"))
            });
        let original = original
            .split_once(REPRODUCTION_MARKER)
            .map_or(original, |(original, _)| original);
        let severity = reproduction
            .severity()
            .map(|severity| format!("Severity: {}\n", severity.name()))
            .unwrap_or_default();
        let size = match &reproduction.outcome {
            Outcome::Reproduced { size, .. } => format!("Fix size: {}\n", size.name()),
            Outcome::NotReproduced => String::new(),
        };
        // A test may itself contain Markdown fences. Preserve its text without
        // allowing one of those fences to close the record's code block.
        let fence = "`".repeat(
            reproduction
                .test
                .lines()
                .map(|line| line.chars().take_while(|c| *c == '`').count())
                .max()
                .unwrap_or(0)
                .max(2)
                + 1,
        );
        format!(
            "{}\n\n<!-- thirdshift:security-reproduction -->\n## Reproduction\n\nOutcome: {}\n{severity}{size}\n{}\n\n### Proof-of-concept test\n\n{fence}\n{}{fence}\n{fix}",
            original.trim_end(),
            reproduction.outcome,
            reproduction.notes,
            if reproduction.test.ends_with('\n') {
                reproduction.test.clone()
            } else {
                format!("{}\n", reproduction.test)
            }
        )
    }

    fn fix_section(&self) -> Option<&'a str> {
        self.0.rsplit_once(FIX_TICKET_MARKER).map(|(_, fix)| fix)
    }

    pub(super) fn fix_link(&self) -> Option<&'a str> {
        self.fix_section()
            .map(|fix| fix.lines().next().unwrap_or_default())
    }

    fn fix_status(&self) -> Option<FixStatus> {
        match self
            .fix_section()?
            .lines()
            .rev()
            .find(|line| line.starts_with("Fix Run: "))?
        {
            "Fix Run: pending" => Some(FixStatus::Pending),
            "Fix Run: failed" => Some(FixStatus::Failed),
            "Fix Run: succeeded" => Some(FixStatus::Succeeded),
            _ => None,
        }
    }

    pub(super) fn failed_fix(&self) -> Result<Option<IssueUrl>> {
        // A Security run reads this holding the lock of its kind, so no other
        // Security run on the machine, the only Command that writes pending,
        // is still dispatching this fix. Pending also means
        // failed/incomplete until a successful ending is recorded.
        if matches!(
            self.fix_status(),
            Some(FixStatus::Pending | FixStatus::Failed)
        ) {
            return Ok(Some(IssueUrl::parse(self.fix_link().unwrap_or_default())?));
        }
        Ok(None)
    }

    pub(super) fn succeeded_fix(&self) -> Result<Option<IssueUrl>> {
        if matches!(self.fix_status(), Some(FixStatus::Succeeded)) {
            return Ok(Some(IssueUrl::parse(self.fix_link().unwrap_or_default())?));
        }
        Ok(None)
    }

    pub(super) fn with_pending_fix(&self, captured: &str, issue: &IssueUrl) -> Result<String> {
        if self.0 != captured {
            bail!("the private record changed while publishing its fix; leaving it unchanged");
        }
        // Persist before dispatch: a later write failure cannot reopen Fencing.
        Ok(format!(
            "{}{FIX_TICKET_MARKER}{}\nFix Run: pending\n",
            self.0.trim_end(),
            issue.url
        ))
    }

    pub(super) fn with_fix_ending(&self, issue: &IssueUrl, ending: FixEnding) -> Result<String> {
        if self.fix_link() != Some(issue.url.as_str()) {
            bail!("the private record's fix Ticket changed during its Run; leaving it unchanged");
        }
        let ending = match ending {
            FixEnding::Failed => "Fix Run: failed",
            FixEnding::Succeeded => "Fix Run: succeeded",
        };
        Ok(format!("{}\n{ending}\n", self.0.trim_end()))
    }

    /// The pull request that closed the finding, if a close was recorded.
    pub(super) fn closed_by(&self) -> Option<&str> {
        self.0
            .rsplit_once(CLOSE_MARKER)
            .and_then(|(_, close)| close.lines().next())
            .and_then(|line| line.strip_prefix("Closed by: "))
            .filter(|url| !url.trim().is_empty())
    }

    /// Name `pr_url` as the merged pull request that closed the finding.
    /// The fix link must still name the dispatched fix, whose run must have
    /// succeeded: any other change since it was read leaves the record
    /// unchanged.
    pub(super) fn with_close(&self, issue: &IssueUrl, pr_url: &str) -> Result<String> {
        if self.closed_by().is_some() {
            bail!("the private record is already closed; leaving it unchanged");
        }
        if self.fix_link() != Some(issue.url.as_str()) {
            bail!("the private record's fix Ticket changed during its Run; leaving it unchanged");
        }
        if !matches!(self.fix_status(), Some(FixStatus::Succeeded)) {
            bail!("the private record's fix did not succeed; leaving it unchanged");
        }
        if pr_url.trim().is_empty() || pr_url.contains(['\r', '\n']) {
            bail!("the merged pull request URL is invalid; leaving it unchanged");
        }
        Ok(format!(
            "{}{CLOSE_MARKER}Closed by: {pr_url}\n",
            self.0.trim_end()
        ))
    }

    /// Note why the finding was left open, keeping the record for the Day
    /// shift. The fix link must still name the dispatched fix, and the
    /// record must not already be closed: a 'Closed by' line claims the
    /// finding is closed.
    pub(super) fn with_left_open_note(&self, issue: &IssueUrl, reason: &str) -> Result<String> {
        if self.closed_by().is_some() {
            bail!("the private record is already closed; leaving it unchanged");
        }
        if self.fix_link() != Some(issue.url.as_str()) {
            bail!("the private record's fix Ticket changed during its Run; leaving it unchanged");
        }
        // The reason carries check output and API errors, which can span
        // lines. Flatten it so it can never smuggle another protocol marker
        // (notably a `Closed by` line) into the record.
        let reason = reason.replace(['\r', '\n'], " ");
        Ok(format!(
            "{}\nSecurity close left open: {reason}\n",
            self.0.trim_end()
        ))
    }
    pub(super) fn check_public_fix_text(&self, body: &str, url: &str) -> Result<()> {
        if !body.contains(url) {
            bail!("the Security fix Ticket does not link the private record");
        }
        // Reject copied write-up lines and test text. The session is also
        // instructed to publish only what the fix changes, never a paraphrase.
        for line in self.0.lines().filter(|line| {
            let line = line.trim();
            // A bare identifier can also be an ordinary word in fix prose.
            // Complete short statements such as bypass_login(); stay checked.
            line.chars().any(char::is_alphanumeric)
                && !line.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
                && !line.starts_with("```")
                && !line.starts_with("Fingerprint:")
                && !line.starts_with("Audited commit:")
                && !line.starts_with("Outcome:")
                && !line.starts_with("Severity:")
                && !line.starts_with("Fix size:")
                && !line.starts_with('#')
                && !line.starts_with("<!--")
        }) {
            if body.contains(line.trim()) {
                bail!("the Security fix Ticket includes private write-up text");
            }
        }
        Ok(())
    }
}

/// Normalize a fingerprint into its case-folded token set so separator style
/// and token order changes do not create duplicate private records.
fn canonical_tokens(fingerprint: &str) -> BTreeSet<String> {
    fingerprint
        .split(|ch: char| matches!(ch, '.' | ':' | '/' | '-' | '_') || ch.is_whitespace())
        .filter(|token| !token.is_empty())
        .map(str::to_lowercase)
        .collect()
}
