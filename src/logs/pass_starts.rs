//! The latest observed start of each Pass, independent of skip history.
use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::{DateTime, FixedOffset, Local};
use serde::{Deserialize, Serialize};

use super::{Pass, reading, status};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PassStart {
    pub repository: String,
    pub kind: Pass,
    pub last_fired_at: DateTime<FixedOffset>,
    pub age_seconds: i64,
}

impl PassStart {
    pub fn line(&self) -> String {
        format!(
            "{} last fired {} ago on {}",
            self.kind.name(),
            self.age(),
            self.repository
        )
    }

    pub fn age(&self) -> String {
        status::age(self.age_seconds)
    }

    pub fn datetime(&self) -> String {
        self.last_fired_at
            .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
    }
}

pub(crate) fn load(root: &Path) -> Result<Vec<PassStart>> {
    reading::pass_starts(root, Local::now())
}

pub(super) fn path(root: &Path, pass: Pass) -> PathBuf {
    root.join(format!("{}.last-fired", pass.file_stem()))
}

pub(super) fn read(root: &Path, repository: &str, now: DateTime<Local>) -> Result<Vec<PassStart>> {
    Ok(reading::each_kind(root, path)?
        .into_iter()
        .filter_map(|(kind, bytes)| {
            // A damaged time is no evidence that a Pass fired.
            let text = String::from_utf8_lossy(&bytes);
            let last_fired_at = DateTime::parse_from_rfc3339(text.trim()).ok()?;
            Some(PassStart {
                repository: repository.into(),
                kind,
                last_fired_at,
                age_seconds: (now.fixed_offset() - last_fired_at).num_seconds().max(0),
            })
        })
        .collect())
}
