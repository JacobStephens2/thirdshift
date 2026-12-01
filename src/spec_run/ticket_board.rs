//! The Ticket board: a Spec run's Tickets as last read, where each one it
//! started stands, how many may run at once and whether starting has
//! stopped. It says which Ticket to start next, and each Ticket's line and
//! the Tickets checklist; the Spec run's loop starts and waits for the
//! Tickets' Runs, reads the graph, and tells it what happened.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::num::NonZeroUsize;

use super::unstartable;
use crate::child_run::Ended;
use crate::github::Ticket;
use crate::issue::{IssueIdentity, IssueUrl};
use crate::logs::{TicketRecord, TicketState};

/// Where a Ticket this Spec run started stands.
enum Standing {
    /// Its Run has started and not yet ended.
    Running,
    /// Its Run has ended, as it told: it landed if it reached its goal.
    Ended(Ended),
}

/// A Spec run's Tickets, as last read, and where each one it started stands.
pub(crate) struct TicketBoard {
    spec: IssueUrl,
    tickets: Vec<Ticket>,
    standings: BTreeMap<IssueIdentity, Standing>,
    parallel: NonZeroUsize,
    stopped: bool,
}

impl TicketBoard {
    /// A board of `tickets`, none started, running up to `parallel` at once.
    pub(super) fn new(spec: &IssueUrl, tickets: Vec<Ticket>, parallel: NonZeroUsize) -> Self {
        Self {
            spec: spec.clone(),
            tickets,
            standings: BTreeMap::new(),
            parallel,
            stopped: false,
        }
    }

    /// The Ticket to start next, if any: none once starting has stopped or
    /// `parallel` are running, else the lowest-numbered startable Ticket, as
    /// [`unstartable`] says, with no blocker running, that was not started in
    /// this Spec run. A blocker's Run closes its issue before it ends, so a
    /// closed blocker may still be running.
    pub(super) fn next_to_start(&self) -> Option<IssueUrl> {
        if self.stopped || self.running() >= self.parallel.get() {
            return None;
        }
        self.tickets
            .iter()
            .filter(|ticket| {
                unstartable(&self.spec, ticket).is_none()
                    && !ticket
                        .blockers
                        .iter()
                        .any(|blocker| self.is_running(blocker))
                    && !self.standings.contains_key(&ticket.issue.identity())
            })
            .min_by_key(|ticket| ticket.issue.number)
            .map(|ticket| ticket.issue.clone())
    }

    /// Ticket `issue`'s Run has started.
    pub(super) fn started(&mut self, issue: &IssueUrl) {
        self.standings.insert(issue.identity(), Standing::Running);
    }

    /// Ticket `issue`'s Run has ended, as `ended` tells.
    pub(super) fn ended(&mut self, issue: &IssueUrl, ended: Ended) {
        self.standings
            .insert(issue.identity(), Standing::Ended(ended));
    }

    /// Start no more Tickets: those running are still waited for.
    pub(super) fn stop(&mut self) {
        self.stopped = true;
    }

    /// Replace the Tickets with `tickets`, a fresh read of the graph, keeping
    /// where each started one stands.
    pub(super) fn reread(&mut self, tickets: Vec<Ticket>) {
        self.tickets = tickets;
    }

    /// Whether any Ticket's Run is running.
    pub(super) fn any_running(&self) -> bool {
        self.running() > 0
    }

    pub(super) fn progress(&self) -> crate::recovery::TicketProgress {
        crate::recovery::TicketProgress {
            landed: self.tickets.iter().filter(|ticket| !ticket.is_open).count(),
            total: self.tickets.len(),
        }
    }

    /// Durable Ticket accounting; a child Run owns its stage and liveness.
    pub(super) fn records(&self) -> Vec<TicketRecord> {
        self.by_number()
            .into_iter()
            .map(|ticket| {
                let state = match self.standings.get(&ticket.issue.identity()) {
                    Some(Standing::Running) => TicketState::Running,
                    _ if !ticket.is_open => TicketState::Merged,
                    Some(Standing::Ended(
                        Ended::NotReproduced { .. } | Ended::ArchitectureReview { .. },
                    )) => TicketState::NotStarted,
                    Some(Standing::Ended(Ended::SignOffHeld { .. })) => TicketState::Waiting,
                    Some(Standing::Ended(_)) => TicketState::Failed,
                    _ if !ticket.open_blockers.is_empty() => TicketState::Waiting,
                    _ => TicketState::NotStarted,
                };
                TicketRecord {
                    issue: crate::logs::Issue {
                        title: ticket.title.clone(),
                        ..(&ticket.issue).into()
                    },
                    state,
                    blockers: ticket
                        .open_blockers
                        .iter()
                        .map(|blocker| crate::logs::Issue {
                            title: blocker.title.clone(),
                            ..(&blocker.issue).into()
                        })
                        .collect(),
                }
            })
            .collect()
    }

    pub(super) fn local_work(&self) -> Vec<String> {
        self.standings
            .values()
            .flat_map(|standing| match standing {
                Standing::Ended(
                    Ended::Failed { local_work, .. }
                    | Ended::Paused { local_work, .. }
                    | Ended::Interrupted { local_work },
                ) => local_work.as_slice(),
                Standing::Running | Standing::Ended(_) => &[],
            })
            .cloned()
            .collect()
    }

    /// The Session trace of the one Ticket not done whose Run failed, if just
    /// one did and it named its log: the session the Spec run's failure came
    /// from. With several, no single session caused it.
    pub(super) fn failed_log(&self) -> Option<String> {
        let mut failed = self
            .tickets
            .iter()
            .filter(|ticket| ticket.is_open)
            .filter_map(
                |ticket| match self.standings.get(&ticket.issue.identity()) {
                    Some(Standing::Ended(Ended::Failed { log, .. })) => Some(log),
                    _ => None,
                },
            );
        match (failed.next(), failed.next()) {
            (Some(log), None) => log.clone(),
            _ => None,
        }
    }

    /// Whether the Spec run is only waiting: no Ticket's Run failed, was
    /// interrupted or is still running, and every open Ticket waits on a
    /// person or on other work, as [`TicketBoard::waits`] says.
    pub(super) fn only_waiting(&self) -> bool {
        let failed_or_running = self.standings.values().any(|standing| {
            matches!(
                standing,
                Standing::Running
                    | Standing::Ended(Ended::Failed { .. } | Ended::Interrupted { .. })
            )
        });
        !failed_or_running
            && self
                .tickets
                .iter()
                .filter(|ticket| ticket.is_open)
                .all(|ticket| self.waits(ticket))
    }

    /// The first Ticket whose Run ended as a Paused Command, if one did.
    pub(super) fn paused(&self) -> Option<u64> {
        self.by_number().into_iter().find_map(|ticket| {
            matches!(
                self.standings.get(&ticket.issue.identity()),
                Some(Standing::Ended(Ended::Paused { .. }))
            )
            .then_some(ticket.issue.number)
        })
    }

    /// Whether the Spec run only paused: a Ticket's Run paused, and no
    /// other failed, was interrupted or is still running, so a later Spec
    /// run continues it once Plan usage allows.
    pub(super) fn only_paused(&self) -> bool {
        self.paused().is_some()
            && !self.standings.values().any(|standing| {
                matches!(
                    standing,
                    Standing::Running
                        | Standing::Ended(Ended::Failed { .. } | Ended::Interrupted { .. })
                )
            })
    }

    /// The open Tickets in the Spec's repository, the ones a later Spec run
    /// may start.
    pub(super) fn open_here(&self) -> impl Iterator<Item = &IssueUrl> {
        self.tickets
            .iter()
            .filter(|ticket| ticket.is_open && self.spec.in_same_repo(&ticket.issue))
            .map(|ticket| &ticket.issue)
    }

    /// Whether open `ticket` waits on a person or on other work: it is an
    /// Unready Ticket or outside the Spec's repository, or it is blocked only
    /// by issues outside the Spec and by Tickets that wait themselves. One in
    /// a blocking cycle doesn't, since nothing will unblock it until someone
    /// reshapes the Tickets, which also ends the walk through its blockers.
    /// One whose bug was not reproduced waits once it is labelled
    /// `needs-info`; one otherwise ended in this Spec run, landed but still
    /// open included, doesn't.
    fn waits(&self, ticket: &Ticket) -> bool {
        if cycle_through(&ticket.issue, &self.tickets).is_some() {
            return false;
        }
        match self.standings.get(&ticket.issue.identity()) {
            None | Some(Standing::Ended(Ended::NotReproduced { .. })) => {}
            Some(Standing::Ended(Ended::SignOffHeld { .. })) => return true,
            Some(_) => return false,
        }
        if !self.spec.in_same_repo(&ticket.issue)
            || ticket.labels.unready().is_some()
            || ticket.has_sub_issues
        {
            return true;
        }
        !ticket.open_blockers.is_empty()
            && ticket.open_blockers.iter().all(|blocker| {
                self.tickets
                    .iter()
                    .find(|ticket| ticket.issue.identity() == blocker.issue.identity())
                    .is_none_or(|blocker| blocker.is_open && self.waits(blocker))
            })
    }

    /// The open Tickets' names and reasons they are not done, in the order
    /// they were read, without the unready prefix or Session trace paths.
    pub(super) fn not_done(&self) -> Vec<String> {
        self.tickets
            .iter()
            .filter(|ticket| ticket.is_open)
            .map(|ticket| {
                let standing = self.standing(ticket);
                let reason = standing.strip_prefix("unready: ").unwrap_or(&standing);
                format!("{} ({reason})", self.name(&ticket.issue))
            })
            .collect()
    }

    /// [`Self::not_done`] for GitHub: a failed Ticket's cause is left out, as
    /// its child Run relayed it and the Ticket's session's agent can write it.
    pub(super) fn not_done_in_public(&self) -> Vec<String> {
        self.tickets
            .iter()
            .filter(|ticket| ticket.is_open)
            .map(
                |ticket| match self.standings.get(&ticket.issue.identity()) {
                    Some(Standing::Ended(Ended::Failed { .. })) => {
                        format!("{} (failed)", self.name(&ticket.issue))
                    }
                    _ => {
                        let standing = self.standing(ticket);
                        let reason = standing.strip_prefix("unready: ").unwrap_or(&standing);
                        format!("{} ({reason})", self.name(&ticket.issue))
                    }
                },
            )
            .collect()
    }

    /// A line on each Ticket that landed in this Spec run, with its PR, and
    /// on each Ticket not done, with why, lowest number first.
    pub(super) fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for ticket in self.by_number() {
            let identity = ticket.issue.identity();
            let reference = self.name(&ticket.issue);
            if !ticket.is_open && !self.standings.contains_key(&identity) {
                continue;
            }
            let standing = self.standing(ticket);
            lines.push(match self.standings.get(&identity) {
                Some(Standing::Ended(Ended::Failed { log: Some(log), .. })) if ticket.is_open => {
                    format!("{reference} {standing} (session trace: {log})")
                }
                _ => format!("{reference} {standing}"),
            });
        }
        lines
    }

    /// The Tickets checklist: a line on each Ticket, lowest number first,
    /// ticked if it is done, with where it stands.
    pub(super) fn checklist(&self) -> String {
        let mut list = "## Tickets\n\n".to_string();
        for ticket in self.by_number() {
            let tick = if ticket.is_open { ' ' } else { 'x' };
            list += &format!(
                "- [{tick}] {} {}\n",
                self.name(&ticket.issue),
                self.standing(ticket)
            );
        }
        list
    }

    /// Local issues use GitHub's short reference; foreign ones need their URL.
    fn name(&self, issue: &IssueUrl) -> String {
        if self.spec.in_same_repo(issue) {
            format!("#{}", issue.number)
        } else {
            issue.url.clone()
        }
    }

    /// How many Tickets' Runs are running.
    fn running(&self) -> usize {
        self.standings
            .values()
            .filter(|standing| matches!(standing, Standing::Running))
            .count()
    }

    /// Whether Ticket `issue`'s Run is running.
    fn is_running(&self, issue: &IssueUrl) -> bool {
        matches!(
            self.standings.get(&issue.identity()),
            Some(Standing::Running)
        )
    }

    /// The Tickets, lowest number first.
    fn by_number(&self) -> Vec<&Ticket> {
        let mut sorted: Vec<&Ticket> = self.tickets.iter().collect();
        sorted.sort_by_key(|ticket| ticket.issue.number);
        sorted
    }

    /// Where `ticket` stands in this Spec run, as in "#21 <standing>": done,
    /// with its PR if it landed in this Spec run, or why it is not done.
    fn standing(&self, ticket: &Ticket) -> String {
        let identity = ticket.issue.identity();
        let landed = match self.standings.get(&identity) {
            Some(Standing::Ended(Ended::Reached { pr_url, base_fix })) => {
                let mut landed = "landed".to_string();
                if let Some(pr_url) = pr_url {
                    landed += &format!(" with {pr_url}");
                }
                if let Some(base_fix) = base_fix {
                    landed += &format!(", after Base fix {base_fix}");
                }
                Some(landed)
            }
            _ => None,
        };
        if !ticket.is_open {
            return landed.unwrap_or_else(|| "done".to_string());
        }
        match self.standings.get(&identity) {
            Some(Standing::Ended(Ended::NotReproduced { comment_url })) => {
                return format!("bug not reproduced: {comment_url}");
            }
            Some(Standing::Ended(Ended::ArchitectureReview { reason })) => {
                return format!("Architecture review ended: {reason}");
            }
            Some(Standing::Ended(Ended::SignOffHeld { pr_url, hold })) => {
                return format!("waiting for {hold} on {pr_url}");
            }
            Some(Standing::Running) => return "running".to_string(),
            Some(Standing::Ended(Ended::Interrupted { .. })) => return "interrupted".to_string(),
            Some(Standing::Ended(Ended::Paused { .. })) => {
                return format!("paused: {}", crate::session::limits::NO_ROUTE);
            }
            Some(Standing::Ended(Ended::Failed { cause, .. })) => {
                return format!("failed: {cause}");
            }
            _ => {}
        }
        let unready = if !self.spec.in_same_repo(&ticket.issue) {
            Some("unready: outside the Spec's repository".to_string())
        } else if landed.is_some() {
            None
        } else if let Some(label) = ticket.labels.unready() {
            Some(format!("unready: labelled {label}"))
        } else if ticket.has_sub_issues {
            Some("unready: has sub-issues".to_string())
        } else {
            None
        };
        if let Some(unready) = unready {
            return match self.blocked_by(ticket) {
                Some(blockers) => format!("{unready}; {blockers}"),
                None => unready,
            };
        }
        if let Some(landed) = landed {
            format!("{landed}, but is still open")
        } else if let Some(cycle) = cycle_through(&ticket.issue, &self.tickets) {
            let cycle: Vec<String> = cycle.iter().map(|issue| self.name(issue)).collect();
            format!("in a cycle: {}", cycle.join(" blocked by "))
        } else {
            // Ready, but not started yet, or the Spec run ended before it could.
            self.blocked_by(ticket)
                .unwrap_or_else(|| "not started".to_string())
        }
    }

    fn blocked_by(&self, ticket: &Ticket) -> Option<String> {
        if ticket.open_blockers.is_empty() {
            None
        } else {
            let blockers: Vec<String> = ticket
                .open_blockers
                .iter()
                .map(|blocker| {
                    let mut details = Vec::new();
                    if !self
                        .tickets
                        .iter()
                        .any(|ticket| ticket.issue.identity() == blocker.issue.identity())
                    {
                        details.push("outside the Spec");
                    }
                    if blocker.labels.has(crate::labels::READY_FOR_AGENT) {
                        details.push("ready-for-agent");
                    }
                    let name = self.name(&blocker.issue);
                    if details.is_empty() {
                        name
                    } else {
                        format!("{name} ({})", details.join("; "))
                    }
                })
                .collect();
            Some(format!("blocked by {}", blockers.join(", ")))
        }
    }
}

/// The shortest cycle of "blocked by" links among `tickets` from Ticket
/// `start` back to itself, `start` first and last, if there is one.
fn cycle_through<'a>(start: &'a IssueUrl, tickets: &'a [Ticket]) -> Option<Vec<&'a IssueUrl>> {
    let blockers = |issue: &IssueUrl| {
        tickets
            .iter()
            .find(|ticket| ticket.issue.identity() == issue.identity())
            .into_iter()
            .flat_map(|ticket| ticket.open_blockers.iter().map(|blocker| &blocker.issue))
    };
    let mut reached_from = HashMap::new();
    let mut queue = VecDeque::from([start]);
    while let Some(issue) = queue.pop_front() {
        for blocker in blockers(issue) {
            if blocker.identity() == start.identity() {
                let mut cycle = vec![start];
                let mut at = issue;
                while at.identity() != start.identity() {
                    cycle.push(at);
                    at = reached_from[&at.identity()];
                }
                cycle.push(start);
                cycle.reverse();
                return Some(cycle);
            }
            if let Entry::Vacant(entry) = reached_from.entry(blocker.identity()) {
                entry.insert(issue);
                queue.push_back(blocker);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::labels::{Label, Labels, READY_FOR_AGENT, UNREADY};

    fn issue(number: u64) -> IssueUrl {
        IssueUrl::parse(&format!("https://github.com/acme/widgets/issues/{number}")).unwrap()
    }

    fn ticket(number: u64, is_open: bool, blockers: &[u64], open_blockers: &[u64]) -> Ticket {
        Ticket {
            issue: issue(number),
            title: None,
            is_open,
            labels: Labels::default(),
            has_sub_issues: false,
            blockers: blockers.iter().copied().map(issue).collect(),
            open_blockers: open_blockers
                .iter()
                .copied()
                .map(issue)
                .map(Into::into)
                .collect(),
        }
    }

    fn board(tickets: Vec<Ticket>, parallel: usize) -> TicketBoard {
        TicketBoard::new(&issue(20), tickets, NonZeroUsize::new(parallel).unwrap())
    }

    fn reached(pr_url: Option<&str>) -> Ended {
        Ended::Reached {
            pr_url: pr_url.map(str::to_string),
            base_fix: None,
        }
    }

    fn failed(cause: &str, log: Option<&str>) -> Ended {
        Ended::Failed {
            cause: cause.to_string(),
            log: log.map(str::to_string),
            local_work: Vec::new(),
        }
    }

    #[test]
    fn a_foreign_ticket_with_a_local_number_is_never_offered_or_reported_as_running() {
        let mut foreign = ticket(21, true, &[], &[]);
        foreign.issue = IssueUrl::parse("https://github.com/other/widgets/issues/21").unwrap();
        let mut board = board(vec![foreign, ticket(21, true, &[], &[])], 2);
        assert_eq!(board.next_to_start(), Some(issue(21)));
        board.started(&issue(21));
        assert_eq!(board.next_to_start(), None);
        assert_eq!(
            board.checklist(),
            "## Tickets\n\n- [ ] https://github.com/other/widgets/issues/21 unready: outside the Spec's repository\n- [ ] #21 running\n"
        );
    }

    #[test]
    fn a_closed_foreign_blocker_does_not_wait_for_a_same_numbered_local_run() {
        let mut blocked = ticket(22, true, &[], &[]);
        blocked.blockers =
            vec![IssueUrl::parse("https://github.com/other/widgets/issues/21").unwrap()];
        let mut board = board(vec![ticket(21, false, &[], &[]), blocked], 2);
        board.started(&issue(21));
        assert_eq!(board.next_to_start(), Some(issue(22)));
    }

    #[test]
    fn a_foreign_open_blocker_is_reported_without_a_false_local_cycle() {
        let mut blocked = ticket(21, true, &[], &[]);
        let foreign = IssueUrl::parse("https://github.com/other/widgets/issues/21").unwrap();
        blocked.blockers = vec![foreign.clone()];
        blocked.open_blockers = vec![foreign.into()];
        let board = board(vec![blocked], 1);
        assert_eq!(board.next_to_start(), None);
        assert_eq!(
            board.lines(),
            ["#21 blocked by https://github.com/other/widgets/issues/21 (outside the Spec)"]
        );
    }

    #[test]
    fn an_unready_ticket_reports_its_open_blockers_inside_and_outside_the_spec() {
        for label in UNREADY {
            let mut unready = ticket(21, true, &[22, 98, 99], &[22, 99]);
            unready.labels = [label.name()].into_iter().collect();
            let board = board(vec![unready, ticket(22, true, &[], &[])], 1);
            let line =
                format!("#21 unready: labelled {label}; blocked by #22, #99 (outside the Spec)");
            assert_eq!(board.lines()[0], line);
            assert!(board.checklist().contains(&format!("- [ ] {line}\n")));
            assert_eq!(board.next_to_start(), Some(issue(22)));
        }
    }

    #[test]
    fn a_reread_with_different_url_spelling_keeps_the_same_ticket_standing() {
        let mut board = board(vec![ticket(21, true, &[], &[])], 1);
        board.started(&issue(21));
        board.ended(&issue(21), failed("Run failed", None));
        let mut reread = ticket(21, true, &[], &[]);
        reread.issue = IssueUrl::parse("https://github.com/ACME/Widgets/issues/21/").unwrap();
        board.reread(vec![reread]);
        assert_eq!(board.next_to_start(), None);
        assert_eq!(board.lines(), ["#21 failed: Run failed"]);
    }

    #[test]
    fn it_never_offers_more_than_parallel_tickets_at_once() {
        let mut board = board(
            vec![
                ticket(21, true, &[], &[]),
                ticket(22, true, &[], &[]),
                ticket(23, true, &[], &[]),
            ],
            2,
        );

        assert_eq!(board.next_to_start(), Some(issue(21)));
        board.started(&issue(21));
        assert_eq!(board.next_to_start(), Some(issue(22)));
        board.started(&issue(22));
        assert_eq!(board.next_to_start(), None);

        board.ended(&issue(21), failed("claude exited 1", None));
        assert_eq!(board.next_to_start(), Some(issue(23)));
    }

    #[test]
    fn once_stopped_it_offers_none_yet_reports_the_running_ones_until_they_end() {
        let mut board = board(
            vec![ticket(21, true, &[], &[]), ticket(22, true, &[], &[])],
            2,
        );
        board.started(&issue(21));

        board.stop();

        assert_eq!(board.next_to_start(), None);
        assert!(board.any_running());
        board.ended(
            &issue(21),
            Ended::Interrupted {
                local_work: Vec::new(),
            },
        );
        assert!(!board.any_running());
        assert_eq!(board.next_to_start(), None);
    }

    #[test]
    fn a_ticket_that_ended_is_not_offered_again_while_it_is_still_open() {
        let mut board = board(
            vec![ticket(21, true, &[], &[]), ticket(22, true, &[], &[])],
            2,
        );
        board.started(&issue(21));
        board.started(&issue(22));
        board.ended(&issue(21), failed("claude exited 1", None));
        board.ended(&issue(22), reached(None));

        assert_eq!(board.next_to_start(), None);
    }

    #[test]
    fn a_ticket_waits_for_a_blocker_whose_run_closed_its_issue_but_has_not_ended() {
        // #22's Run closed #22 but is still cleaning up; #21 has landed.
        let mut board = board(
            vec![
                ticket(21, false, &[], &[]),
                ticket(22, false, &[], &[]),
                ticket(23, true, &[21, 22], &[]),
            ],
            2,
        );
        board.started(&issue(21));
        board.ended(&issue(21), reached(None));
        board.started(&issue(22));

        assert_eq!(board.next_to_start(), None);
        board.ended(&issue(22), reached(None));
        assert_eq!(board.next_to_start(), Some(issue(23)));
    }

    #[test]
    fn a_fresh_read_replaces_the_tickets_and_keeps_where_each_stands() {
        let mut board = board(
            vec![ticket(21, true, &[], &[]), ticket(22, true, &[21], &[21])],
            1,
        );
        board.started(&issue(21));
        board.ended(&issue(21), reached(Some("https://x/pull/1")));

        board.reread(vec![
            ticket(21, false, &[], &[]),
            ticket(22, true, &[21], &[]),
        ]);

        assert_eq!(
            board.lines(),
            ["#21 landed with https://x/pull/1", "#22 not started"]
        );
        assert_eq!(board.next_to_start(), Some(issue(22)));
    }

    #[test]
    fn the_tickets_not_done_are_the_open_ones() {
        let board = board(
            vec![
                ticket(23, true, &[], &[]),
                ticket(21, false, &[], &[]),
                ticket(22, true, &[], &[]),
            ],
            1,
        );

        assert_eq!(board.not_done(), ["#23 (not started)", "#22 (not started)"]);
    }

    #[test]
    fn each_unready_label_keeps_a_ticket_from_running_and_is_named_in_its_line() {
        for label in UNREADY {
            let mut unready = ticket(21, true, &[], &[]);
            unready.labels = [READY_FOR_AGENT, label]
                .map(Label::name)
                .into_iter()
                .collect();
            let board = board(vec![unready, ticket(22, true, &[], &[])], 1);

            assert_eq!(board.next_to_start(), Some(issue(22)), "{label}");
            assert_eq!(board.lines()[0], format!("#21 unready: labelled {label}"));
        }
    }

    #[test]
    fn a_failed_tickets_line_says_its_cause() {
        let mut board = board(vec![ticket(23, true, &[], &[])], 1);
        board.started(&issue(23));
        board.ended(
            &issue(23),
            failed(
                "git fetch origin issue-21 failed: \
                 error: fetching ref refs/remotes/origin/issue-21 failed",
                None,
            ),
        );

        assert_eq!(
            board.lines(),
            ["#23 failed: git fetch origin issue-21 failed: \
              error: fetching ref refs/remotes/origin/issue-21 failed"]
        );
    }

    #[test]
    fn the_checklist_ticks_done_tickets_and_says_where_each_other_stands() {
        let mut unready = ticket(26, true, &[], &[]);
        unready.labels = ["needs-info"].into_iter().collect();
        let mut board = board(
            vec![
                ticket(23, true, &[], &[]),
                ticket(21, false, &[], &[]),
                ticket(22, false, &[], &[]),
                ticket(24, true, &[23], &[23]),
                ticket(25, true, &[], &[]),
                unready,
                ticket(27, true, &[], &[]),
            ],
            3,
        );
        board.started(&issue(21));
        board.ended(&issue(21), reached(Some("https://x/pull/1")));
        board.started(&issue(23));
        board.ended(
            &issue(23),
            failed("claude exited 1", Some("/logs/23.jsonl")),
        );
        board.started(&issue(25));

        assert_eq!(
            board.checklist(),
            "## Tickets\n\
             \n\
             - [x] #21 landed with https://x/pull/1\n\
             - [x] #22 done\n\
             - [ ] #23 failed: claude exited 1\n\
             - [ ] #24 blocked by #23\n\
             - [ ] #25 running\n\
             - [ ] #26 unready: labelled needs-info\n\
             - [ ] #27 not started\n"
        );
    }
}
