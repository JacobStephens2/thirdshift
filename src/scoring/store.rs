//! Retained Scoring samples keep their exact file identity across updates.
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;

use super::{PullRequest, Week, packet};
use crate::github::GitHub;
use crate::{config, interrupt, progress};

mod acquisition;
mod confirmed;
mod scores;
pub(crate) use confirmed::read_confirmed_origins;
pub(crate) use scores::{ScoreHistory, read_scores};

pub(super) struct Store {
    root: PathBuf,
}

/// Both full samples and narrow projections use the same chronological reader.
trait Windowed: DeserializeOwned {
    fn window_end(&self) -> DateTime<Utc>;
}

impl Windowed for Week {
    fn window_end(&self) -> DateTime<Utc> {
        self.window_end
    }
}

struct Checkpoint<T> {
    value: T,
    path: PathBuf,
}

impl Store {
    pub fn open() -> Result<Self> {
        Ok(Self::new(config::home()?.join(".thirdshift/evals/scoring")))
    }

    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn load(&self) -> Result<Vec<Retained>> {
        Ok(self
            .ordered::<Week>()?
            .into_iter()
            .map(|checkpoint| Retained {
                week: checkpoint.value,
                path: checkpoint.path,
            })
            .collect())
    }

    fn ordered<T: Windowed>(&self) -> Result<Vec<Checkpoint<T>>> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error).context("could not read Scoring checkpoints"),
        };
        let mut samples = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                let value: T =
                    serde_json::from_slice(&fs::read(&path).with_context(|| {
                        format!("can't read Scoring sample {}", path.display())
                    })?)
                    .with_context(|| format!("can't read Scoring sample {}", path.display()))?;
                samples.push(Checkpoint { value, path });
            }
        }
        samples.sort_by_key(|sample| sample.value.window_end());
        Ok(samples)
    }

    fn create_root(&self) -> Result<()> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)?;
        Ok(())
    }

    pub fn stage_packets(&self) -> Result<PacketStaging> {
        self.create_root()?;
        let directory = tempfile::Builder::new()
            .prefix("packets-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&self.root)?;
        Ok(PacketStaging { directory })
    }
}

/// Payload access never exposes the checkpoint name. Writers hold the existing
/// machine-wide Scoring lock across their operation, including each commit.
pub(super) struct Retained {
    pub week: Week,
    path: PathBuf,
}

impl Retained {
    pub fn into_week(self) -> Week {
        self.week
    }

    pub fn commit(&self) -> Result<()> {
        Ok(config::replace(
            &self.path,
            &serde_json::to_string_pretty(&self.week)?,
        )?)
    }

    pub fn packet(&self, index: usize) -> Result<PathBuf> {
        let packets = self
            .week
            .packets
            .as_ref()
            .context("unscored sample has no retained packets")?;
        let directory = self
            .path
            .parent()
            .context("Scoring sample has no parent")?
            .join(packets);
        Ok(packet_path(&directory, index))
    }
}

/// Dropping preparation or failing publication removes its private packets.
/// Only successful no-clobber sample publication transfers their ownership.
pub(super) struct PacketStaging {
    directory: tempfile::TempDir,
}

impl PacketStaging {
    pub fn path(&self) -> &Path {
        self.directory.path()
    }

    fn store_root(&self) -> Result<&Path> {
        self.path()
            .parent()
            .context("packet directory has no parent")
    }

    /// A completed packet takes the next position in the sample. Failed
    /// attempts stay outside the directory that the checkpoint will retain.
    pub fn prepare_packet(&self, github: &GitHub, pr: &PullRequest, index: usize) -> Result<bool> {
        interrupt::check()?;
        let staged = tempfile::Builder::new()
            .prefix(".scoring-packet-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(self.store_root()?)?;
        let result = packet::write(github, pr, staged.path());
        interrupt::check()?;
        let included = match result {
            Ok(included) => included,
            Err(error) if error.is::<crate::github::quota::wait::WaitCapExceeded>() => {
                return Err(error);
            }
            Err(error) => {
                progress::step(format_args!(
                    "skipping Scoring packet for {}: {error:#}",
                    pr.url
                ));
                if let Err(error) = staged.close() {
                    progress::step(format_args!(
                        "could not remove failed Scoring packet for {}: {error}",
                        pr.url
                    ));
                }
                return Ok(false);
            }
        };
        if !included {
            if let Err(error) = staged.close() {
                progress::step(format_args!(
                    "could not remove excluded Scoring packet for {}: {error}",
                    pr.url
                ));
            }
            return Ok(false);
        }
        fs::rename(staged.path(), packet_path(self.path(), index))?;
        Ok(true)
    }

    pub fn publish(self, mut week: Week) -> Result<Retained> {
        let root = self.store_root()?;
        week.packets = Some(
            self.path()
                .file_name()
                .context("packet directory has no name")?
                .to_string_lossy()
                .into_owned(),
        );
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer_pretty(&mut file, &week)?;
        file.flush()?;
        file.as_file().sync_all()?;
        interrupt::check()?;
        let stamp = week.window_end.format("%Y%m%dT%H%M%SZ");
        let path = root.join(format!("{stamp}.json"));
        // Same-second runs keep distinct samples; neither name may clobber.
        let path = if path.exists() {
            root.join(format!("{stamp}-{}.json", week.seed))
        } else {
            path
        };
        file.persist_noclobber(&path)?;
        let _ = self.directory.keep();
        Ok(Retained { week, path })
    }
}

fn packet_path(directory: &Path, index: usize) -> PathBuf {
    directory.join(index.to_string())
}

#[cfg(test)]
mod tests;
