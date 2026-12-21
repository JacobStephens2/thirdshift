//! Whether this account's steward has missed three scheduled ticks in a
//! row, worked out when Needs you is read, so it doesn't depend on the
//! steward running. The crontab's `thirdshift steward` entries say when
//! ticks were due; Fleet memory's completion says when the last one
//! completed. A tick due while another ran was skipped, not missed; one
//! that failed was missed. Time the machine spent off or suspended counts
//! for nothing, and a new entry waits for three ticks of its own.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDateTime, TimeDelta, TimeZone, Timelike};
use serde::{Deserialize, Serialize};

use super::activity::TIME_FORMAT;
use super::memory::{CompletedTick, Completion};
use super::schedule::Schedule;
use crate::config::UserConfig;
use crate::cronjobs::{CommandKind, CronJob};
use crate::logs::status::generated::{MissedTicks, Row};

/// Ticks in a row that must pass without one completing before Needs you
/// shows the steward.
const MISSED_BEFORE_SHOWN: usize = 3;
/// How long after its minute a tick counts as due: long enough for cron to
/// start it and for its Command record to say it is live.
const GRACE: TimeDelta = TimeDelta::minutes(1);
/// How far ahead [`Facts::third_missed`] looks for the third due tick.
const HORIZON: TimeDelta = TimeDelta::days(400);
/// When this account's steward entries were first read, under the
/// machine's logs.
const ENTRIES_SEEN: &str = "steward-entries.json";
/// Overrides of the machine's boot time and suspended seconds, for tests
/// that can't choose when their machine started.
const BOOTED_AT_ENV: &str = "THIRDSHIFT_TEST_BOOTED_AT";
const SUSPENDED_ENV: &str = "THIRDSHIFT_TEST_SUSPENDED_SECONDS";

/// A time, with how long the machine had been suspended since it started
/// when it was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mark {
    pub at: DateTime<Local>,
    pub suspended_seconds: Option<u64>,
}

impl Mark {
    /// Now, on this machine.
    pub fn now() -> Self {
        Self::at(Local::now(), host_suspended())
    }

    /// `at`, when the machine had been suspended for `suspended` since it
    /// started.
    pub fn at(at: DateTime<Local>, suspended: Option<Duration>) -> Self {
        Self {
            at,
            suspended_seconds: suspended.map(|suspended| suspended.as_secs()),
        }
    }
}

/// What the machine says about its clock now.
#[derive(Debug, Clone, Copy)]
struct Host {
    booted: Option<DateTime<Local>>,
    suspended: Option<Duration>,
}

/// What is known about the steward's ticks when Needs you is read.
#[derive(Debug)]
struct Facts<'a> {
    schedules: &'a [(Schedule, Option<Mark>)],
    /// When the last completed tick started, from Fleet memory.
    last_tick: Option<NaiveDateTime>,
    /// When the last completed tick ended.
    ended: Option<Mark>,
    /// When the oldest live tick started.
    live: Option<DateTime<Local>>,
    host: Host,
}

impl Facts<'_> {
    /// When the third tick due without one completing passes its grace:
    /// Needs you shows the steward from then. `None` while nothing says
    /// when counting starts, or no third tick comes.
    fn third_missed(&self, now: DateTime<Local>) -> Option<DateTime<Local>> {
        // A tick due once a live one started was skipped, not missed, so
        // only those due before it count while it runs.
        let until = match self.live {
            Some(live) => floor_minute(live.naive_local()) - TimeDelta::minutes(1),
            None => (now + HORIZON).naive_local(),
        };
        // The first ticks of all the entries together are among each
        // entry's own first ones.
        let mut due = Vec::new();
        for (schedule, seen) in self.schedules {
            let Some(mut after) = self.counting_from(*seen) else {
                continue;
            };
            for _ in 0..MISSED_BEFORE_SHOWN {
                let Some(next) = schedule.next_after(after, until) else {
                    break;
                };
                due.push(next);
                after = next;
            }
        }
        due.sort();
        due.dedup();
        let third = Local
            .from_local_datetime(due.get(MISSED_BEFORE_SHOWN - 1)?)
            .earliest()?;
        Some(third + GRACE)
    }

    /// The local time after which a due tick counts as missed: the last
    /// completed tick, or when these entries were first read if later, moved
    /// on past any time the machine was off or suspended since then.
    fn counting_from(&self, seen: Option<Mark>) -> Option<NaiveDateTime> {
        let completed = match (self.ended, self.last_tick) {
            (Some(ended), Some(started)) if floor_minute(started) > ended.at.naive_local() => {
                local_mark(started)
            }
            (Some(ended), _) => Some(ended),
            // A tick starts a little after its minute: that minute's tick is
            // the one that completed, not one that was missed.
            (None, Some(started)) => local_mark(floor_minute(started)),
            (None, None) => None,
        };
        let mut from = [completed, seen]
            .into_iter()
            .flatten()
            .max_by_key(|mark| mark.at)?;
        if let Some(booted) = self.host.booted
            && booted > from.at
        {
            from = Mark {
                at: booted,
                suspended_seconds: Some(0),
            };
        }
        let suspended = match (self.host.suspended, from.suspended_seconds) {
            (Some(now), Some(then)) => now.saturating_sub(Duration::from_secs(then)),
            // With no reading then, all the suspension since boot may fall
            // after it.
            (Some(now), None) => now,
            (None, _) => Duration::ZERO,
        };
        Some((from.at + TimeDelta::from_std(suspended).ok()?).naive_local())
    }
}

fn floor_minute(time: NaiveDateTime) -> NaiveDateTime {
    time.with_second(0)
        .and_then(|time| time.with_nanosecond(0))
        .unwrap_or(time)
}

/// A local time with no suspension reading.
fn local_mark(time: NaiveDateTime) -> Option<Mark> {
    Some(Mark {
        at: Local.from_local_datetime(&time).earliest()?,
        suspended_seconds: None,
    })
}

/// Whether this account's steward has missed its ticks, decided once at a
/// capture time.
#[derive(Debug)]
pub(crate) enum Missed {
    /// Nothing says when counting starts, or no third tick comes.
    Quiet,
    /// Three ticks in a row have passed their grace without one completing.
    Due(Due),
    /// When the third tick will pass its grace if nothing else changes.
    Wake(DateTime<Local>),
}

/// What the Needs you row of a steward that has missed its ticks says.
#[derive(Debug)]
pub(crate) struct Due {
    /// The readable steward entries' schedules.
    schedule: String,
    /// When the last completed tick started.
    last_tick: Option<NaiveDateTime>,
    /// When counting started: the last completed tick, else the first read
    /// of the oldest entry.
    since: DateTime<Local>,
}

impl Missed {
    /// The Needs you row, while it is due.
    pub(crate) fn row(&self) -> Option<Row> {
        let Self::Due(due) = self else {
            return None;
        };
        Some(Row::missed_ticks(
            "steward:missed-ticks".into(),
            due.since.to_rfc3339(),
            MissedTicks {
                schedule: due.schedule.clone(),
                last_tick: due
                    .last_tick
                    .map(|started| started.format(TIME_FORMAT).to_string()),
            },
        ))
    }

    /// When the row will appear if nothing else changes.
    pub(crate) fn next_change(&self) -> Option<DateTime<Local>> {
        match self {
            Self::Wake(at) => Some(*at),
            Self::Quiet | Self::Due(_) => None,
        }
    }
}

/// Whether an observation records when it first saw new steward entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FirstSeen {
    /// Record them, so each gets three ticks of its own, and forget a
    /// record once no entry is left.
    Record,
    /// Write nothing: new entries count as seen at the capture time.
    ReadOnly,
}

/// The Cron jobs note on a steward entry whose schedule can't be read.
pub(crate) fn schedule_note(job: &CronJob) -> Option<String> {
    if !matches!(job.command_kind, Some(CommandKind::Steward)) {
        return None;
    }
    Schedule::parse(&job.schedule).err().map(|reason| {
        format!("thirdshift can't read this schedule ({reason}), so Needs you can't tell when this steward misses ticks")
    })
}

/// Read this account's steward entries and ticks at `now`. `live` is when
/// the oldest live steward tick on this account started.
pub(crate) fn observe(
    config: &UserConfig,
    live: Option<DateTime<Local>>,
    now: DateTime<Local>,
    first_seen: FirstSeen,
) -> Missed {
    let jobs: Vec<CronJob> = match crate::cronjobs::entries() {
        Ok(crontab) => crontab
            .into_iter()
            .map(|entry| entry.job)
            .filter(|job| matches!(job.command_kind, Some(CommandKind::Steward)))
            .collect(),
        Err(_) => return Missed::Quiet,
    };
    let seen_path = config
        .logs_dir
        .join(crate::logs::MACHINE)
        .join(ENTRIES_SEEN);
    if jobs.is_empty() {
        if first_seen == FirstSeen::Record {
            let _ = std::fs::remove_file(&seen_path);
        }
        return Missed::Quiet;
    }
    // One reading of the machine's clock serves both new entries' first
    // reads and the time it spent suspended since them.
    let host = Host {
        booted: host_booted(),
        suspended: host_suspended(),
    };
    let seen = seen(&seen_path, &jobs, Mark::at(now, host.suspended), first_seen);
    // An entry whose schedule can't be read adds no ticks to count. Its
    // ticks that complete still move the completion, so leaving it out can
    // only miss a row, never show a false one.
    let (schedules, readable): (Vec<_>, Vec<_>) = jobs
        .iter()
        .filter_map(|job| {
            let schedule = Schedule::parse(&job.schedule).ok()?;
            Some((
                (schedule, seen.get(&entry_key(job)).copied()),
                job.schedule.as_str(),
            ))
        })
        .unzip();
    if schedules.is_empty() {
        return Missed::Quiet;
    }
    let fleet = crate::config::home()
        .map(|home| super::fleet_directory(&home))
        .unwrap_or_default();
    let CompletedTick {
        started: last_tick,
        ended,
    } = Completion::read(&fleet).completed_tick();
    let facts = Facts {
        schedules: &schedules,
        last_tick,
        ended,
        live,
        host,
    };
    let Some(third) = facts.third_missed(now) else {
        return Missed::Quiet;
    };
    if third > now {
        return Missed::Wake(third);
    }
    let since = last_tick
        .and_then(|started| Local.from_local_datetime(&started).earliest())
        .or_else(|| {
            schedules
                .iter()
                .filter_map(|(_, seen)| seen.map(|mark| mark.at))
                .min()
        })
        .unwrap_or(now);
    Missed::Due(Due {
        schedule: readable.join("; "),
        last_tick,
        since,
    })
}

fn entry_key(job: &CronJob) -> String {
    format!("{} {}", job.schedule, job.command)
}

/// Keep each unchanged entry's first read; a new entry is first read at
/// `fresh`. Older records used one time for all entries, which is the first
/// read of each entry they contain.
fn seen(
    path: &Path,
    jobs: &[CronJob],
    fresh: Mark,
    first_seen: FirstSeen,
) -> BTreeMap<String, Mark> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        PerEntry(BTreeMap<String, Mark>),
        Legacy { entries: Vec<String>, seen: Mark },
    }
    let previous = match read_json(path) {
        Some(Saved::PerEntry(entries)) => entries,
        Some(Saved::Legacy { entries, seen }) => {
            entries.into_iter().map(|entry| (entry, seen)).collect()
        }
        None => BTreeMap::new(),
    };
    let current: BTreeMap<_, _> = jobs
        .iter()
        .map(entry_key)
        .map(|entry| {
            let seen = previous.get(&entry).copied().unwrap_or(fresh);
            (entry, seen)
        })
        .collect();
    if first_seen == FirstSeen::Record
        && previous != current
        && let Some(directory) = path.parent()
        && std::fs::create_dir_all(directory).is_ok()
        && let Ok(text) = serde_json::to_string(&current)
    {
        let _ = super::memory::replace(path, &text);
    }
    current
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn host_booted() -> Option<DateTime<Local>> {
    if let Ok(booted) = std::env::var(BOOTED_AT_ENV) {
        return DateTime::parse_from_rfc3339(&booted)
            .ok()
            .map(|booted| booted.with_timezone(&Local));
    }
    crate::host::booted()
        .ok()
        .map(|booted| booted.with_timezone(&Local))
}

fn host_suspended() -> Option<Duration> {
    if let Ok(seconds) = std::env::var(SUSPENDED_ENV) {
        return seconds.parse().ok().map(Duration::from_secs);
    }
    crate::host::suspended()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Local> {
        Local
            .from_local_datetime(&NaiveDateTime::parse_from_str(text, TIME_FORMAT).unwrap())
            .unwrap()
    }

    fn mark(text: &str, suspended_seconds: u64) -> Mark {
        Mark {
            at: at(text),
            suspended_seconds: Some(suspended_seconds),
        }
    }

    fn entry(text: &str) -> (Schedule, Option<Mark>) {
        (
            Schedule::parse(text).unwrap(),
            Some(mark("2026-12-01 08:00:00", 0)),
        )
    }

    const HOURLY: &str = "0 * * * *";

    /// An hourly steward whose last tick started at ten and ended a minute
    /// later, on a machine up since the day before that never slept.
    fn hourly(schedules: &[(Schedule, Option<Mark>)]) -> Facts<'_> {
        Facts {
            schedules,
            last_tick: Some(at("2026-12-15 10:00:04").naive_local()),
            ended: Some(mark("2026-12-15 10:01:10", 0)),
            live: None,
            host: Host {
                booted: Some(at("2026-12-14 09:00:00")),
                suspended: Some(Duration::ZERO),
            },
        }
    }

    fn shown(facts: &Facts, now: &str) -> bool {
        facts
            .third_missed(at(now))
            .is_some_and(|third| third <= at(now))
    }

    #[test]
    fn three_hourly_ticks_without_one_completing_show_the_steward() {
        let schedules = [entry(HOURLY)];
        let facts = hourly(&schedules);
        assert_eq!(
            facts.third_missed(at("2026-12-15 12:30:00")),
            Some(at("2026-12-15 13:01:00"))
        );
        assert!(
            !shown(&facts, "2026-12-15 13:00:30"),
            "a tick at one may still be starting"
        );
        assert!(shown(&facts, "2026-12-15 13:01:00"));
    }

    #[test]
    fn a_tick_that_completes_starts_the_count_again() {
        let schedules = [entry(HOURLY)];
        let mut facts = hourly(&schedules);
        facts.last_tick = Some(at("2026-12-15 13:00:02").naive_local());
        facts.ended = Some(mark("2026-12-15 13:02:00", 0));
        assert!(!shown(&facts, "2026-12-15 13:05:00"));
        assert!(shown(&facts, "2026-12-15 16:01:00"));
    }

    #[test]
    fn a_new_entry_waits_for_three_ticks_of_its_own() {
        let schedules = [(
            Schedule::parse(HOURLY).unwrap(),
            Some(mark("2026-12-15 12:20:00", 0)),
        )];
        let mut facts = hourly(&schedules);
        assert!(!shown(&facts, "2026-12-15 14:30:00"));
        assert!(shown(&facts, "2026-12-15 15:01:00"));
        facts.last_tick = None;
        facts.ended = None;
        assert!(
            !shown(&facts, "2026-12-15 14:30:00"),
            "no tick ever completed"
        );
        assert!(shown(&facts, "2026-12-15 15:01:00"));
        let unseen = [(Schedule::parse(HOURLY).unwrap(), None)];
        facts.schedules = &unseen;
        assert_eq!(facts.third_missed(at("2026-12-16 00:00:00")), None);
    }

    #[test]
    fn ticks_skipped_while_one_runs_are_not_missed() {
        let schedules = [entry(HOURLY)];
        let mut facts = hourly(&schedules);
        // The eleven o'clock tick is still running at three.
        facts.live = Some(at("2026-12-15 11:00:03"));
        assert!(!shown(&facts, "2026-12-15 15:30:00"));
        assert_eq!(facts.third_missed(at("2026-12-15 15:30:00")), None);
        // Once it completes, the ticks skipped while it ran aren't missed either.
        facts.live = None;
        facts.last_tick = Some(at("2026-12-15 11:00:03").naive_local());
        facts.ended = Some(mark("2026-12-15 15:10:00", 0));
        assert!(!shown(&facts, "2026-12-15 18:00:30"));
        assert!(shown(&facts, "2026-12-15 18:01:00"));
    }

    #[test]
    fn failed_ticks_count_as_missed() {
        let schedules = [entry(HOURLY)];
        let mut facts = hourly(&schedules);
        // Ticks at eleven and twelve failed; the one at one is running.
        facts.live = Some(at("2026-12-15 13:00:01"));
        assert!(!shown(&facts, "2026-12-15 13:30:00"));
        // The one at one failed too, and the one at two is running.
        facts.live = Some(at("2026-12-15 14:00:01"));
        assert!(shown(&facts, "2026-12-15 14:30:00"));
    }

    #[test]
    fn time_the_machine_was_off_or_suspended_does_not_count() {
        let schedules = [entry(HOURLY)];
        let mut facts = hourly(&schedules);
        // Off from some time after ten until half past two.
        facts.host.booted = Some(at("2026-12-15 14:30:00"));
        assert!(!shown(&facts, "2026-12-15 16:30:00"));
        assert!(shown(&facts, "2026-12-15 17:01:00"));
        // Up all along, but asleep for two hours of it.
        facts.host.booted = Some(at("2026-12-14 09:00:00"));
        facts.host.suspended = Some(Duration::from_secs(2 * 3600));
        assert!(!shown(&facts, "2026-12-15 14:30:00"));
        assert!(shown(&facts, "2026-12-15 15:02:00"));
        // Asleep since boot before the tick, only the sleep after it counts.
        facts.ended = Some(mark("2026-12-15 10:01:10", 3600));
        facts.host.suspended = Some(Duration::from_secs(3 * 3600));
        assert!(!shown(&facts, "2026-12-15 14:30:00"));
        assert!(shown(&facts, "2026-12-15 15:02:00"));
    }

    #[test]
    fn every_steward_entry_schedules_ticks() {
        let schedules = [entry("0 0 * * *"), entry("30 10-11 * * *")];
        let facts = hourly(&schedules);
        // 10:30 and 11:30, then midnight.
        assert!(!shown(&facts, "2026-12-15 23:59:00"));
        assert!(shown(&facts, "2026-12-16 00:01:00"));
    }

    #[test]
    fn only_steward_entries_with_an_unreadable_schedule_have_a_note() {
        let job = |schedule: &str, kind| CronJob {
            schedule: schedule.into(),
            command: "thirdshift steward".into(),
            repository: None,
            command_kind: kind,
            schedule_note: None,
        };
        assert_eq!(
            schedule_note(&job("@reboot", Some(CommandKind::Steward))).as_deref(),
            Some(
                "thirdshift can't read this schedule (it runs only when the machine starts), \
                 so Needs you can't tell when this steward misses ticks"
            )
        );
        assert_eq!(
            schedule_note(&job(HOURLY, Some(CommandKind::Steward))),
            None
        );
        assert_eq!(
            schedule_note(&job("@reboot", Some(CommandKind::Pickup))),
            None
        );
    }
}
