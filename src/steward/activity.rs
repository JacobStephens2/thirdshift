//! Activity windows for Fleet checks: where each starts and ends, and what
//! it read through, for Fleet memory to advance its checkpoints.

use anyhow::Result;
use chrono::{NaiveDateTime, TimeDelta, Timelike};
use serde::{Serialize, Serializer};

use super::check::Section;
use super::memory::{Cutoff, Stored};
use crate::config::UserConfig;
use crate::logs::ActivityLine;

mod routine;
#[cfg(test)]
mod tests;

pub(super) const TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";

/// A read of one machine's Activity log. The lower end is exclusive and
/// the upper end is inclusive. The open second belongs to the next check.
pub(super) struct Read {
    pub since: NaiveDateTime,
    pub through: NaiveDateTime,
    pub section: Section<Vec<ActivityLine>>,
    pub left_out: usize,
    /// The saved cutoff this read was asked to start from, if one was read.
    saved: Option<NaiveDateTime>,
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
            saved: saved.ok().flatten(),
            used_saved_cutoff: saved_in_window.is_some(),
        }
    }

    /// Where this read ended, if it read the whole window, an empty one
    /// included.
    pub fn read_through(&self) -> Option<NaiveDateTime> {
        read_through(self.through, &self.section)
    }

    pub fn progress(&self) -> Progress {
        Progress {
            saved: self.saved,
            since: self.since,
            read_through: self.read_through(),
        }
    }
}

/// `through`, when `section` was read up to it.
pub(super) fn read_through(
    through: NaiveDateTime,
    section: &Section<Vec<ActivityLine>>,
) -> Option<NaiveDateTime> {
    section.is_read().then_some(through)
}

/// What one Activity read observed, as Fleet memory needs it to advance a
/// checkpoint: the saved cutoff it was asked to start from, the window's
/// effective start, and its end if it read through.
#[derive(Clone, Copy, Debug)]
pub(super) struct Progress {
    pub saved: Option<NaiveDateTime>,
    pub since: NaiveDateTime,
    pub read_through: Option<NaiveDateTime>,
}

/// The local read also explains where its window started.
pub(super) struct LocalRead {
    pub since: Option<Since>,
    pub section: Section<Vec<ActivityLine>>,
    pub left_out: usize,
    pub progress: Progress,
}

impl LocalRead {
    /// Read from Fleet memory's stored `cutoff`. One that can't be read
    /// leaves the section unread.
    pub fn at(
        config: &UserConfig,
        cutoff: Result<Option<Cutoff>, &anyhow::Error>,
        sampled: NaiveDateTime,
    ) -> Self {
        let read = Read::at(
            config,
            cutoff.map(|cutoff| cutoff.map(|cutoff| cutoff.at)),
            sampled,
        );
        let since = cutoff.ok().map(|cutoff| match cutoff {
            Some(cutoff) if read.used_saved_cutoff => Since {
                at: cutoff.at,
                last_tick: true,
                source: match cutoff.stored {
                    Stored::Checkpoint => Source::Checkpoint,
                    Stored::Mirror => Source::LastTick,
                },
            },
            cutoff => Since {
                at: read.since,
                last_tick: false,
                source: if cutoff.is_some() {
                    Source::Rollback
                } else {
                    Source::FirstRead
                },
            },
        });
        Self {
            since,
            progress: read.progress(),
            section: read.section,
            left_out: read.left_out,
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
