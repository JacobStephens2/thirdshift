//! A held write: an issue a tick would file, or a comment it would post,
//! held for the Day shift as a Steward question carrying the exact `gh`
//! command. The question's id comes from the write itself, so a later tick
//! that holds the same write asks the same question: an issue by its
//! repository and title, the way a tick already knows one filed, and a
//! comment by its issue and body. Its text holds only what thirdshift says
//! of the write, never the session's reason, which stays on the action's
//! `Proposed:` line: a reworded reason is the same question, and a
//! Dismissal of it still holds.

use sha2::{Digest, Sha256};

use crate::steward::output::{Allowed, Question, issue_reference, repository_reference};

/// What a held issue's question id starts with.
const FILE_PREFIX: &str = "held-file-";
/// What a held comment's question id starts with.
const COMMENT_PREFIX: &str = "held-comment-";
/// How many hex digits of the write's digest the id keeps.
const DIGITS: usize = 32;

/// The question that holds `allowed`'s `command` for the Day shift, when
/// `allowed` is a write. `flagged` is why the write would go outside the
/// fleet, if it would, as the Day shift may see it.
pub(super) fn question(
    allowed: &Allowed,
    command: &str,
    flagged: Option<&str>,
) -> Option<Question> {
    let (id, what, verb) = match allowed {
        Allowed::File {
            repository, title, ..
        } => (
            file_id(repository, title),
            format!("file an issue in {repository} at needs-triage, titled: {title}"),
            "file it",
        ),
        Allowed::Comment { issue, body, .. } => (
            comment_id(issue, body),
            format!("comment on {issue}"),
            "post it",
        ),
        Allowed::Retry { .. }
        | Allowed::Rerun { .. }
        | Allowed::Dismiss { .. }
        | Allowed::Label { .. } => return None,
    };
    let mut text = format!("The steward would {what}\n");
    if let Some(flagged) = flagged {
        text += &format!("Flagged: {flagged}\n");
    }
    text += &format!(
        "Run the proposed command to {verb}, dismiss this question, or answer what should happen instead."
    );
    Some(Question {
        id,
        question: text,
        command: Some(command.to_owned()),
    })
}

/// A held issue's id: its repository, any case, and its exact title.
fn file_id(repository: &str, title: &str) -> String {
    let repository =
        repository_reference(repository).map_or_else(|_| repository.to_owned(), |repo| repo.slug());
    id(
        FILE_PREFIX,
        &format!("{}\0{title}", repository.to_ascii_lowercase()),
    )
}

/// A held comment's id: its issue, however it is spelled, and its exact body.
fn comment_id(issue: &str, body: &str) -> String {
    let issue = issue_reference(issue).map_or_else(
        |_| issue.to_ascii_lowercase(),
        |issue| issue.identity().to_string(),
    );
    id(COMMENT_PREFIX, &format!("{issue}\0{body}"))
}

fn id(prefix: &str, write: &str) -> String {
    let digest = format!("{:x}", Sha256::digest(write.as_bytes()));
    format!("{prefix}{}", &digest[..DIGITS])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(repository: &str, title: &str, body: &str) -> Allowed {
        Allowed::File {
            repository: repository.into(),
            title: title.into(),
            body: body.into(),
            reason: "Why.".into(),
        }
    }

    fn comment(issue: &str, body: &str) -> Allowed {
        Allowed::Comment {
            issue: issue.into(),
            body: body.into(),
            reason: "Why.".into(),
        }
    }

    fn id_of(allowed: &Allowed) -> String {
        question(allowed, "gh issue", None).unwrap().id
    }

    #[test]
    fn the_same_write_asks_the_same_question() {
        let quota = file("acme/widgets", "Quota floors", "Seen at 10:58.");
        assert_eq!(
            id_of(&quota),
            id_of(&file(
                "Acme/Widgets",
                "Quota floors",
                "Seen again at 11:58."
            ))
        );
        assert_ne!(
            id_of(&quota),
            id_of(&file(
                "acme/widgets",
                "Quota floors hourly",
                "Seen at 10:58."
            ))
        );
        assert_ne!(
            id_of(&quota),
            id_of(&file("acme/gadgets", "Quota floors", "Seen at 10:58."))
        );
        let evidence = comment("acme/widgets#8", "Refused twice.");
        assert_eq!(
            id_of(&evidence),
            id_of(&comment(
                "https://github.com/Acme/widgets/issues/8",
                "Refused twice."
            ))
        );
        assert_ne!(
            id_of(&evidence),
            id_of(&comment("acme/widgets#8", "Refused three times."))
        );
        assert_ne!(
            id_of(&evidence),
            id_of(&comment("acme/widgets#9", "Refused twice."))
        );
    }

    #[test]
    fn a_reworded_reason_asks_the_same_question() {
        let quota = |reason: &str| Allowed::File {
            repository: "acme/widgets".into(),
            title: "Quota floors".into(),
            body: "Body.".into(),
            reason: reason.into(),
        };
        assert_eq!(
            question(&quota("A pattern."), "gh issue create", None),
            question(&quota("Seen a third time."), "gh issue create", None)
        );
    }

    #[test]
    fn a_held_write_is_a_valid_question_carrying_its_command() {
        let held = question(
            &file("acme/widgets", "Quota floors", "Body."),
            "gh issue create --repo acme/widgets",
            Some("the fleet doesn't cover acme/widgets"),
        )
        .unwrap();
        assert!(held.id.starts_with(FILE_PREFIX) && held.id.len() <= 64);
        assert!(
            held.id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        );
        assert_eq!(
            held.command.as_deref(),
            Some("gh issue create --repo acme/widgets")
        );
        assert!(held.question.contains("Quota floors"), "{}", held.question);
        assert!(
            held.question
                .contains("Flagged: the fleet doesn't cover acme/widgets"),
            "{}",
            held.question
        );
        let retry = Allowed::Retry {
            row: "acme/widgets#8".into(),
            reason: "Why.".into(),
        };
        assert_eq!(question(&retry, "thirdshift retry", None), None);
    }
}
