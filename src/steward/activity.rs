//! Activity windows for Fleet checks and the checkpoints they can acknowledge.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use chrono::{NaiveDateTime, TimeDelta, Timelike};
use serde::{Deserialize, Serialize, Serializer};

use super::check::Section;
use super::memory::LAST_TICK;
use crate::config::UserConfig;
use crate::logs::ActivityLine;

mod routine;
#[cfg(test)]
mod tests;

pub(super) const TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
const LEGACY_PEERS: &str = "machine-activity.json";

/// The checkpoint fields of a completed tick. An absent peer map still
/// permits legacy import. A present map is authoritative even when empty.
#[derive(Debug, Default, Deserialize, Serialize)]
pub(super) struct Checkpoints {
    pub activity_after: Option<NaiveDateTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    machine_activity: Option<BTreeMap<String, PeerCheckpoint>>,
}

#[derive(Debug, Deserialize, Serialize)]
struct PeerCheckpoint {
    address: String,
    through: NaiveDateTime,
}

impl Checkpoints {
    /// Called only for a configured Fleet. Keep the old file as an import source.
    pub fn import_peers(&mut self, directory: &Path) -> Result<()> {
        if self.machine_activity.is_none() {
            let path = directory.join(LEGACY_PEERS);
            match fs::read(&path) {
                Ok(bytes) => {
                    self.machine_activity = Some(
                        serde_json::from_slice(&bytes).context("invalid Fleet Activity cursors")?,
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("could not read Fleet Activity cursors"),
            }
        }
        Ok(())
    }

    pub fn peer_since(&self, name: &str, address: &str) -> Option<NaiveDateTime> {
        self.machine_activity
            .as_ref()?
            .get(name)
            .filter(|checkpoint| checkpoint.address == address)
            .map(|checkpoint| checkpoint.through)
    }

    /// Record the proposed checkpoint from an admitted Console answer.
    pub fn acknowledge_peer(
        &mut self,
        name: &str,
        address: &str,
        through: NaiveDateTime,
        section: &Section<Vec<ActivityLine>>,
    ) {
        if let Some(through) = acknowledged_through(through, section) {
            self.machine_activity.get_or_insert_default().insert(
                name.to_owned(),
                PeerCheckpoint {
                    address: address.to_owned(),
                    through,
                },
            );
        }
    }
}

/// A read of one machine's Activity log. The lower end is exclusive and
/// the upper end is inclusive. The open second belongs to the next check.
pub(super) struct Read {
    pub since: NaiveDateTime,
    pub through: NaiveDateTime,
    pub section: Section<Vec<ActivityLine>>,
    pub left_out: usize,
    used_saved_cutoff: bool,
}

impl Read {
    /// An unread saved cutoff leaves the Activity section unread too.
    pub fn at(
        config: &UserConfig,
        saved: Result<Option<NaiveDateTime>, &anyhow::Error>,
        sampled: NaiveDateTime,
    ) -> Self {
        let through = sampled.with_nanosecond(0).expect("whole second") - TimeDelta::seconds(1);
        let saved_in_window = saved.ok().flatten().filter(|saved| *saved <= through);
        let since = saved_in_window.unwrap_or(through - TimeDelta::hours(1));
        let (section, left_out) = match saved {
            Ok(_) => Section::of(crate::logs::activity_lines_between(
                &config.logs_dir,
                since,
                through,
            ))
            .retain(|line| {
                !routine::is_routine(&line.text) && !config.steward.ignores(&line.to_string())
            }),
            Err(error) => (
                Section::Unread {
                    reason: format!("{error:#}"),
                },
                0,
            ),
        };
        Self {
            since,
            through,
            section,
            left_out,
            used_saved_cutoff: saved_in_window.is_some(),
        }
    }

    pub fn acknowledged_through(&self) -> Option<NaiveDateTime> {
        acknowledged_through(self.through, &self.section)
    }
}

fn acknowledged_through(
    through: NaiveDateTime,
    section: &Section<Vec<ActivityLine>>,
) -> Option<NaiveDateTime> {
    section.is_read().then_some(through)
}

/// The local read also has to explain where its window started and what
/// checkpoint a completed tick should retain if Activity was unread.
pub(super) struct LocalRead {
    pub since: Option<Since>,
    pub section: Section<Vec<ActivityLine>>,
    pub left_out: usize,
    pub checkpoint: NaiveDateTime,
}

impl LocalRead {
    pub fn at(
        config: &UserConfig,
        directory: &Path,
        saved: Result<Option<NaiveDateTime>>,
        sampled: NaiveDateTime,
    ) -> Self {
        let saved = saved_since(directory, saved);
        let requested = saved
            .as_ref()
            .map(|saved| saved.as_ref().map(|since| since.at));
        let read = Read::at(config, requested, sampled);
        let checkpoint = read
            .acknowledged_through()
            .or(requested.ok().flatten())
            .unwrap_or(read.since);
        let since = saved.ok().map(|saved| match saved {
            Some(saved) if read.used_saved_cutoff => saved,
            saved => Since {
                at: read.since,
                last_tick: false,
                source: if saved.is_some() {
                    Source::Rollback
                } else {
                    Source::FirstRead
                },
            },
        });
        Self {
            since,
            section: read.section,
            left_out: read.left_out,
            checkpoint,
        }
    }
}

/// Where the local Activity section starts, in the version 1 check format.
#[derive(Debug, Serialize)]
pub(crate) struct Since {
    #[serde(serialize_with = "local_time")]
    at: NaiveDateTime,
    last_tick: bool,
    #[serde(skip)]
    source: Source,
}

#[derive(Debug)]
enum Source {
    Checkpoint,
    LastTick,
    FirstRead,
    Rollback,
}

impl Since {
    pub(super) fn text(&self) -> String {
        let at = self.at.format(TIME_FORMAT);
        match self.source {
            Source::Checkpoint => format!("since the Activity checkpoint at {at}"),
            Source::LastTick => format!("since the last tick at {at}"),
            Source::FirstRead => format!("since {at}, an hour ago: no tick has completed"),
            Source::Rollback => {
                format!("since {at}, an hour before the last closed second: clock moved back")
            }
        }
    }
}

fn local_time<S: Serializer>(time: &NaiveDateTime, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&time.format(TIME_FORMAT))
}

fn saved_since(
    directory: &Path,
    checkpoint: Result<Option<NaiveDateTime>>,
) -> Result<Option<Since>> {
    let completion_error = match checkpoint {
        Ok(Some(at)) => {
            return Ok(Some(Since {
                at,
                last_tick: true,
                source: Source::Checkpoint,
            }));
        }
        Ok(None) => None,
        Err(error) => Some(error),
    };
    let path = directory.join(LAST_TICK);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let at =
                NaiveDateTime::parse_from_str(text.trim(), TIME_FORMAT).with_context(|| {
                    format!(
                        "{} does not hold a YYYY-mm-dd HH:MM:SS time",
                        path.display()
                    )
                })?;
            Ok(Some(Since {
                at,
                last_tick: true,
                source: Source::LastTick,
            }))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            completion_error.map_or(Ok(None), Err)
        }
        Err(error) => Err(error).with_context(|| format!("can't read {}", path.display())),
    }
}
