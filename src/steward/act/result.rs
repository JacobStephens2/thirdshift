//! The action result a Steward tick shows the Day shift.
//!
//! [`finish`] takes the decision from this machine or the owning machine.
//! It renders the proposal command from the action the tick checked,
//! withholds private Security text from that command and its reason, and
//! keeps the retry question's id. The note line is this result's own line.
//! The tick counts and records the result. It does not patch the command
//! afterwards, and it does not read a question id back out of the sentence.

use std::path::Path;

use super::retries::OpenRetry;
use super::{Carried, OWNER_WITHHELD_COMMAND, Outcome};
use crate::steward::output::{Action, Allowed};

/// Finish `action` from the outcome `decide` produces. The original text of
/// a local File or Comment is checked before its eligibility reads, so a
/// private proposal never reaches those reads. `open` holds the ids and texts
/// of the questions already open.
pub(super) fn finish(
    action: &Action,
    decide: impl FnOnce() -> Outcome,
    logs_dir: &Path,
    open: &[OpenRetry<'_>],
) -> Carried {
    let private_input = private_input(logs_dir, action);
    let mut outcome = private_input.map_or_else(decide, |why| super::refused(None, why));
    let mut what = describe(action, &outcome);
    render(action, &mut outcome);
    let mut reason = reason_of(action);
    if let Outcome::Proposed { command, refused } = &mut outcome {
        let private_command = command
            .as_deref()
            .and_then(|command| super::private::exposes(logs_dir, command));
        if let Some(why) = private_command {
            *command = None;
            *refused = Some(why.to_owned());
        }
        if command.is_none()
            && (private_input.is_some()
                || private_command.is_some()
                || refused.as_deref() == Some(OWNER_WITHHELD_COMMAND)
                || super::private::exposes(logs_dir, &what).is_some())
        {
            what = withheld_subject(logs_dir, action);
        }
    }
    withhold_reason(logs_dir, &mut reason, &mut outcome);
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

/// Keep only enough of a withheld proposal's subject to locate the action.
fn withheld_subject(logs_dir: &Path, action: &Action) -> String {
    let subject = match action {
        Action::Proposal(_) => return "a proposed command".into(),
        Action::Allowed(Allowed::File { repository, .. }) => format!("file {repository}"),
        Action::Allowed(Allowed::Comment { issue, .. }) => format!("comment on {issue}"),
        Action::Remote { machine, .. } => format!("a steward action on {machine}"),
        Action::Allowed(_) | Action::Unrecognised(_) => return "a steward action".into(),
    };
    if super::private::exposes(logs_dir, &subject).is_some() {
        return "a steward action".into();
    }
    subject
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

/// Look at the original text because Bash escaping can obscure a match that
/// spans a line break in the rendered command.
fn private_input(logs_dir: &Path, action: &Action) -> Option<&'static str> {
    match action {
        Action::Allowed(Allowed::File { title, body, .. }) => {
            super::private::exposes(logs_dir, &format!("{title}\n{body}"))
        }
        Action::Allowed(Allowed::Comment { body, .. }) => super::private::exposes(logs_dir, body),
        Action::Allowed(_)
        | Action::Remote { .. }
        | Action::Proposal(_)
        | Action::Unrecognised(_) => None,
    }
}

/// Withhold a proposal's reason when it quotes private Security text. A
/// paired machine's refused retry or rerun has the returned command in its
/// refusal reason, so that whole reason is withheld too. The result does not
/// remove only the command.
fn withhold_reason(logs_dir: &Path, reason: &mut String, outcome: &mut Outcome) {
    let Outcome::Proposed { refused, .. } = outcome else {
        return;
    };
    if let Some(why) = super::private::exposes(logs_dir, reason) {
        *reason = format!("Reason withheld because {why}");
    }
    if let Some(why) = refused
        .as_deref()
        .and_then(|text| super::private::exposes(logs_dir, text))
    {
        *refused = Some(format!("Reason withheld because {why}"));
    }
}
