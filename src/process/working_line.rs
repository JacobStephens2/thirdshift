//! Keep a quiet, CPU-busy Session visible through ordinary Command log growth.

use std::path::Path;
use std::time::Instant;

use crate::{poll::WaitingLine, progress};

use super::cpu::Snapshot;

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

pub(super) struct WorkingLine<'a> {
    logs: WorkingLogs<'a>,
    waiting: WaitingLine<()>,
    last_check: Instant,
    lengths: Option<(u64, u64)>,
    cpu: Option<Snapshot>,
}

impl<'a> WorkingLine<'a> {
    pub(super) fn new(logs: WorkingLogs<'a>) -> Self {
        Self {
            logs,
            waiting: WaitingLine::already_reported(()),
            last_check: Instant::now(),
            lengths: logs.lengths(),
            // Every descendant of this freshly spawned launcher starts with
            // zero CPU time. No process-table scan is needed at launch.
            cpu: Some(Snapshot::default()),
        }
    }

    pub(super) fn observe(&mut self, launcher: u32) {
        if !self.waiting.should_report(()) {
            return;
        }
        let elapsed = self.last_check.elapsed();
        self.last_check = Instant::now();
        let previous = std::mem::replace(&mut self.cpu, Snapshot::read(launcher));
        let lengths = self.logs.lengths();
        let quiet = lengths.is_some() && lengths == self.lengths;
        self.lengths = lengths;
        if !quiet {
            return;
        }
        let (Some(current), Some(previous)) = (&self.cpu, previous) else {
            return;
        };
        let usage = current.used_since(&previous);
        let seconds = usage.milliseconds / 1_000;
        if seconds == 0 {
            return;
        }
        let subject = match usage.busiest {
            Some((pid, name)) => {
                let name = if self.logs.private || name.is_empty() {
                    "child process"
                } else {
                    name
                };
                let mut subject = format!("{name} (pid {pid})");
                if usage.active > 1 {
                    subject.push_str(&format!(" and {} more", usage.active - 1));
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
        if let Ok(mut log) = std::fs::OpenOptions::new()
            .append(true)
            .open(self.logs.command)
        {
            let _ = crate::logs::owner::write_line(&mut log, &line);
            self.lengths = self.logs.lengths();
        }
    }
}
