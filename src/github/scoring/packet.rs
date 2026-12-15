//! Historical issue text and the minimal GitHub data for a blind packet.
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::{Connection, GitHub, PullRequest, issue_branch, loosely_named_issue};
use crate::issue::IssueUrl;
use crate::scoring::packet::{Check, Text};
use crate::security::fixing::SECURITY_FIX;

pub(crate) struct PacketInput {
    pub merge_commit: String,
    pub base_commit: String,
    pub issues: Vec<Text>,
    pub pull_request: Text,
    pub ci: Vec<Check>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    title: String,
    body: String,
    merge_commit: Commit,
    base_ref_oid: String,
    head_ref_oid: String,
    head_ref_name: String,
    closing_issues_references: Connection<LinkedIssue>,
}

#[derive(Deserialize)]
struct Commit {
    oid: String,
}

#[derive(Deserialize)]
struct LinkedIssue {
    url: String,
    labels: Connection<Label>,
}

#[derive(Deserialize)]
struct Label {
    name: String,
}

impl GitHub {
    /// `Ok(None)` keeps the pull request out of the sample. A calibration
    /// checkpoint can admit it before its issue gains `security-fix`.
    pub(crate) fn scoring_packet(&self, pr: &PullRequest) -> Result<Option<PacketInput>> {
        let identity = IssueUrl::parse(&format!(
            "https://github.com/{}/issues/{}",
            pr.repository, pr.number
        ))?;
        let json = self.issue_query(&identity, METADATA, None)?;
        let metadata: Metadata =
            serde_json::from_value(json["data"]["repository"]["pullRequest"].clone())
                .context("invalid Scoring packet metadata")?;
        if metadata.closing_issues_references.page_info.has_next_page {
            bail!("Scoring packet cannot read all linked issues");
        }
        if metadata
            .closing_issues_references
            .nodes
            .iter()
            .any(|issue| issue.labels.page_info.has_next_page)
        {
            bail!(
                "Scoring cannot verify all linked issue labels for {}",
                pr.url
            );
        }
        if metadata
            .closing_issues_references
            .nodes
            .iter()
            .any(|issue| {
                issue
                    .labels
                    .nodes
                    .iter()
                    .any(|label| SECURITY_FIX.is_named(&label.name))
            })
        {
            return Ok(None);
        }
        let mut linked: Vec<_> = metadata
            .closing_issues_references
            .nodes
            .iter()
            .map(|issue| IssueUrl::parse(&issue.url))
            .collect::<Result<_>>()?;
        let branch_issue = issue_branch(&pr.repository, &metadata.head_ref_name)?;
        if let Some(issue) = &branch_issue
            && !linked
                .iter()
                .any(|other| other.identity() == issue.identity())
        {
            linked.push(issue.clone());
        }
        if linked.is_empty() {
            bail!("Scoring packet has no originating issue");
        }
        if self.branch_names_security_fix(&pr.repository, &metadata.head_ref_name, branch_issue)? {
            return Ok(None);
        }
        let issues = linked
            .iter()
            .map(|issue| self.scoring_issue_at(issue, pr.merged_at))
            .collect::<Result<_>>()?;
        let commit = format!("repos/{}/commits/{}", pr.repository, metadata.head_ref_oid);
        let mut ci = Vec::new();
        let checks = self.retry_read("Scoring CI checks", || {
            self.check_runs_on(&identity, &metadata.head_ref_oid)
        })?;
        for check in checks.records {
            ci.push(Check {
                name: text(&check, "name")?.into(),
                conclusion: check["conclusion"].as_str().map(str::to_owned),
            });
        }
        for status in self.gh_api_items(&format!("{commit}/status?per_page=100"), "statuses")? {
            ci.push(Check {
                name: text(&status, "context")?.into(),
                conclusion: Some(text(&status, "state")?.into()),
            });
        }
        Ok(Some(PacketInput {
            merge_commit: metadata.merge_commit.oid,
            base_commit: metadata.base_ref_oid,
            issues,
            pull_request: Text {
                title: metadata.title,
                body: metadata.body,
            },
            ci,
        }))
    }

    /// The same exclusion as candidate search, applied to the branch named now.
    fn branch_names_security_fix(
        &self,
        repository: &str,
        head_ref_name: &str,
        branch_issue: Option<IssueUrl>,
    ) -> Result<bool> {
        if branch_issue.is_none()
            && let Some(issue) = loosely_named_issue(repository, head_ref_name)
        {
            // A missing loose name is not an originating issue. Search keeps
            // the candidate; only a confirmed label removes it. An unreadable
            // issue still fails this packet, and preparation skips that one
            // pull request.
            return match self.scoring_branch_labels(&issue) {
                Ok(Some(labels)) => Ok(labels.has(SECURITY_FIX)),
                Ok(None) => Ok(false),
                Err(error) => Err(error),
            };
        }
        let Some(issue) = branch_issue else {
            return Ok(false);
        };
        match self.scoring_branch_labels(&issue)? {
            Some(labels) => Ok(labels.has(SECURITY_FIX)),
            None => bail!("Scoring packet has no originating issue at {}", issue.url),
        }
    }

    pub(in crate::github) fn scoring_issue_at(
        &self,
        issue: &IssueUrl,
        at: DateTime<Utc>,
    ) -> Result<Text> {
        let (json, edits) = self.paged_nodes(issue, BODY, "edits", "Scoring body history")?;
        let mut revisions = edits
            .iter()
            .map(|edit| Ok((time(edit, "editedAt")?, edit)))
            .collect::<Result<Vec<_>>>()?;
        revisions.sort_by_key(|(edited_at, _)| *edited_at);
        let node = &json["data"]["repository"]["issue"];
        let body = if let Some((_, edit)) = revisions
            .iter()
            .rev()
            .find(|(edited_at, _)| *edited_at <= at)
        {
            if !edit["deletedAt"].is_null() {
                bail!("Scoring issue revision was deleted: {}", issue.url);
            }
            // GitHub's UserContentEdit.diff contains the complete body revision.
            text(edit, "diff")?.to_string()
        } else if revisions.is_empty()
            && (node["lastEditedAt"].is_null() || time(node, "lastEditedAt")? <= at)
        {
            text(node, "body")?.to_string()
        } else {
            bail!("Scoring issue has no body revision at merge: {}", issue.url);
        };
        let (json, edits) = self.paged_nodes(issue, TITLE, "edits", "Scoring title history")?;
        let mut renames = edits
            .iter()
            .map(|edit| Ok((time(edit, "createdAt")?, edit)))
            .collect::<Result<Vec<_>>>()?;
        renames.sort_by_key(|(created_at, _)| *created_at);
        let title = if let Some((_, edit)) = renames.iter().find(|(created_at, _)| *created_at > at)
        {
            text(edit, "previousTitle")?
        } else {
            text(&json["data"]["repository"]["issue"], "title")?
        };
        Ok(Text {
            title: title.to_string(),
            body,
        })
    }
}

fn text<'a>(value: &'a serde_json::Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .with_context(|| format!("Scoring packet has no {field}"))
}

fn time(value: &serde_json::Value, field: &str) -> Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(text(value, field)?)?.to_utc())
}

const METADATA: &str = r#"query ScoringPacket($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    pullRequest(number: $number) {
      title body baseRefOid headRefName headRefOid mergeCommit { oid }
      closingIssuesReferences(first: 100) {
        pageInfo { hasNextPage }
        nodes { url labels(first: 100) { nodes { name } pageInfo { hasNextPage } } }
      }
    }
  }
}"#;

const BODY: &str = r#"query ScoringBody($owner: String!, $repo: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $repo) {
    issue(number: $number) {
      body lastEditedAt
      edits: userContentEdits(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor } nodes { editedAt deletedAt diff }
      }
    }
  }
}"#;

const TITLE: &str = r#"query ScoringTitle($owner: String!, $repo: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $repo) {
    issue(number: $number) {
      title
      edits: timelineItems(first: 100, after: $after, itemTypes: [RENAMED_TITLE_EVENT]) {
        pageInfo { hasNextPage endCursor }
        nodes { ... on RenamedTitleEvent { createdAt previousTitle currentTitle } }
      }
    }
  }
}"#;
