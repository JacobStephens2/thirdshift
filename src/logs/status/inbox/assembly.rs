//! Place one owning machine's presented rows into the Console Inbox.

use std::collections::BTreeSet;

use super::{LandingReference, Row, Section};
use crate::config::console::fleet::Entry;
use crate::logs::reading::Group;

pub(super) struct Placement {
    pub group: Group,
    pub row: Row,
    pub reference: Option<LandingReference>,
}

pub(super) enum Source<'a> {
    Local(Vec<String>),
    /// Rows no Command backs, which have no children.
    Generated,
    Peer {
        entry: &'a Entry,
        stale: bool,
        failed: bool,
        /// Checked IDs include admitted roots with no display section.
        ids: Vec<&'a str>,
    },
}

pub(super) fn section_name(group: Group) -> Option<&'static str> {
    Some(match group {
        Group::NeedsYou => "needs you",
        Group::ReadyForReview => Section::READY_FOR_REVIEW,
        Group::Landing => "landing",
        Group::Working => "working",
        Group::Done => "done",
        Group::Resolved => "resolved",
        Group::History => return None,
    })
}

pub(super) fn has_section(group: Group) -> bool {
    section_name(group).is_some()
}

fn section_mut(sections: &mut [Section], group: Group) -> Option<&mut Section> {
    let name = section_name(group)?;
    sections.iter_mut().find(|section| section.group == name)
}

pub(super) fn empty_sections() -> Vec<Section> {
    Group::ORDER
        .into_iter()
        .filter_map(|group| {
            Some(Section {
                group: section_name(group)?,
                title: group.title(),
                rows: Vec::new(),
                references: Vec::new(),
            })
        })
        .collect()
}

pub(super) fn append(sections: &mut [Section], source: Source<'_>, rows: Vec<Placement>) {
    let listed: BTreeSet<_> = match &source {
        Source::Local(selectors) => selectors.iter().map(String::as_str).collect(),
        Source::Generated => BTreeSet::new(),
        Source::Peer { ids, .. } => ids.iter().copied().collect(),
    };
    let previous_lengths: Vec<_> = sections.iter().map(|section| section.rows.len()).collect();
    let mut references = Vec::new();
    for Placement {
        group,
        mut row,
        reference,
    } in rows
    {
        let Some(section) = section_mut(sections, group) else {
            continue;
        };
        // The presenter has already derived progress and health from the full
        // tree. Compare only direct children, before peer IDs are tagged.
        if !listed.is_empty() {
            row.children.retain(|child| match &source {
                Source::Local(_) => !listed.contains(child.selector.as_str()),
                Source::Generated => true,
                Source::Peer { .. } => !listed.contains(child.id.as_str()),
            });
        }
        if let Source::Peer {
            entry,
            stale,
            failed,
            ..
        } = &source
        {
            row.tag_machine(
                &entry.name,
                &entry.address,
                *stale || (group == Group::ReadyForReview && *failed),
            );
        }
        section.rows.push(row);
        references.extend(reference);
    }
    if let Some(landing) = section_mut(sections, Group::Landing) {
        landing.references.append(&mut references);
    }
    for (section, previous_length) in sections.iter_mut().zip(previous_lengths) {
        if section.rows.len() != previous_length {
            // Stable sorting keeps incumbents and each contribution in
            // encounter order when their existing order keys tie.
            section.rows.sort_by_key(|row| row.order);
        }
    }
}
