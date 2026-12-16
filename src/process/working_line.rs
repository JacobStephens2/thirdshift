//! Keep a quiet, CPU-busy Session visible through ordinary Command log growth,
//! and end a Session whose logs and processes stay quiet for the Silence limit.

use std::fmt;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::{logs::owner, poll, progress};

use super::cpu::{Snapshot, Usage};
use super::tree;

#[derive(Clone, Copy)]
pub(crate) struct WorkingLogs<'a> {
    pub kind: &'a str,
    pub command: &'a Path,
    pub session: &'a Path,
    pub private: bool,
}

impl WorkingLogs<'_> {
    fn lengths(&self) -> Option<(u64, u64)> {
        Some((
            self.command.metadata().ok()?.len(),
            self.session.metadata().ok()?.len(),
        ))
    }
}

/// A session thirdshift ended at the Silence limit: neither log grew and
/// its processes used no CPU for `quiet`. Session routing treats it as a
/// Harness error.
///
/// As an error it names its processes by pid alone: it can reach a Recovery
/// comment and a failure commit on GitHub, and the session's agent chooses
/// its processes' names. [`Silenced::account`] names them too, for the
/// Command log and the Run notification.
#[derive(Debug)]
pub(crate) struct Silenced {
    kind: String,
    quiet: Duration,
    /// Each process of the session's tree still alive as it was ended,
    /// the Harness first, with its name.
    alive: Vec<(libc::pid_t, String)>,
}

impl Silenced {
    /// The ending with each process still alive named, as `name (pid N)`.
    pub(crate) fn account(&self) -> String {
        self.describe(|(pid, name)| format!("{name} (pid {pid})"))
    }

    fn describe(&self, process: impl Fn(&(libc::pid_t, String)) -> String) -> String {
        format!(
            "{}: ended the session at the Silence limit after {} quiet; still alive: {}",
            self.kind,
            progress::duration(self.quiet),
            if self.alive.is_empty() {
                "none".to_string()
            } else {
                self.alive
                    .iter()
                    .map(process)
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        )
    }
}

impl fmt::Display for Silenced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe(|(pid, _)| format!("pid {pid}")))
    }
}

impl std::error::Error for Silenced {}

pub(super) struct WorkingLine<'a> {
    logs: WorkingLogs<'a>,
    interval: Duration,
    silence_limit: Option<Duration>,
    next_sample: Instant,
    quiet_since: Instant,
    /// The last growth of either log, a working line included. `Instant`
    /// leaves out Suspended time, as Silent does.
    silent_since: Instant,
    lengths: Option<(u64, u64)>,
    cpu: Option<Snapshot>,
    usage: Usage,
}

impl<'a> WorkingLine<'a> {
    pub(super) fn new(logs: WorkingLogs<'a>) -> Self {
        let now = Instant::now();
        Self {
            logs,
            interval: poll::waiting_line_interval(),
            silence_limit: poll::silence_limit(),
            next_sample: now,
            quiet_since: now,
            silent_since: now,
            lengths: logs.lengths(),
            // A freshly spawned launcher's descendants start with zero CPU.
            cpu: Some(Snapshot::default()),
            usage: Usage::default(),
        }
    }

    /// Sample the live session whose Harness is `launcher`. Once it has
    /// been quiet for the Silence limit, say so, naming what is still alive.
    pub(super) fn observe(&mut self, launcher: u32) -> Option<Silenced> {
        let quiet = self.sample(Instant::now(), || Snapshot::read(launcher))?;
        let alive = tree::named(launcher)
            .into_iter()
            .map(|(pid, name)| {
                if self.logs.private || name.is_empty() {
                    (pid, "process".to_string())
                } else {
                    (pid, name)
                }
            })
            .collect();
        Some(Silenced {
            kind: self.logs.kind.to_string(),
            quiet,
            alive,
        })
    }

    /// Sample the logs and, between working lines, the session's CPU use;
    /// return how long the session has been quiet once that reaches the
    /// Silence limit.
    fn sample(
        &mut self,
        now: Instant,
        read_cpu: impl FnOnce() -> Option<Snapshot>,
    ) -> Option<Duration> {
        if now < self.next_sample {
            return None;
        }
        // Sample quiet trees between working lines so an exiting worker's
        // last observed command and CPU time are still available to the line.
        self.next_sample = now + (self.interval / 4).min(Duration::from_secs(1));
        let lengths = self.logs.lengths();
        if lengths != self.lengths {
            self.silent_since = now;
        }
        if lengths.is_none() || lengths != self.lengths {
            self.lengths = lengths;
            self.quiet_since = now;
            self.cpu = None;
            self.usage = Usage::default();
            return self.silenced(now);
        }

        let current = read_cpu();
        if let (Some(previous), Some(current)) = (&self.cpu, &current) {
            self.usage.add_sample(previous, current);
        } else if current.is_none() {
            self.usage = Usage::default();
        }
        self.cpu = current;
        let elapsed = now.duration_since(self.quiet_since);
        if elapsed >= self.interval {
            self.quiet_since = now;
            let usage = std::mem::take(&mut self.usage);
            if self.append(usage, elapsed) {
                self.silent_since = now;
            }
        }
        self.silenced(now)
    }

    fn silenced(&self, now: Instant) -> Option<Duration> {
        let quiet = now.duration_since(self.silent_since);
        self.silence_limit.filter(|limit| quiet >= *limit)?;
        Some(quiet)
    }

    /// Write a working line if the session's processes used at least a
    /// CPU second, and say whether it was written.
    fn append(&mut self, usage: Usage, elapsed: Duration) -> bool {
        let seconds = usage.milliseconds / 1_000;
        if seconds == 0 {
            return false;
        }
        let subject = match usage.busiest() {
            Some((pid, name, others)) => {
                let name = if self.logs.private || name.is_empty() {
                    "child process"
                } else {
                    name
                };
                let mut subject = format!("{name} (pid {pid})");
                if others > 0 {
                    subject.push_str(&format!(" and {others} more"));
                }
                subject
            }
            None => "session descendants".into(),
        };
        let line = progress::stamped(format_args!(
            "{}: still working: {subject} used {seconds} CPU s in the last {}",
            self.logs.kind,
            progress::duration(elapsed)
        ));
        if matches!(
            owner::append_working_line(self.logs.command, &line, || self.logs.lengths()
                == self.lengths),
            Ok(true)
        ) {
            self.lengths = self.logs.lengths();
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File, OpenOptions};
    use std::io::Write;

    use super::*;

    #[test]
    fn growth_in_either_log_suppresses_working_lines() {
        let directory = tempfile::tempdir().unwrap();
        let command = directory.path().join("command.log");
        let session = directory.path().join("session.logs.jsonl");
        File::create(&command).unwrap();
        File::create(&session).unwrap();
        let mut line = WorkingLine::new(WorkingLogs {
            kind: "implement",
            command: &command,
            session: &session,
            private: false,
        });
        let mut now = line.quiet_since;
        for path in [&command, &session] {
            let mut log = OpenOptions::new().append(true).open(path).unwrap();
            for _ in 0..2 {
                writeln!(log, "ordinary growth").unwrap();
                now += line.interval;
                line.sample(now, || panic!("a growing log already shows working"));
            }
        }
        assert_eq!(
            fs::read_to_string(command).unwrap(),
            "ordinary growth\n".repeat(2)
        );
    }

    #[test]
    fn quiet_idle_logs_reach_the_silence_limit_and_growth_restarts_it() {
        let directory = tempfile::tempdir().unwrap();
        let command = directory.path().join("command.log");
        let session = directory.path().join("session.logs.jsonl");
        File::create(&command).unwrap();
        File::create(&session).unwrap();
        let mut line = WorkingLine::new(WorkingLogs {
            kind: "implement",
            command: &command,
            session: &session,
            private: false,
        });
        line.silence_limit = Some(line.interval * 3);
        let idle = || Some(Snapshot::default());
        let mut now = line.silent_since;
        for _ in 0..2 {
            now += line.interval;
            assert_eq!(line.sample(now, idle), None);
        }
        let mut log = OpenOptions::new().append(true).open(&session).unwrap();
        writeln!(log, "ordinary growth").unwrap();
        for _ in 0..3 {
            now += line.interval;
            assert_eq!(line.sample(now, idle), None);
        }
        now += line.interval;
        assert_eq!(line.sample(now, idle), Some(line.interval * 3));
        line.silence_limit = None;
        now += line.interval;
        assert_eq!(line.sample(now, idle), None);
    }
}
