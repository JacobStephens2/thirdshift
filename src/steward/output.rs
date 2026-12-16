//! What a steward tick's session returns, and the checks it must pass
//! before thirdshift writes any fleet file. The session writes it as JSON to
//! [`FILE`] in its workspace; anything else it says is ignored.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

/// The file a session writes its output to, in its workspace.
pub(crate) const FILE: &str = "steward-tick.json";
/// The longest output file a tick reads.
const MAX_BYTES: u64 = 1024 * 1024;
/// The longest `open.md` or `fleet.md` a tick writes.
const MAX_FILE: usize = 256 * 1024;
/// The longest single line: a note, a command, a reason.
const MAX_LINE: usize = 1000;
const MAX_QUESTION: usize = 4000;
const MAX_ITEMS: usize = 50;
const MAX_ID: usize = 64;

/// A tick's validated output.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Output {
    /// The tick's one line in today's notes.
    pub note: String,
    /// The whole new `open.md`.
    pub open: String,
    /// The whole new `fleet.md`, or null to leave it as it is.
    pub fleet: Option<String>,
    /// What the session wants done. A tick carries none of it out: each is
    /// recorded as a proposal for the Day shift.
    pub actions: Vec<Action>,
    /// What only the Day shift can answer.
    pub questions: Vec<Question>,
}

/// One action the session wants, with the exact command that does it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Action {
    pub command: String,
    pub reason: String,
}

/// One question for the Day shift. Its `id` stays the same while the
/// question is open, so a later tick can tell it has asked it already.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Question {
    pub id: String,
    pub question: String,
    /// The exact command that carries out what the session proposes, if
    /// the answer it expects is a command to run.
    #[serde(default)]
    pub command: Option<String>,
}

impl Output {
    /// Read and check the output file in `workspace`. `first_tick` when
    /// there was no `fleet.md`: then the output must write one and ask the
    /// Day shift to confirm it.
    pub fn read(workspace: &Path, first_tick: bool) -> Result<Self> {
        let path = workspace.join(FILE);
        // Never follow a symlink the session left to some other file.
        ensure!(
            std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()),
            "the steward session left no regular {FILE} file"
        );
        let bytes = crate::session::private::read_session_file(&path, MAX_BYTES)
            .with_context(|| format!("could not read the steward session's {FILE}"))?;
        let output: Self = serde_json::from_slice(&bytes)
            .with_context(|| format!("the steward session's {FILE} is not valid tick output"))?;
        output.check(first_tick)?;
        Ok(output)
    }

    fn check(&self, first_tick: bool) -> Result<()> {
        line("note", &self.note)?;
        text("open", &self.open, MAX_FILE)?;
        if let Some(fleet) = &self.fleet {
            text("fleet", fleet, MAX_FILE)?;
            ensure!(!fleet.trim().is_empty(), "fleet must not be empty");
        }
        ensure!(
            self.actions.len() <= MAX_ITEMS,
            "more than {MAX_ITEMS} actions"
        );
        for action in &self.actions {
            line("an action's command", &action.command)?;
            line("an action's reason", &action.reason)?;
        }
        ensure!(
            self.questions.len() <= MAX_ITEMS,
            "more than {MAX_ITEMS} questions"
        );
        let mut ids = BTreeSet::new();
        for question in &self.questions {
            ensure!(
                is_id(&question.id),
                "question id {:?} must be lowercase letters, digits and hyphens, at most {MAX_ID} long",
                question.id
            );
            ensure!(
                ids.insert(&question.id),
                "question id {:?} is used twice",
                question.id
            );
            text("a question", &question.question, MAX_QUESTION)?;
            ensure!(
                !question.question.trim().is_empty(),
                "question {} is empty",
                question.id
            );
            if let Some(command) = &question.command {
                line("a question's command", command)?;
            }
        }
        if first_tick {
            ensure!(
                self.fleet.is_some(),
                "there is no fleet.md, so the first tick must write one"
            );
            ensure!(
                !self.questions.is_empty(),
                "a first tick must ask the Day shift to confirm the fleet.md it writes"
            );
        }
        Ok(())
    }
}

/// `value` is one non-empty line of printable text.
fn line(name: &str, value: &str) -> Result<()> {
    ensure!(!value.trim().is_empty(), "{name} is empty");
    ensure!(
        value.chars().count() <= MAX_LINE,
        "{name} is longer than {MAX_LINE} characters"
    );
    if value.chars().any(crate::cronjobs::breaks_a_line) {
        bail!("{name} must be one line of printable text");
    }
    Ok(())
}

/// `value` is Markdown with no control characters but line breaks and tabs.
fn text(name: &str, value: &str, max: usize) -> Result<()> {
    ensure!(value.len() <= max, "{name} is longer than {max} bytes");
    if value
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
    {
        bail!("{name} holds a control character");
    }
    Ok(())
}

fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(value: serde_json::Value, first_tick: bool) -> Result<Output> {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join(FILE), value.to_string()).unwrap();
        Output::read(workspace.path(), first_tick)
    }

    fn quiet() -> serde_json::Value {
        json!({"note": "Quiet tick.", "open": "# Open threads\n\nNone.\n",
               "fleet": null, "actions": [], "questions": []})
    }

    #[test]
    fn a_quiet_tick_is_valid() {
        let output = read(quiet(), false).unwrap();
        assert_eq!(output.note, "Quiet tick.");
        assert_eq!(output.fleet, None);
    }

    #[test]
    fn invalid_output_is_refused() {
        let mut cases = Vec::new();
        let mut with = |key: &str, value: serde_json::Value| {
            let mut output = quiet();
            output[key] = value;
            cases.push(output);
        };
        with("note", json!(""));
        with("note", json!("two\nlines"));
        with("note", json!("x".repeat(MAX_LINE + 1)));
        with("open", json!("bell \u{7}"));
        with("fleet", json!("  "));
        with("actions", json!([{"command": "", "reason": "why"}]));
        with(
            "actions",
            json!([{"command": "thirdshift dismiss x", "reason": "why", "run": true}]),
        );
        with("questions", json!([{"id": "Has Spaces", "question": "Q?"}]));
        with(
            "questions",
            json!([{"id": "a", "question": "Q?"}, {"id": "a", "question": "R?"}]),
        );
        with("questions", json!([{"id": "a", "question": " "}]));
        with(
            "questions",
            json!([{"id": "a", "question": "Q?", "command": "two\nlines"}]),
        );
        with("extra", json!(true));
        let mut missing = quiet();
        missing.as_object_mut().unwrap().remove("open");
        cases.push(missing);
        for case in cases {
            assert!(read(case.clone(), false).is_err(), "{case}");
        }
    }

    #[test]
    fn a_question_may_carry_the_command_it_proposes() {
        let mut output = quiet();
        output["questions"] = json!([
            {"id": "a", "question": "Pause it?", "command": "crontab -l"},
            {"id": "b", "question": "Keep it?", "command": null},
            {"id": "c", "question": "Retire it?"},
        ]);
        let output = read(output, false).unwrap();
        let commands: Vec<_> = output
            .questions
            .iter()
            .map(|question| question.command.as_deref())
            .collect();
        assert_eq!(commands, [Some("crontab -l"), None, None]);
    }

    #[test]
    fn a_note_with_a_unicode_line_separator_is_refused() {
        let mut output = quiet();
        output["note"] = json!("one\u{2028}two");
        assert!(read(output, false).is_err());
    }

    #[test]
    fn a_first_tick_must_write_fleet_md_and_ask_to_confirm_it() {
        assert!(read(quiet(), true).is_err());
        let mut written = quiet();
        written["fleet"] = json!("# Fleet\n");
        assert!(read(written.clone(), true).is_err());
        written["questions"] =
            json!([{"id": "confirm-fleet-md", "question": "Is fleet.md right?"}]);
        assert!(read(written, true).is_ok());
    }

    #[test]
    fn a_symlinked_output_file_is_not_followed() {
        let workspace = tempfile::tempdir().unwrap();
        let elsewhere = workspace.path().join("elsewhere.json");
        std::fs::write(&elsewhere, quiet().to_string()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, workspace.path().join(FILE)).unwrap();
        assert!(Output::read(workspace.path(), false).is_err());
    }
}
