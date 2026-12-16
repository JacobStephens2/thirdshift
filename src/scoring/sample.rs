//! Retained attribution and a deterministic, seeded draw across Harness/Model
//! pairs. Hash ranks make the draw independent of GitHub's response ordering.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::harness::built_with;

#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct PullRequestKey {
    repository: String,
    number: u64,
}

impl PullRequestKey {
    pub(crate) fn new(repository: &str, number: u64) -> Self {
        Self {
            repository: repository.to_ascii_lowercase(),
            number,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct PullRequest {
    pub repository: String,
    pub number: u64,
    pub url: String,
    pub merged_at: DateTime<Utc>,
    pub harness: String,
    pub harness_version: Option<String>,
    pub model: String,
    pub effort: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assessment: Option<super::grader::Assessment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_record: Option<std::path::PathBuf>,
    #[serde(default)]
    pub for_you: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mine: Option<super::calibration::HumanScores>,
}

impl PullRequest {
    pub fn from_body(
        repository: String,
        number: u64,
        url: String,
        merged_at: DateTime<Utc>,
        body: &str,
    ) -> Option<Self> {
        let built = built_with::read(body)?;
        Some(Self {
            repository,
            number,
            url,
            merged_at,
            harness: built.harness.name().into(),
            harness_version: built.version,
            model: built.model,
            effort: built.effort,
            assessment: None,
            command_record: None,
            for_you: false,
            mine: None,
        })
    }
}

pub(super) fn draw(
    prs: Vec<PullRequest>,
    size: usize,
    seed: u64,
    mut eligible: impl FnMut(&PullRequest) -> Result<bool>,
) -> Result<Vec<PullRequest>> {
    let rank = |value: &str| -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(seed.to_le_bytes());
        hash.update(value.as_bytes());
        hash.finalize().into()
    };
    let mut seen = BTreeSet::new();
    let mut pairs: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for pr in prs {
        if seen.insert(PullRequestKey::new(&pr.repository, pr.number)) {
            pairs
                .entry((pr.harness.clone(), pr.model.clone()))
                .or_default()
                .push(pr);
        }
    }
    let mut pairs: Vec<_> = pairs.into_iter().collect();
    pairs.sort_by_key(|((harness, model), _)| rank(&format!("{harness}\0{model}")));
    for (_, group) in &mut pairs {
        group.sort_by_key(|pr| rank(&pr.url));
    }
    let mut sample = Vec::new();
    while sample.len() < size {
        let before = sample.len();
        for (_, group) in &mut pairs {
            // Take the next eligible candidate in this pair before moving to
            // the next pair, as if exclusions happened before ranking.
            while let Some(pr) = group.pop() {
                if eligible(&pr)? {
                    sample.push(pr);
                    break;
                }
            }
            if sample.len() == size {
                break;
            }
        }
        if before == sample.len() {
            break;
        }
    }
    Ok(sample)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seeded_draw_replaces_exclusions_within_each_harness_and_model_pair() {
        let candidates = || {
            [
                ("claude", "opus", 1..=3),
                ("codex", "model", 4..=6),
                ("claude", "opus", 7..=8),
                ("codex", "model", 9..=10),
                ("claude", "sonnet", 11..=12),
            ]
            .into_iter()
            .flat_map(|(harness, model, numbers)| {
                numbers.map(move |number| {
                    PullRequest::from_body(
                        "acme/widgets".into(),
                        number,
                        format!("https://github.com/acme/widgets/pull/{number}"),
                        DateTime::UNIX_EPOCH,
                        &format!(
                            "Built with {harness} · {model} · high <!-- thirdshift:built-with -->"
                        ),
                    )
                    .unwrap()
                })
            })
            .collect::<Vec<_>>()
        };
        let eligible = |pr: &PullRequest| ![1, 5].contains(&pr.number);
        let numbers =
            |prs: Vec<PullRequest>| prs.into_iter().map(|pr| pr.number).collect::<Vec<_>>();
        let eager = draw(
            candidates().into_iter().filter(eligible).collect(),
            6,
            42,
            |_| Ok(true),
        )
        .unwrap();
        let mut checked = Vec::new();
        let lazy = draw(candidates(), 6, 42, |pr| {
            checked.push(pr.number);
            Ok(eligible(pr))
        })
        .unwrap();

        assert_eq!(numbers(eager), [7, 12, 9, 8, 11, 4]);
        assert_eq!(numbers(lazy), [7, 12, 9, 8, 11, 4]);
        assert_eq!(checked, [1, 7, 12, 5, 9, 8, 11, 4]);
    }
}
