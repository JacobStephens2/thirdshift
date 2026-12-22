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
/// The longest issue body or comment a tick files.
const MAX_BODY: usize = 32 * 1024;
const MAX_TITLE: usize = 256;
const MAX_LABEL: usize = 50;
const MAX_LABELS: usize = 10;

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
    /// What the session wants done. thirdshift carries out those on the
    /// allowed list that pass its checks; the rest are proposals.
    pub actions: Vec<Action>,
    /// What only the Day shift can answer.
    pub questions: Vec<Question>,
}

/// One action the session wants: one thirdshift may carry out, named by
/// its `do`, or anything else as the exact command that does it, which stays
/// a proposal for the Day shift.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum Action {
    Allowed(Allowed),
    Remote {
        machine: String,
        #[serde(flatten)]
        allowed: Allowed,
    },
    Proposal(Proposal),
    /// An action with a `do` that thirdshift doesn't recognise, or that
    /// fails its checks: it is not done, and stays a proposal with no
    /// command, so it stops none of the tick's other actions.
    Unrecognised(Unrecognised),
}

/// What a `do` action thirdshift couldn't read said, as one bounded line
/// each, and why it couldn't read it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct Unrecognised {
    pub what: String,
    pub reason: String,
    pub why: String,
}

/// How long a line of an unrecognised action's text may be in the tick's
/// log and notes.
const MAX_UNRECOGNISED: usize = 200;

impl Unrecognised {
    fn of(value: &serde_json::Value, why: impl std::fmt::Display) -> Self {
        let text = |field: &str, otherwise: &str| {
            value[field]
                .as_str()
                .map_or_else(|| otherwise.to_owned(), bounded_line)
        };
        Self {
            what: text("do", "an action"),
            reason: text("reason", "no reason given"),
            why: bounded_line(&why.to_string()),
        }
    }
}

/// `text` as one line of at most [`MAX_UNRECOGNISED`] characters.
fn bounded_line(text: &str) -> String {
    let line: String = text
        .chars()
        .map(|character| {
            if character.is_control() || matches!(character, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                character
            }
        })
        .collect();
    let line = line.trim();
    if line.chars().count() > MAX_UNRECOGNISED {
        let mut cut: String = line.chars().take(MAX_UNRECOGNISED - 1).collect();
        cut.push('…');
        cut
    } else {
        line.to_owned()
    }
}

impl<'de> Deserialize<'de> for Action {
    /// An action with `do` is one of the allowed kinds, or unrecognised when
    /// it isn't or fails its checks; anything else is a proposal, whose
    /// error names what is wrong with it.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let mut value = serde_json::Value::deserialize(deserializer)?;
        if value.get("do").is_some() {
            let machine = value
                .as_object_mut()
                .and_then(|fields| fields.remove("machine"));
            let action = (|| -> Result<Self> {
                let allowed = Allowed::deserialize(&value)?;
                allowed.check()?;
                let Some(machine) = machine else {
                    return Ok(Self::Allowed(allowed));
                };
                let machine: String = serde_json::from_value(machine)?;
                line("an action's machine", &machine)?;
                ensure!(
                    allowed.scope().is_some(),
                    "this action does not take a machine"
                );
                Ok(Self::Remote { machine, allowed })
            })();
            Ok(action.unwrap_or_else(|error| Self::Unrecognised(Unrecognised::of(&value, error))))
        } else {
            Proposal::deserialize(value)
                .map(Self::Proposal)
                .map_err(D::Error::custom)
        }
    }
}

/// An action on the allowed list, which thirdshift checks and may carry out
/// itself on this machine, or, for `file` and `comment`, proposes. `row` is a Needs you row's selector from this
/// tick's fleet check; `issue` is `owner/repo#<number>` or an Issue URL.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "do", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Allowed {
    /// Start a failed Command's Recovery command again.
    Retry { row: String, reason: String },
    /// Start a failed Command's issue again on another Harness.
    Rerun {
        row: String,
        harness: String,
        reason: String,
    },
    /// Dismiss a Needs you row whose work is resolved.
    Dismiss { row: String, reason: String },
    /// Add and take off factory labels.
    Label {
        issue: String,
        #[serde(default)]
        add: Vec<String>,
        #[serde(default)]
        remove: Vec<String>,
        reason: String,
    },
    /// An issue to file, at `needs-triage`. Never filed by a tick: it
    /// becomes a proposal with the exact command.
    File {
        repository: String,
        title: String,
        body: String,
        reason: String,
    },
    /// A comment to post on an issue. Never posted by a tick: it becomes a
    /// proposal with the exact command.
    Comment {
        issue: String,
        body: String,
        reason: String,
    },
}

impl Allowed {
    pub(crate) fn scope(&self) -> Option<crate::console::Scope> {
        use crate::console::Scope;
        match self {
            Self::Retry { .. } | Self::Rerun { .. } => Some(Scope::Run),
            Self::Dismiss { .. } | Self::Label { .. } => Some(Scope::Act),
            Self::File { .. } | Self::Comment { .. } => None,
        }
    }

    pub fn reason(&self) -> &str {
        match self {
            Self::Retry { reason, .. }
            | Self::Rerun { reason, .. }
            | Self::Dismiss { reason, .. }
            | Self::Label { reason, .. }
            | Self::File { reason, .. }
            | Self::Comment { reason, .. } => reason,
        }
    }

    pub(crate) fn check(&self) -> Result<()> {
        line("an action's reason", self.reason())?;
        match self {
            Self::Retry { row, .. } | Self::Dismiss { row, .. } => line("an action's row", row),
            Self::Rerun { row, harness, .. } => {
                line("an action's row", row)?;
                ensure!(
                    crate::harness::Harness::named(harness).is_some(),
                    "unknown Harness {harness:?}"
                );
                Ok(())
            }
            Self::Label {
                issue, add, remove, ..
            } => {
                issue_reference(issue)?;
                ensure!(
                    !add.is_empty() || !remove.is_empty(),
                    "a label action adds or takes off no label"
                );
                ensure!(
                    add.len() + remove.len() <= MAX_LABELS,
                    "a label action names more than {MAX_LABELS} labels"
                );
                for label in add.iter().chain(remove) {
                    line("a label", label)?;
                    ensure!(
                        label.chars().count() <= MAX_LABEL && !label.contains(','),
                        "label {label:?} is not a label name"
                    );
                }
                ensure!(
                    !add.iter()
                        .any(|label| remove.iter().any(|other| other.eq_ignore_ascii_case(label))),
                    "a label action adds and takes off the same label"
                );
                Ok(())
            }
            Self::File {
                repository,
                title,
                body,
                ..
            } => {
                repository_reference(repository)?;
                line("an issue's title", title)?;
                ensure!(
                    title.chars().count() <= MAX_TITLE,
                    "an issue's title is longer than {MAX_TITLE} characters"
                );
                body_text("an issue's body", body)
            }
            Self::Comment { issue, body, .. } => {
                issue_reference(issue)?;
                body_text("a comment", body)
            }
        }
    }
}

/// A proposal: the exact command the Day shift would run, and why.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proposal {
    pub command: String,
    pub reason: String,
}

/// The issue `reference` names, as `owner/repo#<number>` or an Issue URL.
pub(crate) fn issue_reference(reference: &str) -> Result<crate::issue::IssueUrl> {
    let url = match reference.split_once('#') {
        Some((repository, number)) => {
            let repository = repository_reference(repository)?;
            format!(
                "https://github.com/{}/{}/issues/{number}",
                repository.owner, repository.name
            )
        }
        None => reference.to_owned(),
    };
    let issue = crate::issue::IssueUrl::parse(&url)
        .ok()
        .filter(|issue| issue.number > 0 && is_owner(&issue.owner) && is_repository(&issue.repo))
        .with_context(|| format!("{reference:?} is not owner/repo#<number> or an Issue URL"))?;
    Ok(issue)
}

/// The repository `reference` names, as `owner/repo`.
pub(crate) fn repository_reference(reference: &str) -> Result<crate::issue::Repo> {
    match reference.split_once('/') {
        Some((owner, name)) if is_owner(owner) && is_repository(name) => Ok(crate::issue::Repo {
            owner: owner.into(),
            name: name.into(),
        }),
        _ => bail!("{reference:?} is not owner/repo"),
    }
}

/// An owner's name, as GitHub allows it.
fn is_owner(name: &str) -> bool {
    crate::github::github_name(name)
}

/// A repository's name, as GitHub allows it: it may start with punctuation,
/// as `.github` does, but is never `.` or `..`.
fn is_repository(name: &str) -> bool {
    crate::github::github_repository_name(name) && name != "." && name != ".."
}

/// `value` is non-empty Markdown, short enough for an issue or a comment.
fn body_text(name: &str, value: &str) -> Result<()> {
    text(name, value, MAX_BODY)?;
    ensure!(!value.trim().is_empty(), "{name} is empty");
    Ok(())
}

/// Context on why thirdshift refused a tick's output. The reasons beneath it
/// can quote what the session wrote, so a Run notification, which passes
/// through a third party, names the refusal without them; the Command log
/// keeps the whole cause.
#[derive(Debug)]
pub(crate) struct Refused;

impl std::fmt::Display for Refused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("thirdshift refused the steward session's output")
    }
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
    /// Its error carries [`Refused`], since why it was refused can quote
    /// what the session wrote.
    pub fn read(workspace: &Path, first_tick: bool) -> Result<Self> {
        Self::read_and_check(workspace, first_tick).context(Refused)
    }

    fn read_and_check(workspace: &Path, first_tick: bool) -> Result<Self> {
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
            if let Action::Proposal(proposal) = action {
                line("an action's command", &proposal.command)?;
                line("an action's reason", &proposal.reason)?;
            }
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
    if value
        .chars()
        .any(|character| crate::cronjobs::breaks_a_line(character) || reorders_text(character))
    {
        bail!("{name} must be one line of printable text");
    }
    Ok(())
}

/// `value` is Markdown with no control characters but line breaks and tabs,
/// and no bidirectional control that would show it in a different order.
fn text(name: &str, value: &str, max: usize) -> Result<()> {
    ensure!(value.len() <= max, "{name} is longer than {max} bytes");
    if value.chars().any(reorders_text) {
        bail!("{name} reorders itself with a bidirectional control");
    }
    if value
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
    {
        bail!("{name} holds a control character");
    }
    Ok(())
}

/// Explicit bidirectional controls. They change the order a person reads and
/// leave the bytes a shell runs where they are, so a `#` can look like it
/// comments out a command it does not.
fn reorders_text(character: char) -> bool {
    matches!(character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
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
            json!([{"id": "-leading-hyphen", "question": "Q?"}]),
        );
        with(
            "questions",
            json!([{
                "id": "pause-nightly-sandbox-widget-integration-crons-after-the-network-failure",
                "question": "Q?"
            }]),
        );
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
    fn allowed_actions_and_proposals_are_read_apart() {
        let mut output = quiet();
        output["actions"] = json!([
            {"do": "retry", "row": "pickup-20261215T100000-0500", "reason": "Rate limit."},
            {"do": "rerun", "row": "acme/widgets#12", "harness": "claude", "reason": "Refused."},
            {"do": "dismiss", "row": "acme/widgets#12", "reason": "Merged."},
            {"do": "label", "issue": "acme/widgets#12", "add": ["ready-for-agent"],
             "remove": ["agent-failed"], "reason": "Transient."},
            {"do": "file", "repository": "acme/widgets", "title": "Quota floors hourly",
             "body": "2026-12-14 and 2026-12-15: floored at 10:58.", "reason": "Pattern."},
            {"do": "comment", "issue": "https://github.com/acme/widgets/issues/12",
             "body": "Seen again 2026-12-15.", "reason": "Evidence."},
            {"command": "crontab -e", "reason": "Space out idle crons."}
        ]);
        let read = read(output, false).unwrap();
        assert_eq!(read.actions.len(), 7);
        assert!(matches!(
            &read.actions[0],
            Action::Allowed(Allowed::Retry { row, .. }) if row == "pickup-20261215T100000-0500"
        ));
        assert!(
            matches!(&read.actions[6], Action::Proposal(proposal) if proposal.command == "crontab -e")
        );
    }

    #[test]
    fn an_allowed_action_that_is_malformed_is_unrecognised_not_a_failed_tick() {
        for action in [
            json!({"do": "delete", "path": "/tmp/x", "reason": "Disk."}),
            json!({"do": "retry", "row": "x", "reason": "Why.", "command": "rm -rf ~"}),
            json!({"do": "rerun", "row": "x", "harness": "nonesuch", "reason": "Why."}),
            json!({"do": "label", "issue": "acme/widgets#12", "reason": "Nothing."}),
            json!({"do": "label", "issue": "acme/widgets#12", "add": ["a"], "remove": ["A"],
                   "reason": "Both."}),
            json!({"do": "label", "issue": "widgets#12", "add": ["a"], "reason": "No owner."}),
            json!({"do": "file", "repository": "acme", "title": "T", "body": "B", "reason": "R."}),
            json!({"do": "file", "repository": "acme/widgets", "title": "two\nlines",
                   "body": "B", "reason": "R."}),
            json!({"do": "comment", "issue": "acme/widgets#0", "body": "B", "reason": "R."}),
            json!({"do": "comment", "issue": "acme/widgets#3", "body": " ", "reason": "R."}),
        ] {
            let mut output = quiet();
            output["actions"] = json!([action.clone()]);
            let parsed = read(output, false).unwrap();
            assert!(
                matches!(&parsed.actions[0], Action::Unrecognised(unrecognised)
                    if unrecognised.what == action["do"].as_str().unwrap()
                        && !unrecognised.why.is_empty()),
                "{action}: {:?}",
                parsed.actions
            );
        }
        let mut output = quiet();
        output["actions"] = json!([
            {"do": "x".repeat(500), "reason": "two\nlines", "path": "/tmp"}
        ]);
        let parsed = read(output, false).unwrap();
        let Action::Unrecognised(unrecognised) = &parsed.actions[0] else {
            panic!("{:?}", parsed.actions);
        };
        assert_eq!(unrecognised.what.chars().count(), MAX_UNRECOGNISED);
        assert_eq!(unrecognised.reason, "two lines");
        let mut output = quiet();
        output["actions"] = json!([{"command": "two\nlines", "reason": "R."}]);
        assert!(
            read(output, false).is_err(),
            "a proposal must still be one line"
        );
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

    /// Logical order runs `printf PWNED`. The Unicode bidi algorithm displays
    /// that command after `#`, so a person reading the line thinks it is a
    /// comment. The Day shift copies the line it reads.
    #[test]
    fn a_proposal_cannot_put_a_shell_command_behind_a_visual_comment() {
        let command = "\u{2067}:; printf PWNED ;\u{2066} echo SAFE #\u{2069}";
        let ran = std::process::Command::new("bash")
            .args(["--noprofile", "--norc", "-c", command])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&ran.stdout);
        assert!(
            stdout.contains("PWNED"),
            "the shell did not run the hidden command: {stdout:?} status={:?}",
            ran.status
        );
        let mut proposal = quiet();
        proposal["actions"] = json!([{"command": command, "reason": "Space the crons."}]);
        assert!(
            read(proposal, false).is_err(),
            "accepted a proposal whose comment marker is only visual"
        );
        let mut body = quiet();
        body["actions"] = json!([{
            "do": "comment",
            "issue": "acme/widgets#12",
            "body": format!("Seen.\n{command}"),
            "reason": "Evidence."
        }]);
        let parsed = read(body, false).unwrap();
        assert!(
            matches!(&parsed.actions[0], Action::Unrecognised(_)),
            "a comment body that reorders the proposed command stayed actionable: {:?}",
            parsed.actions
        );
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
