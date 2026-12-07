use super::*;

use std::{cell::RefCell, collections::VecDeque, path::PathBuf};

use crate::github::{Check, Conclusion, PrSnapshot, PullRequest};
use crate::issue::IssueUrl;
use crate::labels::Labels;

#[derive(Clone)]
struct Head {
    commit: &'static str,
    base_commit: &'static str,
    conclusion: Conclusion,
}

struct Pull {
    number: u64,
    observations: VecDeque<Head>,
}

impl Pull {
    fn new(number: u64, observations: impl IntoIterator<Item = Head>) -> Self {
        Self {
            number,
            observations: observations.into_iter().collect(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ReservationEvent {
    Taken(u64),
    Released(u64),
}

#[derive(Default)]
struct Reservations {
    held: Option<u64>,
    events: Vec<ReservationEvent>,
}

struct Guard<'a> {
    reservations: &'a RefCell<Reservations>,
    number: u64,
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        let mut reservations = self.reservations.borrow_mut();
        reservations.held = None;
        reservations
            .events
            .push(ReservationEvent::Released(self.number));
    }
}

#[derive(Default)]
struct Script {
    pulls: RefCell<Vec<Pull>>,
    current: RefCell<Option<(u64, Head)>>,
    checked: RefCell<Vec<&'static str>>,
    distances: Vec<(&'static str, &'static str, u64)>,
    holds: RefCell<VecDeque<Option<u64>>>,
    reservations: RefCell<Reservations>,
}

fn url(number: u64) -> String {
    format!("https://github.com/acme/widgets/pull/{number}")
}

fn rest(number: u64, body: &str, head: &Head, reserved: bool) -> RestPullRequest {
    let labels = if reserved {
        serde_json::json!([{"name": "in-progress"}])
    } else {
        serde_json::json!([])
    };
    RestPullRequest::from_json(serde_json::json!({
        "html_url": url(number), "state": "open", "body": body,
        "user": {"login": "maintainer"},
        "head": {"ref": format!("issue-{number}"), "sha": head.commit},
        "base": {"ref": "stable", "sha": head.base_commit},
        "labels": labels,
    }))
}

impl<'a> Adapter for &'a Script {
    type Reservation = Guard<'a>;

    fn trusted_login(&self, _: &Repo, login: &str) -> Result<bool> {
        Ok(login == "maintainer")
    }

    fn open_pull_requests(&self, _: &Repo) -> Result<Vec<RestPullRequest>> {
        Ok(self
            .pulls
            .borrow()
            .iter()
            .map(|pr| {
                rest(
                    pr.number,
                    &format!("listed body for #{}", pr.number),
                    &pr.observations[0],
                    false,
                )
            })
            .collect())
    }

    fn rest_pull_request(&self, pr: &PullRequestUrl) -> Result<RestPullRequest> {
        let number = pr.issue.number;
        let head = self
            .pulls
            .borrow_mut()
            .iter_mut()
            .find(|pull| pull.number == number)
            .unwrap()
            .observations
            .pop_front()
            .unwrap_or_else(|| panic!("no scripted observation for PR #{number}"));
        let reserved = self.reservations.borrow().held == Some(number);
        let response = rest(number, "body edited since listing", &head, reserved);
        self.current.replace(Some((number, head)));
        Ok(response)
    }

    fn ensure_reviewable(&self, _: &PullRequestUrl, _: &RestPullRequest) -> Result<()> {
        Ok(())
    }

    fn snapshot(&self, pr: &PullRequestUrl, label: Option<&str>) -> Result<Option<PrSnapshot>> {
        assert_eq!(label, None);
        let current = self.current.borrow();
        let (number, head) = current.as_ref().unwrap();
        assert_eq!(*number, pr.issue.number);
        Ok(Some(PrSnapshot {
            pr: PullRequest {
                number: *number,
                url: pr.url.clone(),
                state: PrState::Open,
                head: format!("issue-{number}"),
                base: "stable".into(),
                is_draft: false,
                body: Some("body edited again".into()),
            },
            mergeable: Mergeable::Yes,
            head_commit: head.commit.into(),
            from_fork: false,
            has_required_label: true,
        }))
    }

    fn checks_on(&self, pr: &PullRequestUrl, commit: &str) -> Result<Vec<Check>> {
        let current = self.current.borrow();
        let (number, head) = current.as_ref().unwrap();
        assert_eq!(*number, pr.issue.number);
        assert_eq!(commit, head.commit);
        self.checked.borrow_mut().push(head.commit);
        Ok(vec![Check {
            name: "test".into(),
            conclusion: head.conclusion.clone(),
            url: None,
            job: None,
            workflow_run: None,
        }])
    }

    fn commits_behind(&self, _: &PullRequestUrl, head: &str, base: &str) -> Result<u64> {
        let distance = self
            .distances
            .iter()
            .find(|(h, b, _)| *h == head && *b == base)
            .unwrap_or_else(|| panic!("no distance scripted for {head} against {base}"));
        Ok(distance.2)
    }

    fn closing_issues(&self, _: &PullRequestUrl) -> Result<Vec<IssueUrl>> {
        Ok(Vec::new())
    }

    fn issue_labels(&self, issue: &IssueUrl) -> Result<Labels> {
        panic!("no linked issue scripted for {}", issue.url);
    }

    fn self_merge_check_holds(&self, _: &Path, _: &Repo) -> Result<impl Fn(&str) -> bool> {
        let held = self
            .holds
            .borrow_mut()
            .pop_front()
            .expect("no scripted hold history")
            .map(url);
        Ok(move |pr: &str| held.as_deref() == Some(pr))
    }

    fn occupying_checkout(&self, _: &str) -> Result<Option<PathBuf>> {
        Ok(None)
    }

    fn reserve(&self, pr: &PullRequestUrl) -> Result<Option<Self::Reservation>> {
        let number = pr.issue.number;
        let mut reservations = self.reservations.borrow_mut();
        assert_eq!(reservations.held, None);
        reservations.held = Some(number);
        reservations.events.push(ReservationEvent::Taken(number));
        Ok(Some(Guard {
            reservations: &self.reservations,
            number,
        }))
    }
}

fn select<'a>(script: &'a Script, hold_logs: Option<&Path>) -> (ListedPullRequest, Guard<'a>) {
    Pass {
        adapter: &script,
        repo: &Repo {
            owner: "acme".into(),
            name: "widgets".into(),
        },
        base: "stable",
        author: Some("maintainer"),
        behind: NonZeroU64::new(5),
        sign_off_hold: None,
        hold_logs,
    }
    .take(&mut Vec::new())
    .unwrap()
    .expect("a pull request should be selected")
}

fn head(commit: &'static str, base_commit: &'static str, conclusion: Conclusion) -> Head {
    Head {
        commit,
        base_commit,
        conclusion,
    }
}

#[test]
fn a_recovered_repair_competes_with_fresh_tips_in_the_behind_tier() {
    use Conclusion::{Failure, Success};
    use ReservationEvent::{Released, Taken};

    let competing = head("competing", "old-base", Success);
    let script = Script {
        pulls: RefCell::new(vec![
            Pull::new(12, [competing.clone(), competing]),
            Pull::new(
                8,
                [
                    head("red", "old-base", Failure),
                    head("recovered", "advanced-base", Success),
                    head("adopted", "latest-base", Success),
                ],
            ),
            Pull::new(4, [head("nearer", "old-base", Success)]),
        ]),
        distances: vec![
            ("red", "old-base", 1),
            ("nearer", "old-base", 5),
            ("competing", "old-base", 9),
            ("recovered", "advanced-base", 9),
            ("adopted", "latest-base", 7),
        ],
        ..Script::default()
    };

    let (selected, guard) = select(&script, None);
    assert_eq!(selected.pr.issue.number, 8);
    assert_eq!(selected.body, "listed body for #8");
    assert_eq!(
        *script.checked.borrow(),
        ["nearer", "red", "recovered", "competing", "adopted"]
    );
    assert_eq!(
        script.reservations.borrow().events,
        [Taken(8), Released(8), Taken(8)]
    );
    assert_eq!(script.reservations.borrow().held, Some(8));

    drop(guard);
    assert_eq!(script.reservations.borrow().held, None);
    assert_eq!(
        script.reservations.borrow().events.last(),
        Some(&Released(8))
    );
}

#[test]
fn a_hold_recorded_under_reservation_releases_the_pr_and_selection_continues() {
    use Conclusion::Success;
    use ReservationEvent::{Released, Taken};

    let script = Script {
        pulls: RefCell::new(vec![
            Pull::new(
                9,
                [
                    head("available", "base", Success),
                    head("adopted", "base", Success),
                ],
            ),
            Pull::new(
                3,
                [
                    head("furthest", "base", Success),
                    head("held", "base", Success),
                ],
            ),
        ]),
        distances: vec![
            ("available", "base", 6),
            ("adopted", "base", 6),
            ("furthest", "base", 12),
            ("held", "base", 12),
        ],
        holds: RefCell::new(VecDeque::from([None, Some(3), Some(3)])),
        ..Script::default()
    };

    let (selected, guard) = select(&script, Some(Path::new("logs")));
    assert_eq!(selected.pr.issue.number, 9);
    assert_eq!(selected.body, "listed body for #9");
    assert_eq!(
        script.reservations.borrow().events,
        [Taken(3), Released(3), Taken(9)]
    );
    assert_eq!(script.reservations.borrow().held, Some(9));

    drop(guard);
    assert_eq!(script.reservations.borrow().held, None);
}
