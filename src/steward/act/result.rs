//! The action result a Steward tick shows the Day shift.
//!
//! [`finish`] runs after this machine or the owning machine has decided an
//! action. It renders the proposal command from the action the tick checked,
//! withholds private Security text from that command and its reason, and
//! keeps the retry question's id. The note line is this result's own line.
//! The tick counts and records the result. It does not patch the command
//! afterwards, and it does not read a question id back out of the sentence.

use std::path::Path;

use super::retries::OpenRetry;
use super::{Carried, Outcome};
use crate::steward::output::{Action, Allowed};

/// Finish `action` from the `outcome` this machine or the owning machine
/// produced. `open` is the ids and texts of questions already open. `logs_dir`
/// is every repository's logs on this machine, which private Security text is
/// checked against.
pub(super) fn finish(
    action: &Action,
    mut outcome: Outcome,
    logs_dir: &Path,
    open: &[OpenRetry<'_>],
) -> Carried {
    let mut what = describe(action, &outcome);
    render(action, &mut outcome);
    let mut reason = reason_of(action);
    if withhold_command(logs_dir, &mut outcome)
        && let Some(subject) = subject_without_private_text(action)
    {
        what = subject;
    }
    withhold_reason(logs_dir, action, &mut reason, &mut outcome);
    if let Outcome::Asked(question) = &mut outcome {
        let machine = match action {
            Action::Remote { machine, .. } => Some(machine.as_str()),
            Action::Allowed(_) | Action::Proposal(_) | Action::Unrecognised(_) => None,
        };
        super::retries::identify(question, machine, open);
    }
    Carried {
        what,
        reason,
        outcome,
    }
}

/// What the action was, in a few words, from the outcome before a paired
/// machine's returned command is replaced. A file's title stays in this
/// subject when the outcome carried a command; a command withheld for
/// private text drops the title afterwards.
fn describe(action: &Action, outcome: &Outcome) -> String {
    match action {
        Action::Proposal(proposal) => proposal.command.clone(),
        Action::Unrecognised(unrecognised) => unrecognised.what.clone(),
        Action::Allowed(allowed) => super::what(allowed, outcome),
        Action::Remote { machine, allowed } => {
            format!("{} on {machine}", super::what(allowed, outcome))
        }
    }
}

fn reason_of(action: &Action) -> String {
    match action {
        Action::Allowed(allowed) | Action::Remote { allowed, .. } => allowed.reason().to_owned(),
        Action::Proposal(proposal) => proposal.reason.clone(),
        Action::Unrecognised(unrecognised) => unrecognised.reason.clone(),
    }
}

/// The subject once a proposal command has been withheld, so the note does
/// not repeat the private text that was in the command or a file's title.
fn subject_without_private_text(action: &Action) -> Option<String> {
    match action {
        Action::Proposal(_) => Some("a proposed command".into()),
        Action::Allowed(Allowed::File { repository, .. }) => Some(format!("file {repository}")),
        Action::Remote {
            machine,
            allowed: Allowed::File { repository, .. },
        } => Some(format!("file {repository} on {machine}")),
        Action::Allowed(_) | Action::Remote { .. } | Action::Unrecognised(_) => None,
    }
}

/// Replace a paired machine's returned command with the one this tick would
/// write for the action it checked. A command the outcome does not carry
/// stays absent. A refused retry or rerun is not a command to run here: the
/// returned command goes into the refusal reason.
fn render(action: &Action, outcome: &mut Outcome) {
    let Action::Remote { machine, allowed } = action else {
        return;
    };
    let Outcome::Proposed { command, refused } = outcome else {
        return;
    };
    if command.is_none() {
        return;
    }
    match allowed {
        Allowed::Dismiss { row, .. } => {
            *command = Some(format!(
                "{} --machine {}",
                super::dismiss_command(row),
                super::quote(machine)
            ));
        }
        Allowed::Retry { .. } | Allowed::Rerun { .. } => {
            let Some(returned) = command.take() else {
                return;
            };
            let why = refused.get_or_insert_with(String::new);
            *why = format!("{why}. On {machine}, review `{returned}`.");
        }
        Allowed::Label {
            issue, add, remove, ..
        } => {
            *command = crate::steward::output::issue_reference(issue)
                .ok()
                .map(|issue| super::label_command(&issue, add, remove));
        }
        Allowed::File { .. } | Allowed::Comment { .. } => *command = None,
    }
}

/// Whether `outcome`'s proposal command quoted private Security text, in
/// which case the command is withheld and the result says why.
fn withhold_command(logs_dir: &Path, outcome: &mut Outcome) -> bool {
    let Outcome::Proposed { command, refused } = outcome else {
        return false;
    };
    let Some(why) = command
        .as_deref()
        .and_then(|command| super::private::exposes(logs_dir, command))
    else {
        return false;
    };
    *command = None;
    *refused = Some(why.to_owned());
    true
}

/// Withhold a proposal's reason when it quotes private Security text. A
/// paired machine's refused retry or rerun has the returned command in its
/// refusal reason, so that whole reason is withheld too. The result does not
/// remove only the command.
fn withhold_reason(logs_dir: &Path, action: &Action, reason: &mut String, outcome: &mut Outcome) {
    let Outcome::Proposed { refused, .. } = outcome else {
        return;
    };
    if let Some(why) = super::private::exposes(logs_dir, reason) {
        *reason = format!("Reason withheld because {why}");
    }
    let returned_command = matches!(
        action,
        Action::Remote {
            allowed: Allowed::Retry { .. } | Allowed::Rerun { .. },
            ..
        }
    );
    if !returned_command {
        return;
    }
    let Some(why) = refused
        .as_deref()
        .and_then(|text| super::private::exposes(logs_dir, text))
    else {
        return;
    };
    *refused = Some(format!("Reason withheld because {why}"));
}
