//! The Steward questions still open on this machine, and their Needs you
//! rows. A completed tick replaces the open set with the questions it
//! returned, keeping when each one still open was first asked, so a later
//! tick that asks it again is known to repeat it, and keeps the commands it
//! proposed and the actions that failed, so the next tick can recognise repeats.
//!
//! A question's row leaves Needs you when a later tick withdraws it, when the
//! Day shift writes an answer under its heading in `open.md`, or on a
//! Dismissal. A Dismissal covers the question's facts: the same question
//! asked again stays dismissed, and one whose text or command changed comes
//! back.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::output::Question;
use crate::config::UserConfig;
use crate::logs::status::generated::{self, Row};

/// The open questions, in the machine's log folder beside the steward's
/// Command records, so the Console sees them change.
const FILE: &str = "steward-questions.json";
/// Where each question's Dismissal is kept, named by its facts.
const DISMISSALS: &str = "steward-questions";
/// What a question's selector starts with, before its `id`.
pub(crate) const SELECTOR: &str = "steward-question:";

/// One open question, as the tick that last asked it returned it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct OpenQuestion {
    pub id: String,
    pub question: String,
    pub command: Option<String>,
    /// When a tick first asked it, while it stayed open since.
    pub asked_at: String,
}

/// What the last completed tick left for the Day shift. Older ticks saved
/// just the questions, then the proposal commands too.
#[derive(Default, Serialize, Deserialize)]
struct File {
    questions: Vec<OpenQuestion>,
    #[serde(default)]
    proposals: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    failures: Vec<String>,
}

fn path(logs_dir: &Path) -> PathBuf {
    crate::logs::home_under(logs_dir, None).join(FILE)
}

fn read(logs_dir: &Path) -> Result<File> {
    let path = path(logs_dir);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("could not read {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(File::default()),
        Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
    }
}

/// What this tick leaves for comparison with the next one. Questions are
/// borrowed from the same output that goes to the Command log and open.md.
pub(super) struct Current<'a> {
    pub questions: &'a [Question],
    pub proposals: &'a [String],
    pub failures: &'a [String],
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Counts {
    pub questions: usize,
    pub proposals: usize,
    pub failures: usize,
}

/// The Run notification needs only counts, never the session's text.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Comparison {
    pub new: Counts,
    pub seen: Counts,
}

/// What the last completed tick left, read before a tick changes any file,
/// so a tick that can't read it fails with the fleet's memory unchanged.
pub(crate) struct Left {
    logs_dir: PathBuf,
    file: File,
}

impl Left {
    pub fn read(logs_dir: &Path) -> Result<Self> {
        Ok(Self {
            logs_dir: logs_dir.to_owned(),
            file: read(logs_dir)?,
        })
    }

    /// The ids and texts of the questions still open, in the order they were
    /// asked. The set does not interpret them.
    pub fn open_questions(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.file
            .questions
            .iter()
            .map(|question| (question.id.as_str(), question.question.as_str()))
    }

    /// Keep the first asking time while a question stays open. Compare each
    /// command with the prior tick, even when this tick proposes it twice.
    pub(super) fn replace(self, current: Current<'_>, at: DateTime<Local>) -> Result<Comparison> {
        let before = self.file;
        let mut counts = Comparison::default();
        let questions = current
            .questions
            .iter()
            .map(|question| {
                let asked_at = match before.questions.iter().find(|open| open.id == question.id) {
                    Some(open) => {
                        counts.seen.questions += 1;
                        open.asked_at.clone()
                    }
                    None => {
                        counts.new.questions += 1;
                        at.to_rfc3339()
                    }
                };
                OpenQuestion {
                    id: question.id.clone(),
                    question: question.question.clone(),
                    command: question.command.clone(),
                    asked_at,
                }
            })
            .collect();
        for command in current.proposals {
            if before.proposals.contains(command) {
                counts.seen.proposals += 1;
            } else {
                counts.new.proposals += 1;
            }
        }
        for name in current.failures {
            if before.failures.contains(name) {
                counts.seen.failures += 1;
            } else {
                counts.new.failures += 1;
            }
        }
        let file = File {
            questions,
            proposals: current.proposals.to_vec(),
            failures: current.failures.to_vec(),
        };
        let path = path(&self.logs_dir);
        let folder = path.parent().context("no machine log folder")?;
        std::fs::create_dir_all(folder)?;
        let mut staged = tempfile::NamedTempFile::new_in(folder)?;
        staged.write_all(&serde_json::to_vec_pretty(&file)?)?;
        staged
            .persist(&path)
            .with_context(|| format!("could not write {}", path.display()))?;
        // A question no longer open as it was dismissed loses its Dismissal,
        // so one withdrawn and asked again later is shown again.
        for gone in before.questions.iter().filter(|gone| {
            !file
                .questions
                .iter()
                .any(|open| facts_digest(open) == facts_digest(gone))
        }) {
            if let Err(error) = crate::logs::dismiss::forget(&record_path(&self.logs_dir, gone)) {
                crate::progress::step(format_args!("warning: {error:#}"));
            }
        }
        Ok(counts)
    }
}

/// A digest of what the question asks: its `id`, its text and its command.
fn facts_digest(open: &OpenQuestion) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!(
            "{}\0{}\0{}",
            open.id,
            open.question,
            open.command.as_deref().unwrap_or_default()
        ))
    )
}

/// The file a question's Dismissal is kept beside, as a Command's is kept
/// beside its record. It names the question's facts, not just its `id`.
fn record_path(logs_dir: &Path, open: &OpenQuestion) -> PathBuf {
    crate::logs::home_under(logs_dir, None)
        .join(DISMISSALS)
        .join(format!("{}.json", facts_digest(open)))
}

/// Whether the Day shift has written an answer under the question `id` in
/// `open`, the Open threads: under a heading that names the `id`, a line
/// that starts `Answer:` with text after it, or followed by text before the
/// next heading.
pub(crate) fn answered(open: &str, id: &str) -> bool {
    let mut section = None;
    for line in open.lines() {
        let line = line.trim();
        if let Some(title) = heading(line) {
            if section.is_some() {
                return false;
            }
            if names(title, id) {
                section = Some(false);
            }
            continue;
        }
        let Some(after_label) = section.as_mut() else {
            continue;
        };
        if *after_label {
            if !line.is_empty() {
                return true;
            }
        } else if let Some(answer) = answer(line) {
            if !answer.is_empty() {
                return true;
            }
            *after_label = true;
        }
    }
    false
}

/// A Markdown heading's text.
fn heading(line: &str) -> Option<&str> {
    let text = line.trim_start_matches('#');
    let level = line.len() - text.len();
    ((1..=6).contains(&level) && text.starts_with([' ', '\t']))
        .then(|| text.trim().trim_end_matches('#').trim())
}

/// Whether a heading's `title` names the question `id` as one of its words.
fn names(title: &str, id: &str) -> bool {
    title
        .to_lowercase()
        .split(|character: char| {
            !(character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-')
        })
        .any(|word| word == id)
}

/// Questions generated after the session need their own place for an answer.
pub(super) fn add_to_open(open: &mut String, questions: &[Question]) {
    use std::fmt::Write;

    for question in questions {
        if !open
            .lines()
            .filter_map(heading)
            .any(|title| names(title, &question.id))
        {
            let _ = writeln!(
                open,
                "\n## {}\n\n{}\n\nAnswer:",
                question.id, question.question
            );
        }
    }
}

/// The text after an `Answer:` label, with any list, quote or emphasis
/// markers around the label left out.
fn answer(line: &str) -> Option<&str> {
    let markers = ['-', '*', '>', '_', ' ', '\t'];
    let line = line.trim_start_matches(markers);
    let label = line.get(.."answer".len())?;
    if !label.eq_ignore_ascii_case("answer") {
        return None;
    }
    let rest = line["answer".len()..].trim_start_matches(['*', '_']);
    let rest = rest.strip_prefix(':')?;
    Some(rest.trim_start_matches(['*', '_']).trim())
}

/// Each open question's Needs you row, with the file its Dismissal is kept
/// beside, for `status` and the Console. One answered in `open.md` is left
/// out.
pub(crate) fn rows(config: &UserConfig) -> Vec<Row> {
    let file = match read(&config.logs_dir) {
        Ok(file) => file,
        Err(error) => {
            eprintln!("thirdshift: {error:#}");
            return Vec::new();
        }
    };
    let open_md = crate::config::home()
        .map(|home| super::open_threads(&home))
        .ok();
    let threads = open_md
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
    file.questions
        .iter()
        .filter(|open| !answered(&threads, &open.id))
        .map(|open| {
            Row::question(
                format!("{SELECTOR}{}", open.id),
                open.asked_at.clone(),
                generated::Question {
                    id: open.id.clone(),
                    text: open.question.clone(),
                    command: open.command.clone(),
                    answer_in: open_md.as_ref().map(|path| path.display().to_string()),
                },
                record_path(&config.logs_dir, open),
            )
        })
        .collect()
}

/// The row a Dismissal of `input`, a question's selector, is about, read
/// afresh.
pub(crate) fn dismissal_target(config: &UserConfig, input: &str) -> Option<Row> {
    if !input.starts_with(SELECTOR) {
        return None;
    }
    rows(config).into_iter().find(|row| row.selector() == input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(id: &str, text: &str) -> Question {
        Question {
            id: id.into(),
            question: text.into(),
            command: None,
        }
    }

    fn replace(
        logs: &Path,
        questions: &[Question],
        proposals: &[String],
        at: DateTime<Local>,
    ) -> Comparison {
        Left::read(logs)
            .unwrap()
            .replace(
                Current {
                    questions,
                    proposals,
                    failures: &[],
                },
                at,
            )
            .unwrap()
    }

    #[test]
    fn each_question_and_proposal_is_compared_with_the_last_tick() {
        let logs = tempfile::tempdir().unwrap();
        let logs = logs.path();
        let first = Local::now();
        let asked = [question("a", "A?"), question("b", "B?")];
        let retry = ["thirdshift retry 7".to_owned()];
        let first_tick = replace(logs, &asked, &retry, first);
        assert_eq!(first_tick.new.questions, 2);
        assert_eq!(first_tick.new.proposals, 1);
        assert_eq!(first_tick.seen, Counts::default());
        let later = first + chrono::TimeDelta::hours(1);
        let again = [question("b", "B, still?"), question("c", "C?")];
        let dismiss = "thirdshift dismiss x".to_owned();
        let more = [retry[0].clone(), dismiss.clone(), retry[0].clone(), dismiss];
        let repeated = replace(logs, &again, &more, later);
        assert_eq!(repeated.new.questions, 1);
        assert_eq!(repeated.seen.questions, 1);
        assert_eq!(repeated.new.proposals, 2);
        assert_eq!(repeated.seen.proposals, 2);
        let saved = read(logs).unwrap();
        assert_eq!(saved.proposals, more);
        let open = saved.questions;
        assert_eq!(open[0].id, "b");
        assert_eq!(open[0].asked_at, first.to_rfc3339());
        assert_eq!(open[0].question, "B, still?");
        assert_eq!(open[1].id, "c");
        assert_eq!(open[1].asked_at, later.to_rfc3339());
        // Withdrawn, then asked again: new again.
        replace(logs, &[], &[], later);
        let returned = replace(logs, &asked[..1], &retry, later);
        assert_eq!(returned.new.questions, 1);
        assert_eq!(returned.new.proposals, 1);
        assert_eq!(returned.seen, Counts::default());
    }

    #[test]
    fn an_old_question_file_can_leave_out_proposals_and_failures() {
        let logs = tempfile::tempdir().unwrap();
        let path = path(logs.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let old = r#"{"questions":[
            {"id":"a","question":"A?","asked_at":"2026-12-01T09:00:00-05:00"}
        ]}"#;
        std::fs::write(&path, old).unwrap();
        let left = Left::read(logs.path()).unwrap();
        let current = Current {
            questions: &[question("a", "Still A?")],
            proposals: &["thirdshift retry 7".into()],
            failures: &["label acme/widgets#8".into()],
        };
        let counts = left.replace(current, Local::now()).unwrap();
        assert_eq!(counts.seen.questions, 1);
        assert_eq!(counts.new.proposals, 1);
        assert_eq!(counts.new.failures, 1);
        let saved = read(logs.path()).unwrap();
        assert_eq!(saved.questions[0].asked_at, "2026-12-01T09:00:00-05:00");
        assert_eq!(saved.failures, ["label acme/widgets#8"]);
    }

    #[test]
    fn an_unreadable_file_is_an_error_not_an_empty_set() {
        let logs = tempfile::tempdir().unwrap();
        let path = path(logs.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not json").unwrap();
        assert!(Left::read(logs.path()).is_err());
    }

    #[test]
    fn an_answer_is_text_after_answer_under_the_questions_heading() {
        let open = "# Open threads\n\n## pause-crons\n\nPause them?\n\nAnswer:\n\n\
                    ## retire-droplet\n\nRetire it?\n\nAnswer: yes, on Friday.\n\n\
                    ### Question `keep-key`\n\n- **Answer:**\n  Keep it.\n\n\
                    ## other\n\nAnswer: not this one\n";
        assert!(!answered(open, "pause-crons"));
        assert!(answered(open, "retire-droplet"));
        assert!(answered(open, "keep-key"));
        assert!(!answered(open, "missing"));
        assert!(!answered(open, "pause"));
        assert!(!answered(
            "## pause-crons\nAnswer:\n## next\nText\n",
            "pause-crons"
        ));
    }
}
