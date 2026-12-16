//! The Steward questions still open on this machine, and their Needs you
//! rows. A completed tick replaces the open set with the questions it
//! returned, keeping when each one still open was first asked, so a later
//! tick that asks it again is known to repeat it. A failed tick changes
//! nothing.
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
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::output::Question;
use crate::config::UserConfig;

/// The open questions, in the machine's log folder beside the steward's
/// Command records, so the Console sees them change.
const FILE: &str = "steward-questions.json";
/// Where each question's Dismissal is kept, named by its facts.
const DISMISSALS: &str = "steward-questions";
/// The Dismissal kind a question's row is dismissed as.
pub(crate) const KIND: &str = "Question";
/// What a question's selector starts with, before its `id`.
pub(crate) const SELECTOR: &str = "steward-question:";

/// One open question, as the tick that last asked it returned it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Open {
    pub id: String,
    pub question: String,
    pub command: Option<String>,
    /// When a tick first asked it, while it stayed open since.
    pub asked_at: String,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    questions: Vec<Open>,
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

/// Make this tick's `questions` the open ones, as of `at`. Returns those it
/// asked that were not open before: the ones the Day shift hasn't heard of.
pub(crate) fn record(
    logs_dir: &Path,
    questions: &[Question],
    at: DateTime<Local>,
) -> Result<Vec<Question>> {
    let before = read(logs_dir)?;
    let mut new = Vec::new();
    let open: Vec<Open> = questions
        .iter()
        .map(|question| {
            let asked_at = match before.questions.iter().find(|open| open.id == question.id) {
                Some(open) => open.asked_at.clone(),
                None => {
                    new.push(question.clone());
                    at.to_rfc3339()
                }
            };
            Open {
                id: question.id.clone(),
                question: question.question.clone(),
                command: question.command.clone(),
                asked_at,
            }
        })
        .collect();
    let path = path(logs_dir);
    let folder = path.parent().context("no machine log folder")?;
    std::fs::create_dir_all(folder)?;
    let mut staged = tempfile::NamedTempFile::new_in(folder)?;
    staged.write_all(&serde_json::to_vec_pretty(&File {
        questions: open.clone(),
    })?)?;
    staged
        .persist(&path)
        .with_context(|| format!("could not write {}", path.display()))?;
    forget_dismissals(logs_dir, &open);
    Ok(new)
}

/// Remove the Dismissals of questions no longer open as they were
/// dismissed, so one withdrawn and asked again later is shown again.
fn forget_dismissals(logs_dir: &Path, open: &[Open]) {
    let folder = crate::logs::home_under(logs_dir, None).join(DISMISSALS);
    let kept: Vec<String> = open.iter().map(facts).collect();
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let facts = name.split('.').next().unwrap_or_default();
        if !kept.iter().any(|kept| kept == facts) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// A digest of what the question asks: its `id`, its text and its command.
fn facts(open: &Open) -> String {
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
fn record_path(logs_dir: &Path, open: &Open) -> PathBuf {
    crate::logs::home_under(logs_dir, None)
        .join(DISMISSALS)
        .join(format!("{}.json", facts(open)))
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

/// Each open question as `status --json` lists it, with the file its
/// Dismissal is kept beside. One answered in `open.md` is left out.
fn values(config: &UserConfig) -> Vec<(Value, PathBuf)> {
    let file = match read(&config.logs_dir) {
        Ok(file) => file,
        Err(error) => {
            eprintln!("thirdshift: {error:#}");
            return Vec::new();
        }
    };
    let open_md = crate::config::home()
        .map(|home| super::fleet_directory(&home).join(super::memory::OPEN))
        .ok();
    let threads = open_md
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
    file.questions
        .iter()
        .filter(|open| !answered(&threads, &open.id))
        .map(|open| {
            let selector = format!("{SELECTOR}{}", open.id);
            let record = record_path(&config.logs_dir, open);
            let dismissal = crate::logs::dismiss::covering(&record, &selector)
                .filter(|row| row.covers(KIND))
                .map(|row| row.view(None));
            let value = json!({
                "source": "steward_question", "kind": "Steward question",
                "name": "Steward question", "repository": null, "selector": selector,
                "state": "open", "started_at": open.asked_at,
                "ended_at": null, "outcome": null,
                "group": if dismissal.is_some() { "resolved" } else { "needs you" },
                "needs_you_kind": if dismissal.is_some() { Value::Null } else { json!("question") },
                "landing": false, "stopping": false, "count": 1,
                "question": {"id": open.id, "text": open.question, "command": open.command},
                "answer_in": open_md.as_ref().map(|path| path.display().to_string()),
                "dismissal": dismissal,
            });
            (value, record)
        })
        .collect()
}

/// The open questions' rows, for `status` and the Console.
pub(crate) fn rows(config: &UserConfig) -> Vec<Value> {
    values(config).into_iter().map(|(value, _)| value).collect()
}

/// The row a Dismissal of `input`, a question's selector, is about, with the
/// file it is kept beside.
pub(crate) fn dismissal_target(config: &UserConfig, input: &str) -> Option<(Value, PathBuf)> {
    if !input.starts_with(SELECTOR) {
        return None;
    }
    let found = values(config)
        .into_iter()
        .find(|(value, _)| value["selector"] == input)?;
    // The Dismissal is written beside a record that is never itself kept.
    if let Some(folder) = found.1.parent()
        && let Err(error) = std::fs::create_dir_all(folder)
    {
        eprintln!("thirdshift: could not create {}: {error}", folder.display());
    }
    Some(found)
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

    #[test]
    fn only_a_question_not_open_before_is_new() {
        let logs = tempfile::tempdir().unwrap();
        let first = Local::now();
        let asked = [question("a", "A?"), question("b", "B?")];
        assert_eq!(record(logs.path(), &asked, first).unwrap(), asked);
        let later = first + chrono::TimeDelta::hours(1);
        let again = [question("b", "B, still?"), question("c", "C?")];
        assert_eq!(
            record(logs.path(), &again, later).unwrap(),
            [question("c", "C?")]
        );
        let open = read(logs.path()).unwrap().questions;
        assert_eq!(open[0].asked_at, first.to_rfc3339());
        assert_eq!(open[0].question, "B, still?");
        assert_eq!(open[1].asked_at, later.to_rfc3339());
        // Withdrawn, then asked again: new again.
        record(logs.path(), &[], later).unwrap();
        assert_eq!(record(logs.path(), &asked[..1], later).unwrap(), asked[..1]);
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
