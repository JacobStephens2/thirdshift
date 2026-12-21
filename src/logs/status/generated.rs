//! Inbox rows without a Command: a Reservation, an open Steward question and
//! a steward that has missed its ticks.
//!
//! Each producer observes its own evidence and decides whether a row is due,
//! then hands this module its typed payload, selector and start time. This
//! module supplies what is common to the three: the kind, state, group and
//! Needs you priority, from the payload and any Dismissal covering it. The
//! owning Console presents these rows directly, Dismissal takes its target
//! from them, and `status --json` serializes them at the Document seam.
//!
//! [`Timed`] observes the two kinds that come due with time, a Reservation
//! and missed Steward ticks, from one capture of the local Commands and its
//! clock: the Inbox takes their due rows, the Console watcher their next
//! wake. Steward questions come due when their file changes instead.

use std::path::PathBuf;

use chrono::{DateTime, Local};
use serde_json::{Map, Value, json};

use crate::config::UserConfig;
use crate::logs::dismiss::DismissalView;
use crate::logs::reading::{Entry, Group, NeedsYouKind, Snapshot};
pub(crate) use crate::steward::missed::FirstSeen;

/// The Needs you rows without a Command that come due with time, observed
/// at one capture time: each producer decides once whether its row is due
/// or when it will be.
pub(in crate::logs) struct Timed {
    reservations: crate::reservation::inbox::Observed,
    missed: crate::steward::missed::Missed,
}

impl Timed {
    /// Observe at `snapshot`'s capture time, with its oldest live Steward
    /// tick. `first_seen` says whether newly seen steward entries are recorded.
    pub(in crate::logs) fn observe(
        config: &UserConfig,
        snapshot: &Snapshot,
        first_seen: FirstSeen,
    ) -> Self {
        let now = snapshot.observed_at();
        Self {
            reservations: crate::reservation::inbox::observe(config, now.to_utc()),
            missed: crate::steward::missed::observe(
                config,
                live_steward_tick(snapshot),
                now,
                first_seen,
            ),
        }
    }

    /// The due Reservations' rows, each with the Dismissal covering it now.
    pub(in crate::logs) fn reservations(&self) -> Vec<Row> {
        self.reservations.rows()
    }

    /// The missed Steward ticks' row, while it is due.
    pub(in crate::logs) fn missed_ticks(&self) -> Option<Row> {
        self.missed.row()
    }

    /// The earliest time after the capture when a row comes due, if nothing
    /// else changes. Reads no Dismissal and prepares no row.
    pub(in crate::logs) fn next_change(&self) -> Option<DateTime<Local>> {
        self.reservations
            .next_change()
            .into_iter()
            .chain(self.missed.next_change())
            .min()
    }
}

/// When the oldest live steward tick of this account started.
fn live_steward_tick(snapshot: &Snapshot) -> Option<DateTime<Local>> {
    snapshot
        .entries()
        .iter()
        .filter_map(|entry| {
            let Entry::Record(command) = entry else {
                return None;
            };
            (command.account.is_none()
                && command.state == "live"
                && command.record.kind == "Steward tick")
                .then(|| DateTime::parse_from_rfc3339(&command.record.started_at).ok())?
        })
        .min()
        .map(|started| started.with_timezone(&Local))
}

/// One Inbox row no Command backs, as its producer observed it.
pub(crate) struct Row {
    selector: String,
    started_at: String,
    payload: Payload,
}

/// What each kind of row knows. A waiting Reservation or Steward question
/// carries where its Dismissal is kept; missed ticks have no Dismissal.
pub(in crate::logs) enum Payload {
    Reservation(Box<Reservation>, Dismissible),
    Question(Question, Dismissible),
    MissedTicks(MissedTicks),
}

/// A reservation that has blocked work for over a day.
pub(crate) struct Reservation {
    pub repository: String,
    /// The full observation, as `status --json` lists it.
    pub observation: crate::reservation::Observation,
    pub release_command: String,
    pub blocking: String,
    pub owner_description: String,
}

/// A Steward question still open: its `id`, its text, the command it
/// proposes and the file the Day shift answers it in.
pub(crate) struct Question {
    pub id: String,
    pub text: String,
    pub command: Option<String>,
    pub answer_in: Option<String>,
}

/// A steward that has missed three scheduled ticks in a row.
#[derive(serde::Deserialize)]
pub(crate) struct MissedTicks {
    /// The steward entries' schedules, in cron's local time.
    pub schedule: String,
    /// When the last completed tick started, in local time. `None` when no
    /// tick has completed.
    pub last_tick: Option<String>,
}

impl MissedTicks {
    /// What the row says, on one line: the owning machine's text can't
    /// start another.
    pub(in crate::logs) fn summary(&self) -> String {
        let since = match &self.last_tick {
            Some(last_tick) => format!(" since {}", crate::cronjobs::report_line(last_tick)),
            None => String::new(),
        };
        format!(
            "No steward tick has completed{since} · schedule {}",
            crate::cronjobs::report_line(&self.schedule)
        )
    }
}

/// Where a row's Dismissal is kept, and the Dismissal covering it now.
pub(in crate::logs) struct Dismissible {
    pub record: PathBuf,
    pub view: Option<DismissalView>,
}

impl Dismissible {
    /// The Dismissal kept beside `record` that names `selector` and covers
    /// the row's Needs you `kind`.
    fn read(record: PathBuf, selector: &str, kind: NeedsYouKind) -> Self {
        let view = crate::logs::dismiss::covering(&record, selector)
            .filter(|row| row.covers(kind.title()))
            .map(|row| row.view(None));
        Self { record, view }
    }
}

impl Row {
    /// A held reservation's row, with the file its Dismissal is kept beside.
    pub(crate) fn reservation(
        selector: String,
        started_at: String,
        reservation: Reservation,
        record: PathBuf,
    ) -> Self {
        let dismissal = Dismissible::read(record, &selector, NeedsYouKind::Reservation);
        Self {
            selector,
            started_at,
            payload: Payload::Reservation(Box::new(reservation), dismissal),
        }
    }

    /// An open Steward question's row, with the file its Dismissal is kept
    /// beside.
    pub(crate) fn question(
        selector: String,
        started_at: String,
        question: Question,
        record: PathBuf,
    ) -> Self {
        let dismissal = Dismissible::read(record, &selector, NeedsYouKind::Question);
        Self {
            selector,
            started_at,
            payload: Payload::Question(question, dismissal),
        }
    }

    /// The row of a steward that has missed its ticks.
    pub(crate) fn missed_ticks(selector: String, started_at: String, missed: MissedTicks) -> Self {
        Self {
            selector,
            started_at,
            payload: Payload::MissedTicks(missed),
        }
    }

    /// What `show` and `dismiss` take for this row.
    pub(crate) fn selector(&self) -> &str {
        &self.selector
    }

    pub(in crate::logs) fn started_at(&self) -> &str {
        &self.started_at
    }

    pub(in crate::logs) fn payload(&self) -> &Payload {
        &self.payload
    }

    /// Where this row's Dismissal is kept, for the rows that take one.
    pub(in crate::logs) fn dismissible(&self) -> Option<&Dismissible> {
        match &self.payload {
            Payload::Reservation(_, dismissal) | Payload::Question(_, dismissal) => Some(dismissal),
            Payload::MissedTicks(_) => None,
        }
    }

    pub(in crate::logs) fn dismissal(&self) -> Option<&DismissalView> {
        self.dismissible()?.view.as_ref()
    }

    /// The Needs you kind this row waits as, while it waits.
    fn waiting_kind(&self) -> NeedsYouKind {
        match self.payload {
            Payload::Reservation(..) => NeedsYouKind::Reservation,
            Payload::Question(..) => NeedsYouKind::Question,
            Payload::MissedTicks(_) => NeedsYouKind::Missed,
        }
    }

    /// Needs you until dismissed, then Resolved.
    pub(in crate::logs) fn group(&self) -> Group {
        if self.dismissal().is_some() {
            Group::Resolved
        } else {
            Group::NeedsYou
        }
    }

    pub(in crate::logs) fn needs_you_kind(&self) -> Option<NeedsYouKind> {
        (self.group() == Group::NeedsYou).then(|| self.waiting_kind())
    }

    /// The Dismissal kind a waiting row is dismissed as.
    pub(in crate::logs) fn dismissal_kind(&self) -> &'static str {
        self.waiting_kind().title()
    }

    /// What the Activity log calls this row when it is dismissed or the
    /// Dismissal is taken back.
    pub(in crate::logs) fn dismissal_subject(&self) -> String {
        match &self.payload {
            Payload::Reservation(reservation, _) => {
                format!("Reservation {}", reservation.observation.reference)
            }
            Payload::Question(question, _) => format!("Steward question {}", question.id),
            Payload::MissedTicks(_) => "Steward tick".into(),
        }
    }

    pub(in crate::logs) fn kind(&self) -> &'static str {
        match self.payload {
            Payload::Reservation(..) => "Reservation",
            Payload::Question(..) => "Steward question",
            Payload::MissedTicks(_) => "Steward tick",
        }
    }

    pub(in crate::logs) fn state(&self) -> &'static str {
        match self.payload {
            Payload::Reservation(..) => "held",
            Payload::Question(..) => "open",
            Payload::MissedTicks(_) => "missed",
        }
    }

    fn source(&self) -> &'static str {
        match self.payload {
            Payload::Reservation(..) => "reservation",
            Payload::Question(..) => "steward_question",
            Payload::MissedTicks(_) => "steward",
        }
    }

    /// `owner/repo`, or none for a row that belongs to the machine.
    pub(in crate::logs) fn repository(&self) -> Option<&str> {
        match &self.payload {
            Payload::Reservation(reservation, _) => Some(&reservation.repository),
            Payload::Question(..) | Payload::MissedTicks(_) => None,
        }
    }

    /// The row as `status --json` lists it, in the version 2 shape for its
    /// source. The file a Dismissal is kept beside stays out.
    pub(in crate::logs) fn to_value(&self) -> Value {
        let mut fields = Map::new();
        let mut put = |value: Value| {
            let Value::Object(more) = value else {
                unreachable!("a row's fields are an object");
            };
            fields.extend(more);
        };
        put(json!({
            "source": self.source(), "kind": self.kind(), "name": self.kind(),
            "repository": self.repository(), "selector": self.selector,
            "state": self.state(), "started_at": self.started_at,
            "ended_at": null, "outcome": null,
            "group": self.group(), "needs_you_kind": self.needs_you_kind(),
            "landing": false, "stopping": false, "count": 1,
        }));
        put(match &self.payload {
            Payload::Reservation(reservation, dismissal) => json!({
                "reservation": reservation.observation,
                "release_command": reservation.release_command,
                "blocking": reservation.blocking,
                "owner_description": reservation.owner_description,
                "dismissal": dismissal.view,
            }),
            Payload::Question(question, dismissal) => json!({
                "question": {"id": question.id, "text": question.text, "command": question.command},
                "answer_in": question.answer_in,
                "dismissal": dismissal.view,
            }),
            Payload::MissedTicks(missed) => json!({
                "issue": null,
                "schedule": missed.schedule,
                "last_tick": missed.last_tick,
            }),
        });
        Value::Object(fields)
    }
}

#[cfg(test)]
mod timed_tests;

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn observation() -> crate::reservation::Observation {
        serde_json::from_value(json!({
            "reference": "refs/thirdshift/reservations/7",
            "sha": "0123456789abcdef0123456789abcdef01234567",
            "owner": {"host": "west", "launch": "/srv/widgets", "process": 42,
                      "started": "2026-12-01T08:00:00Z"}
        }))
        .unwrap()
    }

    fn reservation(record: PathBuf) -> Row {
        Row::reservation(
            "reservation:abc".into(),
            "2026-12-01T08:00:00+00:00".into(),
            Reservation {
                repository: "acme/widgets".into(),
                observation: observation(),
                release_command: "git push origin :refs/thirdshift/reservations/7".into(),
                blocking: "Blocks issue 7".into(),
                owner_description: "Host: west".into(),
            },
            record,
        )
    }

    fn question(record: PathBuf) -> Row {
        Row::question(
            "steward-question:pause-crons".into(),
            "2026-12-15T10:00:00+00:00".into(),
            Question {
                id: "pause-crons".into(),
                text: "Pause them?".into(),
                command: None,
                answer_in: Some("/home/day/open.md".into()),
            },
            record,
        )
    }

    fn dismiss(record: &Path, selector: &str, kind: &str) {
        std::fs::write(
            record.with_extension("dismiss.json"),
            json!({"rows": [{"selector": selector, "kind": kind, "kinds": [kind],
                             "who": "day", "at": "2026-12-16T09:00:00+00:00"}]})
            .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn a_waiting_reservation_keeps_its_version_two_shape() {
        let folder = tempfile::tempdir().unwrap();
        let row = reservation(folder.path().join("reservation-abc.json"));
        assert_eq!(
            row.to_value(),
            json!({
                "source": "reservation", "kind": "Reservation", "name": "Reservation",
                "repository": "acme/widgets", "selector": "reservation:abc",
                "state": "held", "started_at": "2026-12-01T08:00:00+00:00",
                "ended_at": null, "outcome": null,
                "group": "needs you", "needs_you_kind": "reservation",
                "landing": false, "stopping": false, "count": 1,
                "reservation": observation(),
                "release_command": "git push origin :refs/thirdshift/reservations/7",
                "blocking": "Blocks issue 7", "owner_description": "Host: west",
                "dismissal": null,
            })
        );
        assert_eq!(row.dismissal_kind(), "Reservation");
    }

    #[test]
    fn a_dismissed_question_is_resolved_with_its_dismissal() {
        let folder = tempfile::tempdir().unwrap();
        let record = folder.path().join("digest.json");
        dismiss(&record, "steward-question:pause-crons", "Question");
        let row = question(record.clone());
        assert!(row.group() == Group::Resolved);
        assert_eq!(row.dismissible().unwrap().record, record);
        let value = row.to_value();
        assert_eq!(
            value,
            json!({
                "source": "steward_question", "kind": "Steward question",
                "name": "Steward question", "repository": null,
                "selector": "steward-question:pause-crons",
                "state": "open", "started_at": "2026-12-15T10:00:00+00:00",
                "ended_at": null, "outcome": null,
                "group": "resolved", "needs_you_kind": null,
                "landing": false, "stopping": false, "count": 1,
                "question": {"id": "pause-crons", "text": "Pause them?", "command": null},
                "answer_in": "/home/day/open.md",
                "dismissal": {"who": "day", "dismissed_at": "2026-12-16T09:00:00+00:00",
                              "source": "CLI", "kind": "Question", "kinds": ["Question"]},
            })
        );
        assert!(value.get("issue").is_none());
    }

    #[test]
    fn a_dismissal_of_another_kind_leaves_the_row_waiting() {
        let folder = tempfile::tempdir().unwrap();
        let record = folder.path().join("reservation-abc.json");
        dismiss(&record, "reservation:abc", "Question");
        let row = reservation(record);
        assert!(row.group() == Group::NeedsYou);
        assert!(row.dismissal().is_none());
    }

    #[test]
    fn missed_ticks_have_a_null_issue_and_no_dismissal() {
        let row = Row::missed_ticks(
            "steward:missed-ticks".into(),
            "2026-12-15T10:00:04+00:00".into(),
            MissedTicks {
                schedule: "0 * * * *".into(),
                last_tick: None,
            },
        );
        assert!(row.dismissible().is_none());
        let value = row.to_value();
        assert_eq!(
            value,
            json!({
                "source": "steward", "kind": "Steward tick", "name": "Steward tick",
                "repository": null, "issue": null, "selector": "steward:missed-ticks",
                "state": "missed", "started_at": "2026-12-15T10:00:04+00:00",
                "ended_at": null, "outcome": null,
                "group": "needs you", "needs_you_kind": "missed",
                "landing": false, "stopping": false, "count": 1,
                "schedule": "0 * * * *", "last_tick": null,
            })
        );
        assert!(value.get("dismissal").is_none());
    }
}
