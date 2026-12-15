//! Candidate acquisition stays private until the first Week is published.
use std::fs;
use std::io::{ErrorKind, Write};
use std::num::NonZeroUsize;
use std::path::Path;

use anyhow::{Context, Result};
use chrono::{DateTime, TimeDelta, Utc};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};

use super::{Store, Week};
use crate::config::scoring::Settings;
use crate::github::{GitHub, scoring::CandidateSearch};
use crate::scoring::sample;

// Week readers only load .json entries. The writer holds the Scoring lock
// from loading or creating this checkpoint through Week publication.
const CHECKPOINT: &str = ".calibration";

#[derive(Serialize, Deserialize)]
struct Acquisition {
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    seed: u64,
    sample_size: NonZeroUsize,
    weekly: CandidateSearch,
    historical: CandidateSearch,
}

impl Acquisition {
    fn new(settings: &Settings, window_end: DateTime<Utc>) -> Self {
        let window_start = window_end - TimeDelta::days(7);
        Self {
            window_start,
            window_end,
            seed: OsRng.next_u64(),
            sample_size: settings.sample_size,
            weekly: CandidateSearch::new(&settings.owners, window_start, window_end),
            historical: CandidateSearch::new(&settings.owners, DateTime::UNIX_EPOCH, window_end),
        }
    }

    fn save(&self, path: &Path, root: &Path) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    fn draw(self) -> Week {
        let mut sample = sample::draw(
            self.weekly.into_candidates(),
            self.sample_size.get(),
            self.seed,
        );
        for mut pr in sample::draw(self.historical.into_candidates(), 20, self.seed) {
            if let Some(existing) = sample.iter_mut().find(|existing| existing.url == pr.url) {
                existing.for_you = true;
            } else {
                pr.for_you = true;
                sample.push(pr);
            }
        }
        Week::new(self.window_start, self.window_end, self.seed, sample, true)
    }
}

impl Store {
    pub(in crate::scoring) fn calibrate(
        &self,
        github: &GitHub,
        settings: &Settings,
        end: DateTime<Utc>,
    ) -> Result<Week> {
        let path = self.root.join(CHECKPOINT);
        let save = |acquisition: &Acquisition| {
            acquisition
                .save(&path, &self.root)
                .context("could not save Scoring calibration checkpoint")
        };
        let mut acquisition = match fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).context("invalid Scoring calibration checkpoint")?
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.create_root()?;
                let acquisition = Acquisition::new(settings, end);
                save(&acquisition)?;
                acquisition
            }
            Err(error) => {
                return Err(error).context("could not read Scoring calibration checkpoint");
            }
        };
        while acquisition.weekly.advance(github)? {
            save(&acquisition)?;
        }
        while acquisition.historical.advance(github)? {
            save(&acquisition)?;
        }
        Ok(acquisition.draw())
    }

    pub(in crate::scoring) fn clear_calibration(&self) -> Result<()> {
        match fs::remove_file(self.root.join(CHECKPOINT)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("could not remove Scoring calibration checkpoint"),
        }
    }
}
