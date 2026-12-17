//! Candidate acquisition stays private until the first Week is published.
use std::fs;
use std::io::{ErrorKind, Write};
use std::num::NonZeroUsize;
use std::path::Path;

use anyhow::{Context, Result};
use chrono::{DateTime, TimeDelta, Utc};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};

use super::{PullRequest, Store, Week};
use crate::config::scoring::Settings;
use crate::github::GitHub;
use crate::progress;
use crate::scoring::{sample, search::CandidateSearch};

// Week readers only load .json entries. The writer holds the Scoring lock
// from loading or creating this checkpoint through Week publication.
const CHECKPOINT: &str = ".calibration";

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Selection {
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    seed: u64,
    sample_size: NonZeroUsize,
}

#[derive(Serialize, Deserialize)]
struct Acquisition<Searches> {
    #[serde(flatten)]
    selection: Selection,
    searches: Searches,
}

impl Acquisition<[CandidateSearch; 2]> {
    fn new(settings: &Settings, window_end: DateTime<Utc>) -> Self {
        let window_start = window_end - TimeDelta::days(7);
        Self {
            selection: Selection {
                window_start,
                window_end,
                seed: OsRng.next_u64(),
                sample_size: settings.sample_size,
            },
            searches: [
                CandidateSearch::new(&settings.owners, window_start, window_end),
                CandidateSearch::new(&settings.owners, DateTime::UNIX_EPOCH, window_end),
            ],
        }
    }
}

impl<Searches: Serialize> Acquisition<Searches> {
    fn save(&self, path: &Path, root: &Path) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }
}

impl Selection {
    fn draw(
        self,
        weekly: Vec<PullRequest>,
        historical: Vec<PullRequest>,
        mut eligible: impl FnMut(&PullRequest) -> Result<bool>,
    ) -> Result<Week> {
        let mut sample = sample::draw(weekly, self.sample_size.get(), self.seed, &mut eligible)?;
        for mut pr in sample::draw(historical, 20, self.seed, eligible)? {
            if let Some(existing) = sample.iter_mut().find(|existing| existing.url == pr.url) {
                existing.for_you = true;
            } else {
                pr.for_you = true;
                sample.push(pr);
            }
        }
        Ok(Week::new(
            self.window_start,
            self.window_end,
            self.seed,
            sample,
            true,
        ))
    }
}

impl Store {
    pub(in crate::scoring) fn calibrate(
        &self,
        github: &GitHub,
        settings: &Settings,
        end: DateTime<Utc>,
        eligible: impl FnMut(&PullRequest) -> Result<bool>,
    ) -> Result<Week> {
        let path = self.root.join(CHECKPOINT);
        let Acquisition {
            selection,
            searches,
        } = match fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).context("invalid Scoring calibration checkpoint")?
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.create_root()?;
                let acquisition = Acquisition::new(settings, end);
                acquisition
                    .save(&path, &self.root)
                    .context("could not save Scoring calibration checkpoint")?;
                acquisition
            }
            Err(error) => {
                return Err(error).context("could not read Scoring calibration checkpoint");
            }
        };
        let [weekly, historical] = CandidateSearch::run(github, searches, |searches| {
            Acquisition {
                selection,
                searches,
            }
            .save(&path, &self.root)
            .context("could not save Scoring calibration checkpoint")
        })?;
        selection.draw(weekly, historical, eligible)
    }

    pub(in crate::scoring) fn clear_calibration(&self) {
        // The published Week supersedes this checkpoint even if removal fails.
        if let Err(error) = fs::remove_file(self.root.join(CHECKPOINT))
            && error.kind() != ErrorKind::NotFound
        {
            progress::step(format_args!(
                "could not remove Scoring calibration checkpoint: {error}"
            ));
        }
    }
}
