//! The issue labelling that may authorize a Ticket run or Spec run to Self-merge.

use anyhow::Result;
use chrono::{DateTime, Utc};

use crate::{github::GitHub, issue::IssueUrl, labels::Label, trust};

pub(crate) const MERGE: Label = Label::new("merge", "Request Self-merge through thirdshift");

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MergeLabel {
    pub id: u64,
    pub actor: String,
    pub at: DateTime<Utc>,
}

impl MergeLabel {
    /// Observe the label before making the Claim. Only that same application
    /// can authorize the merge, so a label added after this read cannot opt in.
    pub(crate) fn before_claim(
        github: &GitHub,
        issue: &IssueUrl,
        logins: &[String],
    ) -> Result<Option<Self>> {
        if logins.is_empty() {
            return Ok(None);
        }
        let Some(label) = github.merge_labelling(issue)? else {
            return Ok(None);
        };
        if !logins
            .iter()
            .any(|login| login.eq_ignore_ascii_case(&label.actor))
            || label.untrusted_edit(github, issue)?.is_some()
        {
            return Ok(None);
        }
        Ok(Some(label))
    }

    /// Re-read the issue before each merge request, including transport retries.
    /// Inability to confirm the authorization leaves the PR ready for review.
    pub(crate) fn check(&self, github: &GitHub, issue: &IssueUrl) -> Result<()> {
        let check = (|| -> Result<Option<String>> {
            if let Some(part) = self.untrusted_edit(github, issue)? {
                return Ok(Some(format!(
                    "an account that is not a Trusted account edited the issue {part}"
                )));
            }
            if github.merge_labelling(issue)?.as_ref() != Some(self) {
                return Ok(Some("the merge label was removed or reapplied".into()));
            }
            Ok(None)
        })();
        crate::interrupt::check()?;
        match check {
            Ok(None) => Ok(()),
            Ok(Some(reason)) => Err(Withdrawn(reason).into()),
            Err(error) => {
                Err(Withdrawn(format!("could not recheck the merge label: {error:#}")).into())
            }
        }
    }

    fn untrusted_edit(
        &self,
        github: &GitHub,
        issue: &IssueUrl,
    ) -> Result<Option<trust::IssueText>> {
        // The histories cannot establish which action came first in the same
        // second. An edit with the same timestamp also cancels authorization.
        let since = self
            .at
            .checked_sub_signed(chrono::TimeDelta::nanoseconds(1));
        trust::untrusted_edit(github, issue, since)
    }
}

pub(crate) fn requested_by(login: &str) -> String {
    format!("Self-merge requested by the merge label applied by {login}")
}

#[derive(Debug)]
pub(crate) struct Withdrawn(pub String);

impl std::fmt::Display for Withdrawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the PR stays ready for review because {}", self.0)
    }
}

impl std::error::Error for Withdrawn {}
