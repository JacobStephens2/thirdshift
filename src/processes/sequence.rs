//! Validate Step order and retain the declaration positions used by inspection and execution.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;

use anyhow::Result;

use super::{
    Catalog, DraftKind, ProcessFile, StepDraft, WorktreeKind, architecture, file_has_issue_branch,
    findings, parse, refuse_implement, refuse_security_review, refuse_spec_branch, rule,
    security_audit, spec_review,
};

pub(super) struct Sequence {
    entries: Vec<Entry>,
    publishers: Vec<Option<usize>>,
}

/// How a Trial resolved the definition it is validating.
pub(super) enum AdmittedSource<'a> {
    Named(&'a str),
    ExplicitFile,
}

pub(super) enum Entry {
    Group(Range<usize>),
    Delivery {
        step: usize,
        self_merge: Option<usize>,
    },
}

impl Entry {
    pub(super) fn steps(&self) -> Range<usize> {
        match self {
            Self::Group(steps) => steps.clone(),
            Self::Delivery { step, self_merge } => *step..self_merge.unwrap_or(*step) + 1,
        }
    }
}

impl Sequence {
    pub(super) fn validate(
        path: &Path,
        file: &ProcessFile,
        admitted: Option<AdmittedSource<'_>>,
    ) -> Result<Self> {
        let groups = groups(&file.steps);
        refuse_spec_branch(path, file)?;
        spec_review::validate(path, file)?;
        refuse_security_review(path, file)?;
        refuse_worktrees(path, file, &groups)?;
        refuse_implement(path, file)?;
        architecture::validate(path, file)?;
        findings::validate(path, file)?;
        security_audit::validate(path, file)?;
        let self_merge = validate_self_merge(path, file, &groups)?;
        let delivery = validate_delivery(path, file)?;
        let publishers = validate_published(path, file, &groups, admitted)?;

        let entries = groups
            .into_iter()
            .filter(|group| Some(group.start) != self_merge)
            .map(|group| {
                if Some(group.start) == delivery {
                    Entry::Delivery {
                        step: group.start,
                        self_merge,
                    }
                } else {
                    Entry::Group(group)
                }
            })
            .collect();
        Ok(Self {
            entries,
            publishers,
        })
    }

    pub(super) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub(super) fn publisher(&self, dispatch: usize) -> Option<usize> {
        self.publishers[dispatch]
    }

    fn delivery(&self) -> Option<(usize, usize)> {
        self.entries
            .iter()
            .enumerate()
            .find_map(|(index, entry)| match entry {
                Entry::Delivery { step, .. } => Some((index, *step)),
                Entry::Group(_) => None,
            })
    }
}

impl ProcessFile {
    pub(super) fn trial_prefix(&self) -> Option<&[StepDraft]> {
        let (_, stop) = self.sequence.as_ref()?.delivery()?;
        Some(&self.steps[..stop])
    }

    /// Keep the Trial's executable prefix and return the name of the first publishing Step.
    pub(super) fn retain_trial_prefix(&mut self) -> Option<String> {
        let sequence = self.sequence.as_mut()?;
        let (entry, stop) = sequence.delivery()?;
        let publishing = self.steps[stop].name.clone();
        self.steps.truncate(stop);
        sequence.entries.truncate(entry);
        sequence.publishers.truncate(stop);
        Some(publishing)
    }
}

/// Only consecutive explicit labels make a group. An unlabelled Step is alone.
fn groups(steps: &[StepDraft]) -> Vec<Range<usize>> {
    let mut start = 0;
    steps
        .chunk_by(|left, right| {
            left.parallel.as_ref().is_some_and(|(label, _)| {
                right
                    .parallel
                    .as_ref()
                    .is_some_and(|(other, _)| label == other)
            })
        })
        .map(|group| {
            let end = start + group.len();
            let range = start..end;
            start = end;
            range
        })
        .collect()
}

/// For each declaration, identify the preceding Step when it is in an earlier group.
fn declarations(groups: &[Range<usize>]) -> impl Iterator<Item = (usize, Option<usize>)> {
    groups.iter().flat_map(|group| {
        group.clone().map(|index| {
            let previous = if index == group.start {
                index.checked_sub(1)
            } else {
                None
            };
            (index, previous)
        })
    })
}

fn refuse_worktrees(path: &Path, file: &ProcessFile, groups: &[Range<usize>]) -> Result<()> {
    let declared: BTreeSet<&str> = file
        .worktrees
        .iter()
        .map(|worktree| worktree.name.as_str())
        .collect();
    for step in &file.steps {
        match &step.worktree {
            Some((name, line)) if !declared.contains(name.as_str()) => {
                return Err(rule(
                    path,
                    *line,
                    "unknown worktree",
                    format!("step {} names worktree {name}", step.name),
                ));
            }
            None if !declared.is_empty() => {
                return Err(rule(
                    path,
                    step.name_line,
                    "worktree",
                    format!("step {} does not name a worktree", step.name),
                ));
            }
            _ => {}
        }
    }
    for range in groups {
        if range.len() < 2 {
            continue;
        }
        let mut seen: Vec<(&str, &str)> = Vec::new();
        for step in &file.steps[range.clone()] {
            let worktree = step
                .worktree
                .as_ref()
                .map(|(name, _)| name.as_str())
                .unwrap_or("");
            if let Some(other) = seen
                .iter()
                .find(|(name, _)| *name == worktree)
                .map(|(_, step)| *step)
            {
                let line = step
                    .worktree
                    .as_ref()
                    .map(|(_, line)| *line)
                    .or_else(|| step.parallel.as_ref().map(|(_, line)| *line))
                    .unwrap_or(step.name_line);
                let shared = if worktree.is_empty() {
                    "the throwaway worktree".to_string()
                } else {
                    format!("worktree {worktree}")
                };
                return Err(rule(
                    path,
                    line,
                    "shared worktree",
                    format!("steps {other} and {} share {shared}", step.name),
                ));
            }
            seen.push((worktree, step.name.as_str()));
        }
    }
    Ok(())
}

fn validate_self_merge(
    path: &Path,
    file: &ProcessFile,
    groups: &[Range<usize>],
) -> Result<Option<usize>> {
    let issue_branch = file
        .worktrees
        .iter()
        .find(|worktree| worktree.branch_line().is_some());
    let mut merge_at = None;
    for (index, previous) in declarations(groups) {
        let step = &file.steps[index];
        let DraftKind::SelfMerge { line } = step.kind else {
            continue;
        };
        if merge_at.is_some() {
            return Err(rule(
                path,
                line,
                "self-merge",
                "a Process has at most one self-merge Step",
            ));
        }
        let follows = previous.is_some_and(|previous| {
            matches!(file.steps[previous].kind, DraftKind::Delivery { .. })
        });
        if !follows {
            return Err(rule(
                path,
                line,
                "self-merge",
                "self-merge must be directly after delivery",
            ));
        }
        if step.optional {
            return Err(rule(
                path,
                line,
                "self-merge",
                "self-merge cannot be optional",
            ));
        }
        if let Some((_, parallel_line)) = &step.parallel {
            return Err(rule(
                path,
                *parallel_line,
                "self-merge",
                "self-merge cannot be in a parallel group",
            ));
        }
        let uses_issue = step
            .worktree
            .as_ref()
            .is_some_and(|(name, _)| issue_branch.is_some_and(|branch| branch.name == *name));
        if !uses_issue {
            let reported = step
                .worktree
                .as_ref()
                .map(|(_, worktree_line)| *worktree_line)
                .unwrap_or(line);
            return Err(rule(
                path,
                reported,
                "self-merge",
                "self-merge must use the Issue-branch worktree",
            ));
        }
        merge_at = Some(index);
    }
    Ok(merge_at)
}

fn validate_delivery(path: &Path, file: &ProcessFile) -> Result<Option<usize>> {
    // Gathering Tickets alone intentionally leaves a draft Spec PR.
    if file
        .worktrees
        .iter()
        .any(|worktree| worktree.kind == WorktreeKind::SpecBranch)
        && !file
            .steps
            .iter()
            .any(|step| matches!(step.kind, DraftKind::Delivery { .. }))
    {
        return Ok(None);
    }
    let mut issue_branches = file
        .worktrees
        .iter()
        .filter(|worktree| worktree.branch_line().is_some());
    let Some(issue_branch) = issue_branches.next() else {
        for step in &file.steps {
            if let DraftKind::Delivery { line } = &step.kind {
                return Err(rule(
                    path,
                    *line,
                    "delivery",
                    "delivery needs an Issue-branch worktree",
                ));
            }
        }
        return Ok(None);
    };
    if let Some(second) = issue_branches.next() {
        return Err(rule(
            path,
            second.kind_line,
            "issue-branch",
            "a Process has at most one Issue-branch worktree",
        ));
    }
    let mut delivery_at = None;
    let mut last_use = None;
    for (index, step) in file.steps.iter().enumerate() {
        if let DraftKind::Delivery { line } = &step.kind {
            if delivery_at.is_some() {
                return Err(rule(
                    path,
                    *line,
                    "delivery",
                    "a Process has at most one delivery Step",
                ));
            }
            if step.optional {
                return Err(rule(path, *line, "delivery", "delivery cannot be optional"));
            }
            if let Some((_, parallel_line)) = &step.parallel {
                return Err(rule(
                    path,
                    *parallel_line,
                    "delivery",
                    "delivery cannot be in a parallel group",
                ));
            }
            let uses = step
                .worktree
                .as_ref()
                .is_some_and(|(name, _)| name == &issue_branch.name);
            if !uses {
                let line = step
                    .worktree
                    .as_ref()
                    .map(|(_, line)| *line)
                    .unwrap_or(*line);
                return Err(rule(
                    path,
                    line,
                    "delivery",
                    "delivery must use the Issue-branch worktree",
                ));
            }
            delivery_at = Some(index);
        } else if matches!(step.kind, DraftKind::SelfMerge { .. }) {
            // Self-merge publishes; it is not an editing use of the worktree.
        } else if step
            .worktree
            .as_ref()
            .is_some_and(|(name, _)| name == &issue_branch.name)
        {
            last_use = Some(index);
        }
    }
    match last_use {
        Some(use_at) if delivery_at.is_some_and(|at| at > use_at) => Ok(delivery_at),
        Some(use_at) => {
            let step = &file.steps[use_at];
            let line = step
                .worktree
                .as_ref()
                .map(|(_, line)| *line)
                .unwrap_or(step.name_line);
            Err(rule(
                path,
                line,
                "delivery",
                format!(
                    "no delivery Step after step {}, which uses the Issue-branch worktree",
                    step.name
                ),
            ))
        }
        None if delivery_at.is_some() => Ok(delivery_at),
        None => Err(rule(
            path,
            issue_branch.kind_line,
            "delivery",
            "an Issue-branch worktree needs a delivery Step after the last Step that uses it",
        )),
    }
}

fn validate_published(
    path: &Path,
    file: &ProcessFile,
    groups: &[Range<usize>],
    admitted: Option<AdmittedSource<'_>>,
) -> Result<Vec<Option<usize>>> {
    let steps = &file.steps;
    let mut publishers = vec![None; steps.len()];
    for (index, previous) in declarations(groups) {
        let step = &steps[index];
        let (line, published) = match step.kind {
            DraftKind::RunPublishedIssue { line } => (line, true),
            DraftKind::LandTickets { line } => (line, false),
            DraftKind::FixFindings { line } => (line, false),
            DraftKind::ReviewAndAddress { .. }
            | DraftKind::Skill { .. }
            | DraftKind::Command { .. }
            | DraftKind::Implement { .. }
            | DraftKind::ArchitectureReview { .. }
            | DraftKind::SpecReview { .. }
            | DraftKind::SecurityReview { .. }
            | DraftKind::SecurityAudit { .. }
            | DraftKind::ReproduceFindings { .. }
            | DraftKind::Delivery { .. }
            | DraftKind::SelfMerge { .. }
            | DraftKind::CloseFindings { .. } => {
                if let Some((_, line)) = &step.process {
                    return Err(rule(
                        path,
                        *line,
                        "process",
                        "process is only for run-published-issue, land-tickets or fix-findings",
                    ));
                }
                continue;
            }
        };
        if published {
            publishers[index] = Some(
                previous
                    .filter(|&previous| {
                        matches!(
                            steps[previous].kind,
                            DraftKind::Skill { .. } | DraftKind::ArchitectureReview { .. }
                        )
                    })
                    .ok_or_else(|| {
                        rule(
                            path,
                            line,
                            "run-published-issue",
                            "run-published-issue must directly follow a session Step",
                        )
                    })?,
            );
        }
        let (name, line) = step.child_process(line);
        let catalog = Catalog::installed()?;
        // A dispatch can name the very definition this Trial is admitting.
        let same_source = match &admitted {
            Some(AdmittedSource::Named(parent)) => {
                name == *parent
                    || (catalog.names_custom_file(parent, path)
                        && catalog.names_custom_file(name, path))
            }
            Some(AdmittedSource::ExplicitFile) => catalog.names_custom_file(name, path),
            None => false,
        };
        let child_has_issue_branch = if same_source {
            file_has_issue_branch(file)
        } else {
            let (child_path, text) = catalog
                .source(name)
                .map_err(|error| rule(path, line, "process", format!("{error:#}")))?;
            file_has_issue_branch(&parse(&child_path, &text)?)
        };
        if !child_has_issue_branch {
            return Err(rule(
                path,
                line,
                "process",
                format!("the child Ticket Process {name} needs an Issue-branch worktree"),
            ));
        }
    }
    Ok(publishers)
}
