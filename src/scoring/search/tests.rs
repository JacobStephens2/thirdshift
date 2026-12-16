use std::cell::{Cell, RefCell};

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde_json::json;

use super::*;

const ATTRIBUTED: &str = "Built with claude · opus · high <!-- thirdshift:built-with -->";
const UNATTRIBUTED: &str = "<!-- thirdshift:built-with -->";

fn at(time: &str) -> DateTime<Utc> {
    time.parse().unwrap()
}

struct Merged {
    number: u64,
    merged_at: DateTime<Utc>,
    body: &'static str,
}

/// A scripted page reader over merged `acme/widgets` pull requests, paged
/// like GitHub's search with offset cursors and an inclusive merged range. It records each request and
/// can fail one, or add pull requests after one.
struct Scripted {
    merged: RefCell<Vec<Merged>>,
    requests: RefCell<Vec<(String, ReadKind, Option<String>)>>,
    fail_at: Cell<Option<usize>>,
    grow_after: RefCell<Option<(usize, Vec<Merged>)>>,
}

impl Scripted {
    fn new(merged: Vec<Merged>) -> Self {
        Self {
            merged: RefCell::new(merged),
            requests: RefCell::default(),
            fail_at: Cell::new(None),
            grow_after: RefCell::new(None),
        }
    }

    fn requests(&self) -> Vec<(ReadKind, Option<String>)> {
        self.requests
            .borrow()
            .iter()
            .map(|(_, read, after)| (*read, after.clone()))
            .collect()
    }

    fn owners(&self) -> Vec<String> {
        self.requests
            .borrow()
            .iter()
            .map(|(owner, _, _)| owner.clone())
            .collect()
    }
}

impl PageReader for Scripted {
    fn read_page(&self, request: &PageRequest) -> Result<SearchPage> {
        let index = self.requests.borrow().len();
        self.requests.borrow_mut().push((
            request.owner.into(),
            request.read,
            request.after.map(str::to_owned),
        ));
        if self.fail_at.get() == Some(index) {
            bail!("interrupted page read");
        }
        let merged = self.merged.borrow();
        let matching: Vec<_> = merged
            .iter()
            .filter(|pr| {
                request.owner == "acme"
                    && request.start <= pr.merged_at
                    && pr.merged_at <= request.end
            })
            .collect();
        let offset: usize = request.after.map_or(0, |after| after.parse().unwrap());
        let end = (offset + 50).min(matching.len());
        let rows = matching[offset..end]
            .iter()
            .map(|pr| {
                Ok(Row {
                    repository: "acme/widgets".into(),
                    number: pr.number,
                    merged_at: pr.merged_at,
                    attribution: (request.read == ReadKind::Attribution).then(|| Attribution {
                        url: format!("https://github.com/acme/widgets/pull/{}", pr.number),
                        body: pr.body.into(),
                    }),
                })
            })
            .collect();
        let page = SearchPage {
            issue_count: matching.len(),
            has_next_page: end < matching.len(),
            end_cursor: Some(end.to_string()),
            rows,
        };
        drop(merged);
        let mut grow = self.grow_after.borrow_mut();
        if grow.as_ref().is_some_and(|(after, _)| *after == index) {
            self.merged.borrow_mut().extend(grow.take().unwrap().1);
        }
        Ok(page)
    }
}

fn numbers(candidates: &[PullRequest]) -> Vec<u64> {
    candidates.iter().map(|pr| pr.number).collect()
}

fn historical(numbers: impl IntoIterator<Item = u64>, attributed: &[u64]) -> Vec<Merged> {
    numbers
        .into_iter()
        .map(|number| Merged {
            number,
            merged_at: at("2010-01-01T00:00:00Z") + TimeDelta::seconds(number as i64),
            body: if attributed.contains(&number) {
                ATTRIBUTED
            } else {
                UNATTRIBUTED
            },
        })
        .collect()
}

fn seen(numbers: impl IntoIterator<Item = u64>) -> serde_json::Value {
    numbers
        .into_iter()
        .map(|number| {
            json!({
                "key": {"repository": "acme/widgets", "number": number},
                "merged_at": (at("2010-01-01T00:00:00Z") + TimeDelta::seconds(number as i64))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            })
        })
        .collect()
}

fn candidate(number: u64, merged_at: &str) -> serde_json::Value {
    json!({
        "repository": "acme/widgets",
        "number": number,
        "url": format!("https://github.com/acme/widgets/pull/{number}"),
        "merged_at": merged_at,
        "harness": "claude",
        "harness_version": null,
        "model": "opus",
        "effort": "high",
        "for_you": false,
    })
}

fn restore<Searches: serde::de::DeserializeOwned>(searches: serde_json::Value) -> Searches {
    serde_json::from_value(searches).unwrap()
}

#[test]
fn an_older_checkpoint_without_a_saved_count_reconciles_and_finishes_the_historical_search() {
    // A calibration checkpoint saved by an earlier thirdshift version, before
    // result counts were kept:
    // weekly search exhausted, historical search at a saved cursor with no
    // result count, screened page-one identities and an ancestor's overlap.
    let checkpoint = json!({
        "window_start": "2024-12-25T00:00:00Z",
        "window_end": "2025-01-01T00:00:00Z",
        "seed": 42,
        "sample_size": 3,
        "searches": [
            {
                "pending": [],
                "candidates": [candidate(900, "2024-12-30T00:00:00Z")],
            },
            {
                "pending": [{
                    "owner": "acme",
                    "start": "1970-01-01T00:00:00Z",
                    "end": "2025-01-01T00:00:00Z",
                    "after": "50",
                    "screened": seen(1..=50),
                    "overlap": seen([55]),
                }],
                "candidates": [
                    candidate(1, "2010-01-01T00:00:01Z"),
                    candidate(55, "2010-01-01T00:00:55Z"),
                ],
            },
        ],
    });
    let reader = Scripted::new(historical(1..=60, &[1, 55, 58]));
    let mut saved = 0;

    let [weekly, historical] =
        CandidateSearch::run(&reader, restore(checkpoint["searches"].clone()), |_| {
            saved += 1;
            Ok(())
        })
        .unwrap();

    assert_eq!(numbers(&weekly), [900]);
    assert_eq!(numbers(&historical), [1, 55, 58]);
    assert_eq!(
        reader.requests(),
        [
            // The missing count forces reconciliation from the start.
            (ReadKind::Identities, Some("50".into())),
            // Page one holds only screened identities: one identity read.
            (ReadKind::Identities, None),
            // Page two holds new identities: the attribution read follows.
            (ReadKind::Identities, Some("50".into())),
            (ReadKind::Attribution, Some("50".into())),
        ]
    );
    // A restart and two accepted pages.
    assert_eq!(saved, 3);
}

#[test]
fn an_interrupted_identity_to_attribution_read_resumes_with_both_reads_at_the_same_cursor() {
    // A search restored with an ancestor's identities for page one and one
    // already-attributed identity on page two.
    let search = || {
        json!([{
            "pending": [{
                "owner": "acme",
                "start": "1970-01-01T00:00:00Z",
                "end": "2025-01-01T00:00:00Z",
                "after": null,
                "issue_count": null,
                "screened": [],
                "overlap": seen((1..=50).chain([55])),
            }],
            "candidates": [candidate(55, "2010-01-01T00:00:55Z")],
        }])
    };
    let reader = Scripted::new(historical(1..=60, &[55, 58]));
    reader.fail_at.set(Some(2));
    let mut last = serde_json::to_value(restore::<[CandidateSearch; 1]>(search())).unwrap();

    let interrupted = CandidateSearch::run(
        &reader,
        restore::<[CandidateSearch; 1]>(search()),
        |searches| {
            last = serde_json::to_value(searches).unwrap();
            Ok(())
        },
    );

    assert!(interrupted.is_err());
    assert_eq!(
        reader.requests(),
        [
            (ReadKind::Identities, None),
            (ReadKind::Identities, Some("50".into())),
            (ReadKind::Attribution, Some("50".into())),
        ]
    );

    // Durable progress stops at the accepted first page.
    let reader = Scripted::new(historical(1..=60, &[55, 58]));
    let [candidates] = CandidateSearch::run(&reader, restore(last), |_| Ok(())).unwrap();

    assert_eq!(
        reader.requests(),
        [
            (ReadKind::Identities, Some("50".into())),
            (ReadKind::Attribution, Some("50".into())),
        ]
    );
    assert_eq!(numbers(&candidates), [55, 58]);
}

#[test]
fn a_mixed_page_whose_count_changes_before_its_attribution_read_restarts() {
    let search = json!([{
        "pending": [{
            "owner": "acme",
            "start": "1970-01-01T00:00:00Z",
            "end": "2025-01-01T00:00:00Z",
            "after": "50",
            "issue_count": 60,
            "screened": seen(1..=50),
            "overlap": seen([55]),
        }],
        "candidates": [candidate(55, "2010-01-01T00:00:55Z")],
    }]);
    let reader = Scripted::new(historical(1..=60, &[55, 58]));
    // A pull request merges into the range between the two reads of page two.
    *reader.grow_after.borrow_mut() = Some((0, historical([61], &[61])));

    let [candidates] = CandidateSearch::run(&reader, restore(search), |_| Ok(())).unwrap();

    assert_eq!(
        reader.requests(),
        [
            (ReadKind::Identities, Some("50".into())),
            // The attribution read sees 61 results, so nothing on the page is
            // accepted and the search reconciles from the start.
            (ReadKind::Attribution, Some("50".into())),
            (ReadKind::Identities, None),
            (ReadKind::Identities, Some("50".into())),
            (ReadKind::Attribution, Some("50".into())),
        ]
    );
    assert_eq!(numbers(&candidates), [55, 58, 61]);
}

#[test]
fn weekly_search_reads_each_owner_in_order_and_keeps_the_half_open_range() {
    let start = at("2025-01-01T00:00:00Z");
    let end = at("2025-01-08T00:00:00Z");
    // GitHub's merged range includes its end; the search must not.
    let reader = Scripted::new(vec![
        Merged {
            number: 1,
            merged_at: start,
            body: ATTRIBUTED,
        },
        Merged {
            number: 2,
            merged_at: end,
            body: ATTRIBUTED,
        },
    ]);
    let owners = ["acme".to_owned(), "other".to_owned()];

    let [candidates] =
        CandidateSearch::run(&reader, [CandidateSearch::new(&owners, start, end)], |_| {
            Ok(())
        })
        .unwrap();

    assert_eq!(numbers(&candidates), [1]);
    assert_eq!(reader.owners(), ["acme", "other"]);
    assert_eq!(
        reader.requests(),
        [(ReadKind::Attribution, None), (ReadKind::Attribution, None)]
    );
}
