//! The Trusted account rule, shared by every path that starts work.
//!
//! The rule reads GitHub only through [`Reads`], each read made only when the
//! check reaches it: the author first, then the latest `ready-for-agent`
//! labelling, then the edits, body before title, stopping at the first
//! failure.

use std::{collections::BTreeMap, fmt};

use anyhow::Result;
use chrono::{DateTime, Utc};

use crate::issue::IssueUrl;
use crate::labels::Label;

/// The first trust check an issue failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UntrustedIssue {
    Author,
    NeverReady,
    ReadyLabel,
    /// Its `IssueText` was edited, after it was last marked ready, by an account
    /// that is not a Trusted account.
    Edited(IssueText),
}

impl fmt::Display for UntrustedIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Author => f.write_str("issue author is not a Trusted account"),
            Self::NeverReady => f.write_str("has never been labelled ready-for-agent"),
            Self::ReadyLabel => {
                f.write_str("most recent ready-for-agent label actor is not a Trusted account")
            }
            Self::Edited(edit) => write!(
                f,
                "{edit} edited after it was marked ready by an account that is not a Trusted account"
            ),
        }
    }
}

/// The part of an issue an edit changed: its body or its title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueText {
    Body,
    Title,
}

impl fmt::Display for IssueText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Body => "body",
            Self::Title => "title",
        })
    }
}

/// Why a linked closing issue must not be handed to a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UntrustedClosingIssue {
    Author,
    Edited(IssueText),
}

impl fmt::Display for UntrustedClosingIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Author => f.write_str("author is not a Trusted account"),
            Self::Edited(text) => {
                write!(
                    f,
                    "{text} edited by an account that is not a Trusted account"
                )
            }
        }
    }
}

/// An issue that cannot be used as a linked closing issue.
#[derive(Debug)]
pub struct UnusableClosingIssue {
    issue: IssueUrl,
    why: UntrustedClosingIssue,
}

impl UnusableClosingIssue {
    pub(crate) fn new(issue: &IssueUrl, why: UntrustedClosingIssue) -> Self {
        Self {
            issue: issue.clone(),
            why,
        }
    }
}

impl fmt::Display for UnusableClosingIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}/{}#{} {}; starting no further session",
            self.issue.owner, self.issue.repo, self.issue.number, self.why
        )
    }
}

impl std::error::Error for UnusableClosingIssue {}

/// An issue's author: their `authorAssociation` with its repository, and
/// their login if GitHub still knows the account.
#[derive(Clone, Debug)]
pub struct Author {
    pub association: String,
    pub login: Option<String>,
}

/// A `ready-for-agent` labelling or an edit of an issue: the account that
/// made it, if GitHub still knows it, and when.
#[derive(Clone, Debug)]
pub struct Action {
    pub actor: Option<String>,
    pub at: DateTime<Utc>,
}

/// What the rule reads of GitHub about an issue.
pub trait Reads {
    /// The author's login and association, from the same read.
    fn author(&self, issue: &IssueUrl) -> Result<Author>;
    /// Every `ready-for-agent` labelling of `issue`, oldest first.
    fn ready_labellings(&self, issue: &IssueUrl) -> Result<Vec<Action>>;
    /// Every edit of `issue`'s `text`, each read only when
    /// the rule reaches it: an unreadable edit after the first untrusted
    /// one cannot fail the check.
    fn edits(
        &self,
        issue: &IssueUrl,
        text: IssueText,
    ) -> Result<impl Iterator<Item = Result<Action>>>;
    /// Whether `login` is a collaborator on `issue`'s repository, a member
    /// of the organization that owns it, or the account thirdshift's own
    /// credentials act as.
    fn is_member(&self, issue: &IssueUrl, login: &str) -> Result<bool>;
}

/// The named-author exception, if needed, for one issue. It gives the issue's
/// own author permission to edit and comment on it.
#[derive(Clone, Copy)]
pub struct IssueAuthor<'a> {
    issue: &'a IssueUrl,
    named: Option<&'a str>,
}

impl<'a> IssueAuthor<'a> {
    pub fn authorize(
        reads: &impl Reads,
        issue: &'a IssueUrl,
        authors: &'a [String],
    ) -> Result<Option<Self>> {
        let author = reads.author(issue)?;
        if trusted_association(&author.association) {
            return Ok(Some(Self::repository(issue)));
        }
        let Some(login) = author.login else {
            return Ok(None);
        };
        if let Some(named) = authors
            .iter()
            .find(|named| named.eq_ignore_ascii_case(&login))
        {
            return Ok(Some(Self::from_run(issue, Some(named))));
        }
        // Membership, including the account thirdshift acts as, is trusted
        // without the named-author exception.
        let mut check = Check::new(reads, None);
        if check.trusted_actor(issue, &login)? {
            return Ok(Some(Self::repository(issue)));
        }
        Ok(None)
    }

    pub fn repository(issue: &'a IssueUrl) -> Self {
        Self::from_run(issue, None)
    }

    /// Restore the authorization already selected when the run was dispatched.
    pub(crate) fn from_run(issue: &'a IssueUrl, named: Option<&'a str>) -> Self {
        Self { issue, named }
    }

    pub fn issue(self) -> &'a IssueUrl {
        self.issue
    }

    pub fn named(self) -> Option<&'a str> {
        self.named
    }

    /// Check the latest Ready label and all edits since that label. A direct
    /// command can proceed without a Trusted latest label after checking edits
    /// since the last Trusted label. With no Trusted label, check all edits for
    /// a named author.
    pub fn ready_trust(self, reads: &impl Reads, direct: bool) -> Result<Option<UntrustedIssue>> {
        let issue = self.issue;
        let mut check = Check::new(reads, self.named);
        let labels = reads.ready_labellings(issue)?;
        let mut failure = UntrustedIssue::NeverReady;
        let mut since = None;
        for Action { actor, at } in labels.into_iter().rev() {
            if let Some(actor) = actor
                && check.trusted_actor(issue, &actor)?
            {
                since = Some(at);
                break;
            }
            failure = UntrustedIssue::ReadyLabel;
            if !direct {
                return Ok(Some(failure));
            }
        }
        if (since.is_some() || (direct && self.named().is_some()))
            && let Some(edit) = check.untrusted_edit(issue, since)?
        {
            return Ok(Some(UntrustedIssue::Edited(edit)));
        }
        if since.is_none() || failure == UntrustedIssue::ReadyLabel {
            return Ok(Some(failure));
        }
        Ok(None)
    }

    /// A Ticket uses the later Trusted Ready labelling of itself and its Spec.
    pub fn ticket_trust(
        self,
        reads: &impl Reads,
        spec: &IssueUrl,
    ) -> Result<Option<UntrustedIssue>> {
        let ticket = self.issue;
        let mut check = Check::new(reads, self.named);
        let since = check
            .trusted_ready_at(ticket)?
            .max(check.trusted_ready_at(spec)?);
        Ok(check
            .untrusted_edit(ticket, since)?
            .map(UntrustedIssue::Edited))
    }

    /// An unknown edit actor or an edit by an account outside this issue's
    /// authorization stops the run. A missing cutoff checks every edit.
    pub fn untrusted_edit(
        self,
        reads: &impl Reads,
        since: Option<DateTime<Utc>>,
    ) -> Result<Option<IssueText>> {
        Check::new(reads, self.named).untrusted_edit(self.issue, since)
    }

    /// Check for edits before handing an issue back. Only a Trusted account's
    /// Ready labelling can set the cutoff.
    pub fn untrusted_edit_since_ready(self, reads: &impl Reads) -> Result<Option<IssueText>> {
        let mut check = Check::new(reads, self.named);
        let since = check.trusted_ready_at(self.issue)?;
        check.untrusted_edit(self.issue, since)
    }
}

/// Whether `issue`'s author is a Trusted account: by association, else, as
/// for an actor, by membership or as the account thirdshift acts as.
pub fn trusted_author(reads: &impl Reads, issue: &IssueUrl) -> Result<bool> {
    let mut check = Check::new(reads, None);
    check.trusted_author(issue)
}

/// The first edit to `issue`'s body or title made after `since`, or ever
/// if `since` is `None`, by an account that is not a Trusted account, if
/// there is one. An edit whose account GitHub no longer knows counts.
pub fn untrusted_edit(
    reads: &impl Reads,
    issue: &IssueUrl,
    since: Option<DateTime<Utc>>,
) -> Result<Option<IssueText>> {
    let mut check = Check::new(reads, None);
    check.untrusted_edit(issue, since)
}

/// Check a linked closing issue: its author must be a Trusted account, and
/// no account that is not one may have edited its title or body. The author
/// is read first; edits are read only after that passes, body before title.
/// `None` means the issue may be used.
pub fn closing_issue_trust(
    reads: &impl Reads,
    issue: &IssueUrl,
) -> Result<Option<UntrustedClosingIssue>> {
    let mut check = Check::new(reads, None);
    if !check.trusted_author(issue)? {
        return Ok(Some(UntrustedClosingIssue::Author));
    }
    Ok(check
        .untrusted_edit(issue, None)?
        .map(UntrustedClosingIssue::Edited))
}

/// Whether an author's `authorAssociation` with the repository makes them a
/// Trusted account: its owner, a member of the organization that owns it, or
/// a collaborator on it.
pub fn trusted_association(association: &str) -> bool {
    matches!(association, "OWNER" | "MEMBER" | "COLLABORATOR")
}

/// Named authors and the roles thirdshift may apply to their issues, for one Triage run.
#[derive(Default)]
pub struct TriageAuthors(BTreeMap<String, Vec<Label>>);

impl TriageAuthors {
    pub fn add(&mut self, login: &str, roles: &[Label]) {
        self.0
            .entry(login.to_ascii_lowercase())
            .or_insert_with(|| roles.to_vec());
    }

    pub fn roles(&self, login: &str) -> Option<&[Label]> {
        self.0.get(&login.to_ascii_lowercase()).map(Vec::as_slice)
    }
}

/// How the existing issue passed its Triage trust check.
#[derive(Debug, PartialEq, Eq)]
pub enum TriageTrust {
    Repository,
    Named(String),
    Untrusted(UntrustedClosingIssue),
}

pub fn triage_issue_trust(
    reads: &impl Reads,
    issue: &IssueUrl,
    authors: &TriageAuthors,
) -> Result<TriageTrust> {
    let author = reads.author(issue)?;
    let named = if trusted_association(&author.association) {
        None
    } else if let Some(login) = author.login.filter(|login| authors.roles(login).is_some()) {
        Some(login)
    } else {
        let mut check = Check::new(reads, None);
        if !check.trusted_author(issue)? {
            return Ok(TriageTrust::Untrusted(UntrustedClosingIssue::Author));
        }
        if let Some(text) = check.untrusted_edit(issue, None)? {
            return Ok(TriageTrust::Untrusted(UntrustedClosingIssue::Edited(text)));
        }
        return Ok(TriageTrust::Repository);
    };
    let mut check = Check::new(reads, named.as_deref());
    if let Some(text) = check.untrusted_edit(issue, None)? {
        return Ok(TriageTrust::Untrusted(UntrustedClosingIssue::Edited(text)));
    }
    Ok(named.map_or(TriageTrust::Repository, TriageTrust::Named))
}

/// One top-level check, with each account it has found trusted so far.
struct Check<'a, R> {
    reads: &'a R,
    named_author: Option<&'a str>,
    /// Each account found trusted, with the repository it is trusted on.
    trusted: Vec<(String, String)>,
}

impl<'a, R: Reads> Check<'a, R> {
    fn new(reads: &'a R, named_author: Option<&'a str>) -> Self {
        Self {
            reads,
            named_author,
            trusted: Vec::new(),
        }
    }

    /// An author with no trusted association, such as a GitHub App's bot,
    /// is still trusted by membership, as an actor is.
    fn trusted_author(&mut self, issue: &IssueUrl) -> Result<bool> {
        let author = self.reads.author(issue)?;
        if trusted_association(&author.association) {
            return Ok(true);
        }
        match author.login {
            Some(login) => self.trusted_actor(issue, &login),
            None => Ok(false),
        }
    }

    fn untrusted_edit(
        &mut self,
        issue: &IssueUrl,
        since: Option<DateTime<Utc>>,
    ) -> Result<Option<IssueText>> {
        for text in [IssueText::Body, IssueText::Title] {
            for edit in self.reads.edits(issue, text)? {
                let edit = edit?;
                if since.is_some_and(|since| edit.at <= since) {
                    continue;
                }
                let Some(actor) = edit.actor else {
                    return Ok(Some(text));
                };
                if !self
                    .named_author
                    .is_some_and(|login| login.eq_ignore_ascii_case(&actor))
                    && !self.trusted_actor(issue, &actor)?
                {
                    return Ok(Some(text));
                }
            }
        }
        Ok(None)
    }

    /// When `issue` was last labelled ready-for-agent by a Trusted account,
    /// if it ever was.
    fn trusted_ready_at(&mut self, issue: &IssueUrl) -> Result<Option<DateTime<Utc>>> {
        for labelling in self.reads.ready_labellings(issue)?.into_iter().rev() {
            if let Some(actor) = &labelling.actor
                && self.trusted_actor(issue, actor)?
            {
                return Ok(Some(labelling.at));
            }
        }
        Ok(None)
    }

    /// Labellings and edits have no author association: the repository's
    /// owner is trusted, and anyone else only by actual membership.
    fn trusted_actor(&mut self, issue: &IssueUrl, actor: &str) -> Result<bool> {
        if actor.eq_ignore_ascii_case(&issue.owner) {
            return Ok(true);
        }
        let repo = issue.repo_slug();
        if self.trusted.iter().any(|(known_repo, known)| {
            known_repo.eq_ignore_ascii_case(&repo) && known.eq_ignore_ascii_case(actor)
        }) {
            return Ok(true);
        }
        if !self.reads.is_member(issue, actor)? {
            return Ok(false);
        }
        self.trusted.push((repo, actor.to_string()));
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use anyhow::bail;

    use super::*;

    const ISSUE: u64 = 7;
    const SPEC: u64 = 20;

    fn url(number: u64) -> IssueUrl {
        IssueUrl::parse(&format!("https://github.com/acme/widgets/issues/{number}")).unwrap()
    }

    #[test]
    fn triage_matches_the_whole_named_login_and_keeps_its_own_edits() {
        let issue = url(ISSUE);
        let mut authors = TriageAuthors::default();
        authors.add("Intake[bot]", &[]);
        for (login, expected, looked_up) in [
            (
                "INTAKE[bot]",
                TriageTrust::Named("INTAKE[bot]".into()),
                Vec::new(),
            ),
            (
                "intake",
                TriageTrust::Untrusted(UntrustedClosingIssue::Author),
                vec!["intake".to_string()],
            ),
            (
                "other-intake[bot]",
                TriageTrust::Untrusted(UntrustedClosingIssue::Author),
                vec!["other-intake[bot]".to_string()],
            ),
        ] {
            let reads = InMemory::with(Issue {
                association: Some("NONE"),
                author: Some(login),
                body_edits: vec![by("intake[BOT]", 1)],
                title_edits: vec![by("Intake[bot]", 2)],
                ..Issue::default()
            });
            assert_eq!(
                triage_issue_trust(&reads, &issue, &authors).unwrap(),
                expected
            );
            // A named author needs no membership read. A near miss is still
            // checked as an actor, including the account thirdshift acts as.
            assert_eq!(*reads.looked_up.borrow(), looked_up);
        }
    }

    #[test]
    fn another_named_author_cannot_edit_the_named_authors_issue() {
        let mut authors = TriageAuthors::default();
        authors.add("intake[bot]", &[]);
        authors.add("other[bot]", &[]);
        let reads = InMemory::with(Issue {
            association: Some("NONE"),
            author: Some("intake[bot]"),
            body_edits: vec![by("other[bot]", 1)],
            ..Issue::default()
        });
        assert_eq!(
            triage_issue_trust(&reads, &url(ISSUE), &authors).unwrap(),
            TriageTrust::Untrusted(UntrustedClosingIssue::Edited(IssueText::Body))
        );
    }

    fn at(day: u32) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(&format!("2020-01-{day:02}T00:00:00Z"))
            .unwrap()
            .to_utc()
    }

    fn by(actor: &str, day: u32) -> Action {
        Action {
            actor: Some(actor.to_string()),
            at: at(day),
        }
    }

    fn unknown(day: u32) -> Action {
        Action {
            actor: None,
            at: at(day),
        }
    }

    /// An issue's facts as GitHub would give them.
    #[derive(Default)]
    struct Issue {
        association: Option<&'static str>,
        author: Option<&'static str>,
        labellings: Vec<Action>,
        body_edits: Vec<Action>,
        title_edits: Vec<Action>,
    }

    /// Reads from memory: `reader` and `member` are members, everyone else
    /// is not, and `broken` fails its membership read. Every membership read
    /// is recorded in `looked_up`.
    #[derive(Default)]
    struct InMemory {
        issues: HashMap<u64, Issue>,
        looked_up: RefCell<Vec<String>>,
        edits_read: RefCell<Vec<IssueText>>,
    }

    impl InMemory {
        fn with(issue: Issue) -> Self {
            Self::default().and(ISSUE, issue)
        }

        fn and(mut self, number: u64, issue: Issue) -> Self {
            self.issues.insert(number, issue);
            self
        }

        fn issue(&self, issue: &IssueUrl) -> &Issue {
            &self.issues[&issue.number]
        }
    }

    impl Reads for InMemory {
        fn author(&self, issue: &IssueUrl) -> Result<Author> {
            let issue = self.issue(issue);
            Ok(Author {
                association: issue.association.unwrap_or("OWNER").into(),
                login: issue.author.map(String::from),
            })
        }

        fn ready_labellings(&self, issue: &IssueUrl) -> Result<Vec<Action>> {
            Ok(self.issue(issue).labellings.clone())
        }

        fn edits(
            &self,
            issue: &IssueUrl,
            text: IssueText,
        ) -> Result<impl Iterator<Item = Result<Action>>> {
            self.edits_read.borrow_mut().push(text);
            let issue = self.issue(issue);
            let edits = match text {
                IssueText::Body => issue.body_edits.clone(),
                IssueText::Title => issue.title_edits.clone(),
            };
            Ok(edits.into_iter().map(Ok))
        }

        fn is_member(&self, _issue: &IssueUrl, login: &str) -> Result<bool> {
            self.looked_up.borrow_mut().push(login.to_string());
            match login {
                "reader" | "member" => Ok(true),
                "broken" => bail!("could not check Trusted account membership"),
                _ => Ok(false),
            }
        }
    }

    /// An issue by a Trusted author, last marked ready by `reader` on day 1.
    fn ready() -> Issue {
        Issue {
            labellings: vec![by("reader", 1)],
            ..Issue::default()
        }
    }

    fn readiness(reads: &InMemory) -> Result<Option<UntrustedIssue>> {
        let issue = url(ISSUE);
        match IssueAuthor::authorize(reads, &issue, &[])? {
            Some(author) => author.ready_trust(reads, false),
            None => Ok(Some(UntrustedIssue::Author)),
        }
    }

    fn issue_trust_of(reads: &InMemory) -> Option<UntrustedIssue> {
        readiness(reads).unwrap()
    }

    fn ticket_trust_of(reads: &InMemory) -> Option<UntrustedIssue> {
        let ticket = url(ISSUE);
        match IssueAuthor::authorize(reads, &ticket, &[]).unwrap() {
            Some(author) => author.ticket_trust(reads, &url(SPEC)).unwrap(),
            None => Some(UntrustedIssue::Author),
        }
    }

    /// A GitHub App's bot has no trusted association on the issues it
    /// opens, but the rule trusts it as it would trust it as an actor.
    #[test]
    fn an_author_with_no_trusted_association_is_trusted_by_membership() {
        let reads = InMemory::with(Issue {
            association: Some("NONE"),
            author: Some("member"),
            ..ready()
        });
        assert_eq!(issue_trust_of(&reads), None);

        let reads = InMemory::with(Issue {
            association: Some("NONE"),
            author: Some("outsider"),
            ..ready()
        });
        assert_eq!(issue_trust_of(&reads), Some(UntrustedIssue::Author));
        assert_eq!(*reads.looked_up.borrow(), ["outsider"]);
        assert!(reads.edits_read.borrow().is_empty());
    }

    #[test]
    fn an_issue_by_an_untrusted_author_is_untrusted_without_reading_further() {
        for association in ["NONE", "CONTRIBUTOR", "FIRST_TIME_CONTRIBUTOR"] {
            let reads = InMemory::with(Issue {
                association: Some(association),
                ..ready()
            });

            assert_eq!(issue_trust_of(&reads), Some(UntrustedIssue::Author));
            assert!(reads.looked_up.borrow().is_empty());
            assert!(reads.edits_read.borrow().is_empty());
        }
    }

    #[test]
    fn trusted_associations_are_the_owner_members_and_collaborators() {
        for association in ["OWNER", "MEMBER", "COLLABORATOR"] {
            assert!(trusted_association(association), "{association}");
        }
        for association in ["CONTRIBUTOR", "NONE", "owner", ""] {
            assert!(!trusted_association(association), "{association}");
        }
    }

    #[test]
    fn an_issue_never_labelled_ready_is_untrusted() {
        let reads = InMemory::with(Issue::default());

        let reason = issue_trust_of(&reads).unwrap();
        assert_eq!(reason, UntrustedIssue::NeverReady);
        assert_eq!(
            reason.to_string(),
            "has never been labelled ready-for-agent"
        );
        assert!(reads.edits_read.borrow().is_empty());
    }

    #[test]
    fn a_latest_labelling_with_no_actor_is_untrusted() {
        let reads = InMemory::with(Issue {
            labellings: vec![by("acme", 1), unknown(2)],
            ..Issue::default()
        });

        assert_eq!(issue_trust_of(&reads), Some(UntrustedIssue::ReadyLabel));
    }

    #[test]
    fn a_latest_labelling_by_an_untrusted_actor_is_untrusted_after_an_earlier_trusted_one() {
        let reads = InMemory::with(Issue {
            labellings: vec![by("acme", 1), by("outsider", 2)],
            ..Issue::default()
        });

        assert_eq!(issue_trust_of(&reads), Some(UntrustedIssue::ReadyLabel));
        assert!(reads.edits_read.borrow().is_empty());
    }

    #[test]
    fn a_waiting_spec_counts_edits_since_its_last_trusted_labelling_not_a_later_untrusted_one() {
        let reads = InMemory::with(Issue {
            labellings: vec![by("reader", 1), by("outsider", 3)],
            body_edits: vec![by("outsider", 2)],
            ..Issue::default()
        });

        assert_eq!(
            IssueAuthor::repository(&url(ISSUE))
                .untrusted_edit_since_ready(&reads)
                .unwrap(),
            Some(IssueText::Body)
        );
    }

    #[test]
    fn a_waiting_spec_ignores_edits_before_its_last_trusted_labelling() {
        let reads = InMemory::with(Issue {
            labellings: vec![by("reader", 2)],
            title_edits: vec![by("outsider", 1), by("member", 3)],
            ..Issue::default()
        });

        assert_eq!(
            IssueAuthor::repository(&url(ISSUE))
                .untrusted_edit_since_ready(&reads)
                .unwrap(),
            None
        );
    }

    #[test]
    fn a_latest_trusted_labelling_supersedes_an_earlier_untrusted_one() {
        let reads = InMemory::with(Issue {
            labellings: vec![by("outsider", 1), by("reader", 2)],
            ..Issue::default()
        });

        assert_eq!(issue_trust_of(&reads), None);
    }

    #[test]
    fn edits_at_or_before_the_labelling_are_ignored() {
        let reads = InMemory::with(Issue {
            body_edits: vec![by("outsider", 1), unknown(1)],
            title_edits: vec![by("outsider", 1)],
            ..ready()
        });

        assert_eq!(issue_trust_of(&reads), None);
        assert_eq!(*reads.looked_up.borrow(), ["reader"]);
    }

    #[test]
    fn an_edit_after_the_labelling_by_a_trusted_account_leaves_it_trusted() {
        let reads = InMemory::with(Issue {
            body_edits: vec![by("member", 2), by("ACME", 3)],
            title_edits: vec![by("reader", 2)],
            ..ready()
        });

        assert_eq!(issue_trust_of(&reads), None);
    }

    #[test]
    fn an_edit_after_the_labelling_by_an_untrusted_or_unknown_account_is_untrusted() {
        for edit in [by("outsider", 2), unknown(2)] {
            let reads = InMemory::with(Issue {
                body_edits: vec![edit],
                ..ready()
            });

            assert_eq!(
                issue_trust_of(&reads),
                Some(UntrustedIssue::Edited(IssueText::Body))
            );
            assert_eq!(
                *reads.edits_read.borrow(),
                [IssueText::Body],
                "no title edits read after a failing body edit"
            );
        }
    }

    #[test]
    fn a_title_edit_after_the_labelling_by_an_untrusted_account_is_untrusted() {
        let reads = InMemory::with(Issue {
            body_edits: vec![by("reader", 2)],
            title_edits: vec![by("outsider", 3)],
            ..ready()
        });

        assert_eq!(
            issue_trust_of(&reads),
            Some(UntrustedIssue::Edited(IssueText::Title))
        );
        assert_eq!(
            *reads.edits_read.borrow(),
            [IssueText::Body, IssueText::Title]
        );
    }

    #[test]
    fn a_ticket_counts_edits_since_the_later_of_its_own_and_its_specs_trusted_labellings() {
        for (ticket_labellings, spec_labellings, trusted) in [
            // The Spec's labelling is later than the Ticket's.
            (vec![by("acme", 1)], vec![by("acme", 3)], true),
            // The Ticket's own labelling is later than the Spec's.
            (vec![by("acme", 3)], vec![by("acme", 1)], true),
            // Neither's labelling is late enough.
            (vec![by("acme", 1)], vec![by("acme", 1)], false),
            // Only trusted labellings count, not a later untrusted one.
            (vec![], vec![by("acme", 1), by("outsider", 4)], false),
        ] {
            let reads = InMemory::with(Issue {
                labellings: ticket_labellings,
                body_edits: vec![by("outsider", 2)],
                ..Issue::default()
            })
            .and(
                SPEC,
                Issue {
                    labellings: spec_labellings,
                    ..Issue::default()
                },
            );

            let expected = (!trusted).then_some(UntrustedIssue::Edited(IssueText::Body));
            assert_eq!(ticket_trust_of(&reads), expected);
        }
    }

    #[test]
    fn a_ticket_with_no_trusted_labelling_counts_every_edit() {
        for (ticket_labellings, edit, trusted) in [
            (vec![], by("outsider", 1), false),
            (vec![by("outsider", 3)], by("outsider", 1), false),
            (vec![], by("reader", 1), true),
        ] {
            let reads = InMemory::with(Issue {
                labellings: ticket_labellings,
                title_edits: vec![edit],
                ..Issue::default()
            })
            .and(SPEC, Issue::default());

            let expected = (!trusted).then_some(UntrustedIssue::Edited(IssueText::Title));
            assert_eq!(ticket_trust_of(&reads), expected);
        }
    }

    #[test]
    fn a_ticket_by_an_untrusted_author_is_untrusted() {
        let reads = InMemory::with(Issue {
            association: Some("NONE"),
            ..Issue::default()
        })
        .and(SPEC, ready());

        assert_eq!(ticket_trust_of(&reads), Some(UntrustedIssue::Author));
        assert!(reads.looked_up.borrow().is_empty());
    }

    #[test]
    fn the_repository_owner_is_trusted_in_any_case_with_no_read() {
        let reads = InMemory::with(Issue {
            labellings: vec![by("ACME", 1)],
            body_edits: vec![by("Acme", 2)],
            title_edits: vec![by("acme", 2)],
            ..Issue::default()
        });

        assert_eq!(issue_trust_of(&reads), None);
        assert!(reads.looked_up.borrow().is_empty());
    }

    #[test]
    fn an_account_found_trusted_is_not_looked_up_again_within_one_check() {
        let reads = InMemory::with(Issue {
            labellings: vec![by("reader", 1)],
            body_edits: vec![by("reader", 2), by("READER", 3)],
            title_edits: vec![by("reader", 2), by("member", 3), by("member", 4)],
            ..Issue::default()
        });

        assert_eq!(issue_trust_of(&reads), None);
        assert_eq!(*reads.looked_up.borrow(), ["reader", "member"]);
    }

    #[test]
    fn a_failed_read_propagates_and_never_grants_trust() {
        for issue in [
            Issue {
                labellings: vec![by("broken", 1)],
                ..Issue::default()
            },
            Issue {
                body_edits: vec![by("broken", 2)],
                ..ready()
            },
        ] {
            let reads = InMemory::with(issue);

            let error = readiness(&reads).unwrap_err();

            assert!(
                format!("{error:#}").contains("could not check Trusted account membership"),
                "{error:#}"
            );
        }
    }

    #[test]
    fn untrusted_edit_with_no_time_counts_every_edit() {
        let reads = InMemory::with(Issue {
            title_edits: vec![by("outsider", 1)],
            ..Issue::default()
        });

        assert_eq!(
            IssueAuthor::repository(&url(ISSUE))
                .untrusted_edit(&reads, None)
                .unwrap(),
            Some(IssueText::Title)
        );
        assert_eq!(
            IssueAuthor::repository(&url(ISSUE))
                .untrusted_edit(&reads, Some(at(1)))
                .unwrap(),
            None
        );
    }

    #[test]
    fn a_linked_closing_issue_needs_a_trusted_author_before_its_edits_are_read() {
        for association in ["NONE", "CONTRIBUTOR", "FIRST_TIME_CONTRIBUTOR"] {
            let reads = InMemory::with(Issue {
                association: Some(association),
                body_edits: vec![by("outsider", 2)],
                ..Issue::default()
            });

            assert_eq!(
                closing_issue_trust(&reads, &url(ISSUE)).unwrap(),
                Some(UntrustedClosingIssue::Author)
            );
            assert!(reads.edits_read.borrow().is_empty());
        }
    }

    #[test]
    fn a_linked_closing_issue_refuses_any_untrusted_title_or_body_edit() {
        let body = InMemory::with(Issue {
            body_edits: vec![by("acme", 1), by("outsider", 2)],
            ..Issue::default()
        });
        assert_eq!(
            closing_issue_trust(&body, &url(ISSUE)).unwrap(),
            Some(UntrustedClosingIssue::Edited(IssueText::Body))
        );

        let title = InMemory::with(Issue {
            title_edits: vec![unknown(1)],
            ..Issue::default()
        });
        assert_eq!(
            closing_issue_trust(&title, &url(ISSUE)).unwrap(),
            Some(UntrustedClosingIssue::Edited(IssueText::Title))
        );
        assert_eq!(
            UnusableClosingIssue::new(&url(ISSUE), UntrustedClosingIssue::Edited(IssueText::Body))
                .to_string(),
            "acme/widgets#7 body edited by an account that is not a Trusted account; starting no further session"
        );
    }

    #[test]
    fn a_trusted_authors_edits_by_trusted_accounts_may_be_used() {
        let reads = InMemory::with(Issue {
            association: Some("COLLABORATOR"),
            body_edits: vec![by("reader", 1)],
            title_edits: vec![by("acme", 2)],
            ..Issue::default()
        });

        assert_eq!(closing_issue_trust(&reads, &url(ISSUE)).unwrap(), None);
    }

    #[test]
    fn closing_issue_stop_names_distinct_issues_with_the_same_number() {
        let urls = [
            "https://github.com/acme/widgets/issues/7",
            "https://github.com/acme/other/issues/7",
        ];
        let [first, second] = urls.map(|input| {
            let issue = IssueUrl::parse(input).unwrap();
            UnusableClosingIssue::new(&issue, UntrustedClosingIssue::Author).to_string()
        });
        assert!(first.starts_with("acme/widgets#7 "), "{first}");
        assert!(second.starts_with("acme/other#7 "), "{second}");
    }

    #[test]
    fn a_failed_membership_read_does_not_make_a_closing_issue_usable() {
        let reads = InMemory::with(Issue {
            body_edits: vec![by("broken", 1)],
            ..Issue::default()
        });

        let error = closing_issue_trust(&reads, &url(ISSUE)).unwrap_err();
        assert!(
            format!("{error:#}").contains("could not check Trusted account membership"),
            "{error:#}"
        );
    }
}
