//! A Steward tick's completion: how it is read, advanced and published.
//!
//! Three formats hold it. `last-tick-ended` is the completion record: when
//! the last completed tick started and ended, with its suspension mark and
//! every Activity checkpoint. Older records held only the end mark. The
//! plain-text `last-tick` mirrors the start for readers from before the
//! record. `machine-activity.json` is the legacy paired Activity map, an
//! import source while the record has no map of its own.
//!
//! Readers learn the files and their compatibility only here; the record's
//! end mark is Missed ticks' [`Mark`] and the mirror holds a time in the
//! check's [`TIME_FORMAT`]. A Fleet check reads its Activity
//! cutoffs and Missed ticks reads completed tick times, each from a
//! read-only [`Completion`]. A scheduled tick also gets a [`Pending`]
//! completion, advances it with what its Fleet check read, and publishes it
//! once the tick's other writes succeed.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Local, NaiveDateTime};
use serde::{Deserialize, Serialize};

use super::replace;
use crate::steward::activity::{Progress, TIME_FORMAT};
use crate::steward::missed::Mark;

/// The last completed tick's start, mirrored in plain text for older readers.
const LAST_TICK: &str = "last-tick";
/// The completion record, beside `last-tick`.
const TICK_ENDED: &str = "last-tick-ended";
/// Paired Activity checkpoints from before the completion record held them.
const LEGACY_PEERS: &str = "machine-activity.json";

/// `last-tick-ended` as decoded. An absent peer map still permits legacy
/// import. A present map is authoritative even when empty.
#[derive(Deserialize, Serialize)]
struct Record {
    #[serde(flatten)]
    ended: Mark,
    started: Option<NaiveDateTime>,
    activity_after: Option<NaiveDateTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    machine_activity: Option<PeerMap>,
}

type PeerMap = BTreeMap<String, PeerCheckpoint>;

#[derive(Clone, Debug, Deserialize, Serialize)]
struct PeerCheckpoint {
    address: String,
    through: NaiveDateTime,
}

/// The fleet directory's completion, decoded once and only read.
pub(in crate::steward) struct Completion {
    directory: PathBuf,
    /// A record that can't be read or decoded keeps its error, for the
    /// projections that consult it.
    record: Result<Option<Record>>,
}

impl Completion {
    /// A standalone read: a damaged record is reported where it is consulted.
    pub fn read(directory: &Path) -> Self {
        Self {
            directory: directory.to_owned(),
            record: read_record(directory),
        }
    }

    /// A scheduled tick's read, under its lock: one that can't read or
    /// decode the record fails before its session, keeping the checkpoints
    /// the record holds.
    pub fn for_tick(directory: &Path) -> Result<(Self, Pending)> {
        let record = read_record(directory)?;
        let pending = Pending {
            directory: directory.to_owned(),
            activity_after: record.as_ref().and_then(|record| record.activity_after),
            machine_activity: record
                .as_ref()
                .and_then(|record| record.machine_activity.clone()),
        };
        let completion = Self {
            directory: directory.to_owned(),
            record: Ok(record),
        };
        Ok((completion, pending))
    }

    /// Where this machine's Activity window starts: the stored local
    /// cutoff, then the `last-tick` mirror. `None` when neither exists.
    /// A record that can't be read falls back to a valid mirror; without
    /// one, its error leaves local Activity unread. A bad mirror matters
    /// only when consulted.
    pub fn activity_cutoff(&self) -> Result<Option<Cutoff>> {
        if let Ok(Some(Record {
            activity_after: Some(at),
            ..
        })) = &self.record
        {
            return Ok(Some(Cutoff {
                at: *at,
                stored: Stored::Checkpoint,
            }));
        }
        match read_mirror(&self.directory)? {
            Some(at) => Ok(Some(Cutoff {
                at,
                stored: Stored::Mirror,
            })),
            None => match &self.record {
                Ok(_) => Ok(None),
                Err(error) => Err(anyhow!("{error:#}")),
            },
        }
    }

    /// When the last completed tick started and ended, best effort: the
    /// record's start, then the mirror, and the record's end mark when it
    /// decodes. A completion start never stands in for an Activity cutoff.
    pub fn completed_tick(&self) -> CompletedTick {
        let record = self.record.as_ref().ok().and_then(Option::as_ref);
        CompletedTick {
            started: record
                .and_then(|record| record.started)
                .or_else(|| read_mirror(&self.directory).ok().flatten()),
            ended: record.map(|record| record.ended),
        }
    }

    /// The paired Activity cutoffs, for a configured Fleet only. Without a
    /// map in the record, the legacy map is imported if there is one.
    pub fn peer_cutoffs(&self) -> Result<PeerCutoffs> {
        let loaded = match &self.record {
            Ok(Some(record)) => record.machine_activity.clone(),
            _ => None,
        };
        if loaded.is_some() {
            return Ok(PeerCutoffs { map: loaded });
        }
        let path = self.directory.join(LEGACY_PEERS);
        let map = match fs::read(&path) {
            Ok(bytes) => {
                Some(serde_json::from_slice(&bytes).context("invalid Fleet Activity cursors")?)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).context("could not read Fleet Activity cursors"),
        };
        Ok(PeerCutoffs { map })
    }
}

/// A stored start for this machine's Activity window.
#[derive(Clone, Copy, Debug)]
pub(in crate::steward) struct Cutoff {
    pub at: NaiveDateTime,
    pub stored: Stored,
}

/// Which file a [`Cutoff`] came from.
#[derive(Clone, Copy, Debug)]
pub(in crate::steward) enum Stored {
    /// The completion record's local Activity checkpoint.
    Checkpoint,
    /// The plain-text `last-tick` mirror of the last completed start.
    Mirror,
}

/// The last completed tick's times, as Missed ticks counts from them.
pub(in crate::steward) struct CompletedTick {
    pub started: Option<NaiveDateTime>,
    pub ended: Option<Mark>,
}

/// Each paired machine's Activity cutoff, matched by name and address.
pub(in crate::steward) struct PeerCutoffs {
    map: Option<PeerMap>,
}

impl PeerCutoffs {
    pub fn since(&self, name: &str, address: &str) -> Option<NaiveDateTime> {
        self.map
            .as_ref()?
            .get(name)
            .filter(|checkpoint| checkpoint.address == address)
            .map(|checkpoint| checkpoint.through)
    }
}

/// A paired machine's Activity, read through `through`.
pub(in crate::steward) struct PeerRead<'a> {
    pub name: &'a str,
    pub address: &'a str,
    pub through: NaiveDateTime,
}

/// The completion only a scheduled tick can publish, initialized from its
/// strict read and advanced by what its Fleet check read.
pub(in crate::steward) struct Pending {
    directory: PathBuf,
    activity_after: Option<NaiveDateTime>,
    machine_activity: Option<PeerMap>,
}

impl Pending {
    /// Advance local Activity to what `read` read through. An unread read
    /// keeps the saved cutoff it started from, even after the clock moved
    /// back, or pins the start of the hour it tried when it had none.
    pub fn advance_local(&mut self, read: Progress) {
        self.activity_after = Some(read.read_through.or(read.saved).unwrap_or(read.since));
    }

    /// Take a configured Fleet's cutoffs, imported or loaded, and advance
    /// each machine read through. Entries for unread or absent machines
    /// stay as they were.
    pub fn advance_peers<'a>(
        &mut self,
        cutoffs: PeerCutoffs,
        reads: impl IntoIterator<Item = PeerRead<'a>>,
    ) {
        self.machine_activity = cutoffs.map;
        for read in reads {
            self.machine_activity.get_or_insert_default().insert(
                read.name.to_owned(),
                PeerCheckpoint {
                    address: read.address.to_owned(),
                    through: read.through,
                },
            );
        }
    }

    /// Publish the completed tick that started at `started`, once its
    /// memory and questions are saved: the record, atomically replaced, is
    /// the single durable acknowledgement of Activity. The mirror follows;
    /// failing to write it only warns. A record that can't be replaced
    /// leaves the last one, and its mirror, for the next tick.
    pub fn publish(self, started: DateTime<Local>) -> Result<()> {
        let record = Record {
            ended: Mark::now(),
            started: Some(started.naive_local()),
            activity_after: self.activity_after,
            machine_activity: self.machine_activity,
        };
        replace(
            &self.directory.join(TICK_ENDED),
            &serde_json::to_string(&record)?,
        )?;
        if let Err(error) = replace(
            &self.directory.join(LAST_TICK),
            &format!("{}\n", started.format(TIME_FORMAT)),
        ) {
            crate::progress::step(format_args!("warning: {error:#}"));
        }
        Ok(())
    }
}

fn read_record(directory: &Path) -> Result<Option<Record>> {
    let path = directory.join(TICK_ENDED);
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("invalid completion in {}", path.display())),
        // A directory contains no completion and atomic replacement will
        // fail there. An unreadable file may hold checkpoints we must keep.
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::IsADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
    }
}

/// The `last-tick` mirror, `None` when it doesn't exist.
fn read_mirror(directory: &Path) -> Result<Option<NaiveDateTime>> {
    let path = directory.join(LAST_TICK);
    match fs::read_to_string(&path) {
        Ok(text) => NaiveDateTime::parse_from_str(text.trim(), TIME_FORMAT)
            .map(Some)
            .with_context(|| {
                format!(
                    "{} does not hold a YYYY-mm-dd HH:MM:SS time",
                    path.display()
                )
            }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("can't read {}", path.display())),
    }
}

#[cfg(test)]
mod tests;
