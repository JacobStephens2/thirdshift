//! What a steward remembers between ticks, in its fleet directory:
//! `fleet.md`, the standing facts; `open.md`, the open threads;
//! `notes/<date>.md`, one line per tick; `last-tick`, when the last
//! completed tick started; and `last-tick-ended`, its completion checkpoint.
//! thirdshift writes these once the tick's output is valid.

use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Local, NaiveDateTime, TimeDelta};
use serde::{Deserialize, Serialize};

use super::activity::{Checkpoints, TIME_FORMAT};
use super::missed::Mark;
use super::output::Output;

pub(super) const FLEET: &str = "fleet.md";
pub(super) const OPEN: &str = "open.md";
pub(super) const NOTES: &str = "notes";
/// The last completed tick's start, mirrored in plain text for older readers.
pub(super) const LAST_TICK: &str = "last-tick";
/// When the last completed tick ended, with how long the machine had been
/// suspended by then, beside `last-tick`.
pub(super) const TICK_ENDED: &str = "last-tick-ended";
/// The days of notes a tick reads: today and the six before it.
const NOTE_DAYS: i64 = 7;

/// The completed tick and its Activity checkpoints, published together.
/// Older files held only the end mark, with the start in `last-tick`.
#[derive(Deserialize, Serialize)]
pub(super) struct Completion {
    #[serde(flatten)]
    pub ended: Mark,
    pub started: Option<NaiveDateTime>,
    #[serde(flatten)]
    pub checkpoints: Checkpoints,
}

impl Completion {
    pub fn read(fleet: &Path) -> Result<Option<Self>> {
        let path = fleet.join(TICK_ENDED);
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
}

/// The fleet directory a tick reads and writes.
pub(crate) struct Memory {
    directory: PathBuf,
}

impl Memory {
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    /// Hold the tick lock: `None` when another tick holds it.
    pub(crate) fn lock(&self) -> Result<Option<File>> {
        fs::create_dir_all(&self.directory)
            .with_context(|| format!("could not create {}", self.directory.display()))?;
        let path = self.directory.join("tick.lock");
        let file =
            File::create(&path).with_context(|| format!("could not open {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => {
                Err(error).with_context(|| format!("could not lock {}", path.display()))
            }
        }
    }

    /// The fleet directory.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Whether `fleet.md` exists. Without it, this is a first tick.
    pub fn has_fleet(&self) -> Result<bool> {
        let path = self.directory.join(FLEET);
        path.try_exists()
            .with_context(|| format!("could not read {}", path.display()))
    }

    /// Copy what the session reads into `workspace`: `fleet.md` and
    /// `open.md` if there are any, and the notes of the last seven days.
    pub fn copy_into(&self, workspace: &Path, now: DateTime<Local>) -> Result<()> {
        for name in [FLEET, OPEN] {
            if let Some(text) = read_if_present(&self.directory.join(name))? {
                fs::write(workspace.join(name), text)?;
            }
        }
        let notes = workspace.join(NOTES);
        fs::create_dir_all(&notes)?;
        for day in 0..NOTE_DAYS {
            let name = note_name(now - TimeDelta::days(day));
            if let Some(text) = read_if_present(&self.directory.join(NOTES).join(&name))? {
                fs::write(notes.join(name), text)?;
            }
        }
        Ok(())
    }

    /// Write what a valid tick returned: back up `fleet.md` and replace it
    /// if the tick changed it, rewrite `open.md`, add the tick's note line
    /// with what came of each action under it. Returns the backup's path,
    /// if it made one.
    pub fn write(
        &self,
        output: &Output,
        actions: &[String],
        started: DateTime<Local>,
    ) -> Result<Option<PathBuf>> {
        let mut backup = None;
        if let Some(fleet) = &output.fleet {
            let path = self.directory.join(FLEET);
            let existing = read_if_present(&path)?;
            if existing.as_deref() != Some(fleet.as_str()) {
                if let Some(existing) = existing {
                    backup = Some(self.back_up(&existing, started)?);
                }
                replace(&path, fleet)?;
            }
        }
        replace(&self.directory.join(OPEN), &output.open)?;
        let notes = self.directory.join(NOTES);
        fs::create_dir_all(&notes)
            .with_context(|| format!("could not create {}", notes.display()))?;
        let note = notes.join(note_name(started));
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&note)
            .and_then(|mut file| {
                let mut lines = format!("- {} {}\n", started.format("%H:%M:%S"), output.note);
                for action in actions {
                    lines.push_str(&format!("  - {}\n", crate::cronjobs::report_line(action)));
                }
                file.write_all(lines.as_bytes())
            })
            .with_context(|| format!("could not add the tick's note to {}", note.display()))?;
        Ok(backup)
    }

    /// Publish both checkpoints and completion after saving memory and questions.
    pub(super) fn complete(
        &self,
        started: DateTime<Local>,
        checkpoints: Checkpoints,
    ) -> Result<()> {
        replace(
            &self.directory.join(TICK_ENDED),
            &serde_json::to_string(&Completion {
                ended: Mark::now(),
                started: Some(started.naive_local()),
                checkpoints,
            })?,
        )?;
        // Keep the plain-text start for readers from before Completion.
        if let Err(error) = replace(
            &self.directory.join(LAST_TICK),
            &format!("{}\n", started.format(TIME_FORMAT)),
        ) {
            crate::progress::step(format_args!("warning: {error:#}"));
        }
        Ok(())
    }

    /// Save `existing`, `fleet.md` as it was, beside it before a change.
    fn back_up(&self, existing: &str, started: DateTime<Local>) -> Result<PathBuf> {
        let stamp = started.format("%Y%m%dT%H%M%S");
        for attempt in 0.. {
            let name = match attempt {
                0 => format!("{FLEET}.bak-{stamp}"),
                n => format!("{FLEET}.bak-{stamp}-{n}"),
            };
            let path = self.directory.join(name);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    file.write_all(existing.as_bytes())
                        .and_then(|()| file.sync_all())
                        .with_context(|| {
                            format!("could not back up {FLEET} to {}", path.display())
                        })?;
                    return Ok(path);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("could not back up {FLEET} to {}", path.display())
                    });
                }
            }
        }
        unreachable!("the backup names run out")
    }
}

/// `notes/<YYYY-mm-dd>.md` for the local day of `at`.
fn note_name(at: DateTime<Local>) -> String {
    format!("{}.md", at.format("%Y-%m-%d"))
}

fn read_if_present(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
    }
}

/// Replace `path` with `text` atomically, so a reader never sees half of it.
pub(super) fn replace(path: &Path, text: &str) -> Result<()> {
    let directory = path.parent().context("a fleet file has no directory")?;
    let mut file = tempfile::NamedTempFile::new_in(directory)
        .with_context(|| format!("could not write {}", path.display()))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.as_file().sync_all())
        .with_context(|| format!("could not write {}", path.display()))?;
    file.persist(path)
        .with_context(|| format!("could not write {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn output(fleet: Option<&str>) -> Output {
        Output {
            note: "Quiet tick.".into(),
            open: "# Open\n".into(),
            fleet: fleet.map(str::to_owned),
            actions: Vec::new(),
            questions: Vec::new(),
        }
    }

    #[test]
    fn a_change_to_fleet_md_backs_it_up_first() {
        let directory = tempfile::tempdir().unwrap();
        let memory = Memory::new(directory.path().to_owned());
        let started = Local.with_ymd_and_hms(2026, 12, 15, 10, 0, 0).unwrap();
        fs::write(directory.path().join(FLEET), "old facts\n").unwrap();
        let backup = memory
            .write(&output(Some("new facts\n")), &[], started)
            .unwrap();
        let backup = backup.expect("a backup");
        assert_eq!(fs::read_to_string(backup).unwrap(), "old facts\n");
        assert_eq!(
            fs::read_to_string(directory.path().join(FLEET)).unwrap(),
            "new facts\n"
        );
        let written = Local::now();
        assert_eq!(
            memory
                .write(
                    &output(Some("new facts\n")),
                    &["Done: dismiss x: dismissed (Merged.)".into()],
                    started
                )
                .unwrap(),
            None,
            "an unchanged fleet.md needs no backup"
        );
        assert_eq!(
            fs::read_to_string(directory.path().join("notes/2026-12-15.md")).unwrap(),
            "- 10:00:00 Quiet tick.\n- 10:00:00 Quiet tick.\n  - Done: dismiss x: dismissed (Merged.)\n"
        );
        memory.complete(started, Checkpoints::default()).unwrap();
        assert_eq!(
            fs::read_to_string(directory.path().join(LAST_TICK)).unwrap(),
            "2026-12-15 10:00:00\n"
        );
        let ended: Mark =
            serde_json::from_slice(&fs::read(directory.path().join(TICK_ENDED)).unwrap()).unwrap();
        assert!(
            ended.at >= written,
            "the second write's end, not the first's"
        );
    }

    #[test]
    fn a_tick_reads_only_the_last_seven_days_of_notes() {
        let directory = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let notes = directory.path().join(NOTES);
        fs::create_dir_all(&notes).unwrap();
        for day in ["2026-12-15", "2026-12-09", "2026-12-08"] {
            fs::write(notes.join(format!("{day}.md")), day).unwrap();
        }
        let now = Local.with_ymd_and_hms(2026, 12, 15, 10, 0, 0).unwrap();
        Memory::new(directory.path().to_owned())
            .copy_into(workspace.path(), now)
            .unwrap();
        let mut copied: Vec<_> = fs::read_dir(workspace.path().join(NOTES))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        copied.sort();
        assert_eq!(copied, ["2026-12-09.md", "2026-12-15.md"]);
    }
}
