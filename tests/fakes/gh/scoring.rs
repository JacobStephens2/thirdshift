//! Packet metadata and paginated issue revisions for Scoring command tests.
//! `scoring_prs` supplies PR metadata; `edits` supplies body `diff` snapshots
//! and title events' `previousTitle`/`currentTitle`, as GitHub returns them.
use super::*;

pub(super) fn packet(state: &Json, query: &str, variables: &BTreeMap<String, String>) -> bool {
    if query.contains("ClosedBugs") {
        closed_bugs(state, variables);
        return true;
    }
    let n = variables.get("number").map(String::as_str).unwrap_or("");
    let (field, node) = if query.contains("BugOriginReview") {
        ("pullRequest", state.at("origin_review_prs").at(n).clone())
    } else if query.contains("ScoringBranchIssue") {
        if !state.at("issues").has(n) {
            die(
                &format!("gh: Could not resolve to an Issue with the number of {n}."),
                1,
            );
        }
        let all_labels = issue_labels(state, n);
        let start: usize = variables
            .get("after")
            .map(|at| at.parse().unwrap())
            .unwrap_or(0);
        let end = (start + 100).min(all_labels.len());
        let labels = all_labels[start..end]
            .iter()
            .map(|label| object([("name", label.clone())]))
            .collect();
        (
            "issue",
            object([(
                "labels",
                object([
                    ("nodes", Array(labels)),
                    (
                        "pageInfo",
                        object([
                            ("hasNextPage", Bool(end < all_labels.len())),
                            ("endCursor", string(end.to_string())),
                        ]),
                    ),
                ]),
            )]),
        )
    } else if query.contains("ScoringEligibility") {
        let pr = scoring_pull_request(state, variables, n);
        (
            "pullRequest",
            object([
                ("headRefName", pr.at("headRefName").clone()),
                (
                    "closingIssuesReferences",
                    pr.at("closingIssuesReferences").clone(),
                ),
            ]),
        )
    } else if query.contains("ScoringPacket") {
        let pr = scoring_pull_request(state, variables, n);
        let tip = || string(origin_tip("main").unwrap());
        let base = || {
            let output = git(&origin_repo(), &["rev-list", "--max-parents=0", "main"]);
            assert!(output.status.success());
            string(String::from_utf8(output.stdout).unwrap().trim())
        };
        let node = object([
            (
                "title",
                pr.get("title")
                    .cloned()
                    .unwrap_or_else(|| string("Feature")),
            ),
            ("body", pr.at("body").clone()),
            ("headRefName", pr.at("headRefName").clone()),
            (
                "baseRefOid",
                pr.get("baseRefOid").cloned().unwrap_or_else(base),
            ),
            (
                "headRefOid",
                pr.get("headRefOid").cloned().unwrap_or_else(tip),
            ),
            (
                "mergeCommit",
                pr.get("mergeCommit")
                    .cloned()
                    .unwrap_or_else(|| object([("oid", tip())])),
            ),
            (
                "closingIssuesReferences",
                pr.get("packetClosingIssuesReferences")
                    .unwrap_or_else(|| pr.at("closingIssuesReferences"))
                    .clone(),
            ),
        ]);
        ("pullRequest", node)
    } else if query.contains("ScoringBody") || query.contains("ScoringTitle") {
        let body = query.contains("ScoringBody");
        let kind = if body { "body" } else { "title" };
        let revisions: Vec<_> = listed(state, "edits", n)
            .into_iter()
            .filter(|edit| edit.at("kind").str() == kind)
            .map(|edit| {
                if body {
                    object([
                        ("editedAt", edit.at("at").clone()),
                        ("deletedAt", edit.get("deletedAt").cloned().unwrap_or(Null)),
                        ("diff", edit.get("diff").cloned().unwrap_or(Null)),
                    ])
                } else {
                    object([
                        ("createdAt", edit.at("at").clone()),
                        ("previousTitle", edit.at("previousTitle").clone()),
                        ("currentTitle", edit.at("currentTitle").clone()),
                    ])
                }
            })
            .collect();
        let start: usize = variables
            .get("after")
            .map(|at| at.parse().unwrap())
            .unwrap_or(0);
        let end = (start + 100).min(revisions.len());
        let title = state
            .get("titles")
            .and_then(|titles| titles.get(n))
            .cloned()
            .unwrap_or_else(|| string(format!("Issue {n}")));
        let body = state
            .get("bodies")
            .and_then(|bodies| bodies.get(n))
            .cloned()
            .unwrap_or_else(|| string("Request"));
        let node = object([
            ("title", title),
            ("body", body),
            (
                "edits",
                object([
                    ("nodes", Array(revisions[start..end].to_vec())),
                    (
                        "pageInfo",
                        object([
                            ("hasNextPage", Bool(end < revisions.len())),
                            ("endCursor", string(end.to_string())),
                        ]),
                    ),
                ]),
            ),
        ]);
        ("issue", node)
    } else {
        return false;
    };
    println!(
        "{}",
        object([("data", object([("repository", object([(field, node)]))]))])
    );
    true
}

fn scoring_pull_request<'a>(
    state: &'a Json,
    variables: &BTreeMap<String, String>,
    number: &str,
) -> &'a Json {
    let repository = format!("{}/{}", variables["owner"], variables["repo"]);
    state
        .at("scoring_prs")
        .items()
        .iter()
        .find(|pr| {
            pr.at("number").python() == number
                && pr.at("repository").at("nameWithOwner").str() == repository
        })
        .expect("Scoring pull request")
}

fn closed_bugs(state: &Json, variables: &BTreeMap<String, String>) {
    let search = &variables["search"];
    let owner = search
        .split_whitespace()
        .find_map(|word| word.strip_prefix("user:"))
        .unwrap();
    let range = search
        .split_whitespace()
        .find_map(|word| word.strip_prefix("closed:"))
        .unwrap();
    let (start, end) = range
        .split_once("..")
        .unwrap_or(("", range.trim_start_matches(['<', '='])));
    let nodes: Vec<_> = state
        .get("scoring_bugs")
        .map(Json::items)
        .unwrap_or_default()
        .iter()
        .filter(|bug| {
            // Fixtures use UTC. GitHub search bounds have second precision;
            // production must enforce exact subsecond window boundaries.
            let at = &bug.at("closedAt").str()[..19];
            bug.at("repository")
                .at("nameWithOwner")
                .str()
                .split('/')
                .next()
                .unwrap()
                .eq_ignore_ascii_case(owner)
                && (start.is_empty() || at >= &start[..19])
                && if range.starts_with('<') && !range.starts_with("<=") {
                    at < &end[..19]
                } else {
                    at <= &end[..19]
                }
        })
        .cloned()
        .collect();
    let start: usize = variables
        .get("after")
        .and_then(|cursor| cursor.parse().ok())
        .unwrap_or(0);
    let end = (start + 50).min(nodes.len());
    println!(
        "{}",
        object([(
            "data",
            object([(
                "search",
                object([
                    ("issueCount", number(nodes.len())),
                    ("nodes", Array(nodes[start..end].to_vec())),
                    (
                        "pageInfo",
                        object([
                            ("hasNextPage", Bool(end < nodes.len())),
                            ("endCursor", string(end.to_string()))
                        ])
                    ),
                ])
            )])
        )])
    );
}
