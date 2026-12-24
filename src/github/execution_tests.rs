use super::*;
use crate::process::is_alive;
#[test]
fn closed_bug_search_keeps_closures_before_the_exact_end() {
    with_recorded_signal(
        "github::execution_tests::closed_bug_search_keeps_closures_before_the_exact_end",
        |_| {
            let fixture = Fixture::new("");
            // Emulate GitHub's inclusive '..' date operator.
            // The bug closed at 15:00:00, before the exact 15:00:00.500 cutoff.
            fixture.script(
                r#"exec python3 - "$@" <<'PY'
import datetime, json, sys
search = next(arg[7:] for arg in sys.argv[1:] if arg.startswith('search='))
window = next(word[7:] for word in search.split() if word.startswith('closed:'))
parse = lambda value: datetime.datetime.fromisoformat(value.replace('Z', '+00:00'))
closed = '2026-10-24T15:00:00Z'
at = parse(closed)
lower, upper = window.split('..')
visible = parse(lower) <= at <= parse(upper)
bug = {
    'url': 'https://github.com/acme/widgets/issues/8',
    'title': 'Wrong answer', 'body': 'The answer should be 42.',
    'closedAt': closed, 'repository': {'nameWithOwner': 'acme/widgets'},
    'labels': {'nodes': [{'name': 'bug'}], 'pageInfo': {'hasNextPage': False}},
    'timelineItems': {'nodes': [{'closer': None}]}
}
nodes = [bug] if visible else []
print(json.dumps({'data': {'search': {
    'issueCount': len(nodes), 'nodes': nodes,
    'pageInfo': {'hasNextPage': False, 'endCursor': None}
}}}))
PY"#,
            );
            let end = chrono::DateTime::parse_from_rfc3339("2026-10-24T15:00:00.500Z")
                .unwrap()
                .with_timezone(&chrono::Utc);
            let start = end - chrono::TimeDelta::minutes(1);
            let bugs = GitHub::new()
                .closed_bugs(&["acme".into()], start, end)
                .unwrap();
            assert_eq!(
                bugs.len(),
                1,
                "the search omitted a closure before the exact end"
            );
        },
    );
}

use crate::interrupt;
use crate::test_support::with_recorded_signal;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[test]
fn primary_quota_failure_records_a_shared_wait() {
    with_recorded_signal(
        "github::execution_tests::primary_quota_failure_records_a_shared_wait",
        |_| {
            let fixture = Fixture::new("");
            // SAFETY: this test runs in an isolated child before any workers.
            unsafe { std::env::set_var("HOME", fixture.temp.path()) };
            fixture.script(
                r#"case "$*" in
  'api user --hostname github.com') echo '{"login":"octocat"}' ;;
  'api rate_limit --hostname github.com')
    echo '{"resources":{"core":{"remaining":0,"reset":4102444800}}}' ;;
  *) echo 'API rate limit exceeded for user ID 123. (HTTP 403)' >&2; exit 1 ;;
esac"#,
            );
            let error = GitHub::new().issue_title(&issue()).unwrap_err();
            assert!(format!("{error:#}").contains("API rate limit exceeded"));
            let path = fixture.path(".thirdshift/github-quota.json");
            assert!(
                path.exists(),
                "primary quota failure left no shared Quota wait"
            );
            let record: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(record["waits"][0]["host"], "github.com");
            assert_eq!(record["waits"][0]["login"], "octocat");
            assert_eq!(record["waits"][0]["resource"], "core");
            assert_eq!(record["waits"][0]["reset_at"], "2100-01-01T00:00:00Z");
            assert_eq!(record["waits"][0]["remaining"], 0);
        },
    );
}

#[test]
fn primary_quota_failure_scopes_graphql_and_defaults_only_unreadable_resets() {
    with_recorded_signal(
        "github::execution_tests::primary_quota_failure_scopes_graphql_and_defaults_only_unreadable_resets",
        |_| {
            for (index, response) in [
                "{}",
                r#"{"resources":{"graphql":{"reset":"bad"}}}"#,
                r#"{"resources":{"graphql":{"reset":4102444800}}}"#,
            ]
            .into_iter()
            .enumerate()
            {
                let fixture = Fixture::new("");
                // SAFETY: isolated test process, before workers start.
                unsafe {
                    std::env::set_var("GH_HOST", "git.example.com");
                    std::env::set_var("GH_ENTERPRISE_TOKEN", "test-secret-never-stored");
                }
                fixture.script(&format!(
                    "case \"$1 $2\" in\n  'api user') echo '{{\"login\":\"enterprise-user\"}}' ;;\n  'api rate_limit') echo '{response}' ;;\n  *) echo 'GraphQL: RATE_LIMIT_EXCEEDED (HTTP 429)' >&2; exit 1 ;;\nesac"
                ));
                let before = Utc::now();
                assert!(GitHub::new().issue_title(&issue()).is_err());
                let after = Utc::now();
                let bytes = fs::read(fixture.path(".thirdshift/github-quota.json")).unwrap();
                assert!(!String::from_utf8_lossy(&bytes).contains("test-secret-never-stored"));
                let record: Value = serde_json::from_slice(&bytes).unwrap();
                let wait = &record["waits"][0];
                assert_eq!(wait["host"], "git.example.com");
                assert_eq!(wait["login"], "enterprise-user");
                assert_eq!(wait["resource"], "graphql");
                let reset = DateTime::parse_from_rfc3339(wait["reset_at"].as_str().unwrap())
                    .unwrap()
                    .to_utc();
                if index == 2 {
                    assert_eq!(reset.timestamp(), 4102444800);
                } else {
                    assert!(reset >= before + chrono::Duration::minutes(15));
                    assert!(reset <= after + chrono::Duration::minutes(15));
                }
                assert!(
                    GitHub::new()
                        .quota_waits_for("github.com")
                        .unwrap()
                        .is_empty()
                );
                assert_eq!(
                    GitHub::new()
                        .quota_waits_for("git.example.com")
                        .unwrap()
                        .len(),
                    1
                );
            }
        },
    );
}

#[test]
fn a_rest_quota_failure_in_a_repository_named_graphql_keeps_the_core_resource() {
    with_recorded_signal(
        "github::execution_tests::a_rest_quota_failure_in_a_repository_named_graphql_keeps_the_core_resource",
        |_| {
            let fixture = Fixture::new("");
            fixture.script(
                r#"case "$1 $2" in
  'api user') echo '{"login":"octocat"}' ;;
  'api rate_limit') echo '{"resources":{"core":{"remaining":0,"reset":4102444800}}}' ;;
  *) echo 'HTTP 403: API rate limit exceeded (https://api.github.com/repos/acme/graphql/issues/7/comments)' >&2; exit 1 ;;
esac"#,
            );
            let issue = IssueUrl::parse("https://github.com/acme/graphql/issues/7").unwrap();
            assert!(GitHub::new().comment_issue(&issue, "hello").is_err());
            let waits = GitHub::new().quota_waits().unwrap();
            assert_eq!(waits.len(), 1);
            assert!(matches!(waits[0].resource, quota::Resource::Core));
        },
    );
}

#[test]
fn changing_credentials_does_not_reuse_another_users_wait() {
    with_recorded_signal(
        "github::execution_tests::changing_credentials_does_not_reuse_another_users_wait",
        |_| {
            let fixture = Fixture::new("");
            fixture.script(
                r#"case "$1 $2" in
  'api user') printf '{"login":"%s"}\n' "$GH_TOKEN" ;;
  'api rate_limit') echo '{"resources":{"core":{"remaining":0,"reset":4102444800}}}' ;;
  *) echo 'API rate limit exceeded' >&2; exit 1 ;;
esac"#,
            );
            // SAFETY: isolated test process, before workers start.
            unsafe { std::env::set_var("GH_TOKEN", "alice") };
            assert!(GitHub::new().issue_title(&issue()).is_err());
            assert_eq!(GitHub::new().quota_waits().unwrap().len(), 1);
            unsafe { std::env::set_var("GH_TOKEN", "bob") };
            assert!(GitHub::new().quota_waits().unwrap().is_empty());
            assert!(GitHub::new().issue_title(&issue()).is_err());
            assert_eq!(GitHub::new().quota_waits().unwrap().len(), 1);
            unsafe { std::env::set_var("GH_TOKEN", "alice") };
            assert_eq!(GitHub::new().quota_waits().unwrap().len(), 1);
        },
    );
}

#[test]
fn a_confirmed_app_stays_trusted_when_another_gh_profile_is_used() {
    with_recorded_signal(
        "github::execution_tests::a_confirmed_app_stays_trusted_when_another_gh_profile_is_used",
        |_| {
            let fixture = Fixture::new(
                r#"case "$1 $2" in
  'api user')
    case "$GH_CONFIG_DIR" in
      */app) echo '{"login":"fleet-runner[bot]"}' ;;
      *) echo '{"login":"operator"}' ;;
    esac ;;
  'api graphql') cat <<'JSON'
{"data":{"repository":{"issue":{"title":"App work","body":"Issue body","comments":{"pageInfo":{"hasNextPage":false},"nodes":[
  {"author":{"__typename":"Bot","login":"fleet-runner"},"authorAssociation":"NONE","body":"App comment","createdAt":"2026-10-01T12:00:00Z"},
  {"author":{"__typename":"User","login":"fleet-runner"},"authorAssociation":"NONE","body":"Person comment","createdAt":"2026-10-01T12:00:00Z"}
]}}}}}
JSON
    ;;
  *) exit 1 ;;
esac"#,
            );
            // SAFETY: this test runs in an isolated process.
            unsafe { std::env::set_var("GH_CONFIG_DIR", fixture.path("app")) };
            assert!(
                GitHub::new()
                    .trusted_commenter("NONE", Some("fleet-runner[bot]"))
                    .unwrap()
            );
            unsafe { std::env::set_var("GH_CONFIG_DIR", fixture.path("person")) };
            let github = GitHub::new();
            assert!(
                github
                    .trusted_commenter("NONE", Some("fleet-runner[bot]"))
                    .unwrap()
            );
            assert!(
                !github
                    .trusted_commenter("NONE", Some("fleet-runner"))
                    .unwrap()
            );
            assert!(
                !github
                    .trusted_commenter("NONE", Some("other[bot]"))
                    .unwrap()
            );
            let input = github.issue_for_session(&issue()).unwrap();
            assert!(input.contains("App comment"), "{input}");
            assert!(!input.contains("Person comment"), "{input}");

            unsafe { std::env::set_var("GH_HOST", "git.example.com") };
            assert!(
                !github
                    .trusted_commenter("NONE", Some("fleet-runner[bot]"))
                    .unwrap()
            );

            unsafe { std::env::remove_var("GH_HOST") };
            fs::write(
                fixture.path(".thirdshift/github-trusted-apps.json"),
                "invalid JSON",
            )
            .unwrap();
            assert!(
                !github
                    .trusted_commenter("NONE", Some("fleet-runner[bot]"))
                    .unwrap()
            );
            assert!(github.trusted_commenter("NONE", Some("operator")).unwrap());
        },
    );
}

#[test]
fn an_app_with_a_bare_graphql_viewer_is_trusted_and_remembered() {
    with_recorded_signal(
        "github::execution_tests::an_app_with_a_bare_graphql_viewer_is_trusted_and_remembered",
        |_| {
            let fixture = Fixture::new(
                r#"case "$1 $2:$GH_CONFIG_DIR" in
  'api user:'*/app)
    echo 'gh: Resource not accessible by integration (HTTP 403)' >&2
    exit 1 ;;
  'api user:'*/person) echo '{"login":"operator"}' ;;
  'api graphql:'*/app)
    case "$*" in
      *node*) echo '{"data":{"node":{"__typename":"Bot","id":"B_example","login":"example-app"}}}' ;;
      *) echo '{"data":{"viewer":{"__typename":"Bot","id":"B_example","login":"example-app"}}}' ;;
    esac ;;
  'api users/example-app%5Bbot%5D:'*|'api users/example-app%5bbot%5d:'*|'api users/example-app[bot]:'*)
    [ -f "$HOME/bot-api-available" ] || exit 1
    echo '{"login":"example-app[bot]","type":"Bot","node_id":"B_example"}' ;;
  *) exit 1 ;;
esac"#,
            );
            // SAFETY: this test runs in an isolated process.
            unsafe { std::env::set_var("GH_CONFIG_DIR", fixture.path("app")) };
            let github = GitHub::new();
            let _ = github
                .trusted_commenter("NONE", Some("example-app[bot]"))
                .unwrap();
            fs::write(fixture.path("bot-api-available"), "ready").unwrap();
            assert!(
                github
                    .trusted_commenter("NONE", Some("example-app[bot]"))
                    .unwrap()
            );
            assert!(
                !github
                    .trusted_commenter("NONE", Some("example-app"))
                    .unwrap()
            );
            let listing = crate::github::trusted_apps::Action::List.run().unwrap();
            assert!(listing.contains("example-app[bot]"), "{listing}");

            unsafe { std::env::set_var("GH_CONFIG_DIR", fixture.path("person")) };
            assert!(
                github
                    .trusted_commenter("NONE", Some("example-app[bot]"))
                    .unwrap()
            );
            assert!(
                !github
                    .trusted_commenter("NONE", Some("example-app"))
                    .unwrap()
            );
        },
    );
}

#[test]
fn using_a_cached_app_advances_its_last_used_time() {
    with_recorded_signal(
        "github::execution_tests::using_a_cached_app_advances_its_last_used_time",
        |_| {
            let fixture = Fixture::new(
                r#"case "$1 $2" in
  'api user') echo '{"login":"repeat-app[bot]"}' ;;
  'issue view') echo '{"title":"App work"}' ;;
  *) exit 1 ;;
esac"#,
            );
            const LOGIN: &str = "repeat-app[bot]";
            const EARLIER: &str = "2020-01-01T00:00:00Z";
            assert!(
                GitHub::new()
                    .trusted_commenter("NONE", Some(LOGIN))
                    .unwrap()
            );
            let path = fixture.path(".thirdshift/github-trusted-apps.json");
            let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            record["github.com"][LOGIN]["first_seen"] = Value::String(EARLIER.into());
            record["github.com"][LOGIN]["last_seen"] = Value::String(EARLIER.into());
            fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
            let github = GitHub::new();
            assert_eq!(github.issue_title(&issue()).unwrap(), "App work");
            let listing = crate::github::trusted_apps::Action::List.run().unwrap();
            let row = listing
                .lines()
                .find(|line| line.starts_with(LOGIN))
                .unwrap();
            let columns: Vec<_> = row.split('\t').collect();
            assert_eq!(columns[1], EARLIER, "{listing}");
            assert!(columns[2] > EARLIER, "{listing}");
        },
    );
}

#[test]
fn a_legacy_quota_identity_is_reconfirmed_as_an_app() {
    with_recorded_signal(
        "github::execution_tests::a_legacy_quota_identity_is_reconfirmed_as_an_app",
        |_| {
            let fixture = Fixture::new(
                r#"case "$1 $2:$GH_CONFIG_DIR" in
 'api user:'*/app) exit 1 ;;
 'api graphql:'*/app) echo '{"data":{"viewer":{"login":"legacy-app","id":"B_legacy"}}}' ;;
 'api users/legacy-app%5Bbot%5D:'*/app) echo '{"login":"legacy-app[bot]","type":"Bot","node_id":"B_legacy"}' ;;
 'api user:'*/person) echo '{"login":"operator"}' ;;
 *) exit 1 ;;
esac"#,
            );
            // SAFETY: this test runs in an isolated process.
            unsafe { std::env::set_var("GH_CONFIG_DIR", fixture.path("app")) };
            GitHub::new().acting_account().unwrap();

            let path = fixture.path(".thirdshift/github-quota.json");
            let mut quota: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            let identity = quota["identities"][0].as_object_mut().unwrap();
            assert_eq!(identity["account"]["login"], "legacy-app");
            identity.remove("app_login");
            fs::write(&path, serde_json::to_vec(&quota).unwrap()).unwrap();
            fs::remove_file(fixture.path(".thirdshift/github-trusted-apps.json")).unwrap();

            assert!(
                GitHub::new()
                    .trusted_commenter("NONE", Some("legacy-app[bot]"))
                    .unwrap()
            );
            unsafe { std::env::set_var("GH_CONFIG_DIR", fixture.path("person")) };
            assert!(
                GitHub::new()
                    .trusted_commenter("NONE", Some("legacy-app[bot]"))
                    .unwrap()
            );
        },
    );
}

#[test]
fn an_app_is_remembered_after_its_record_becomes_writable() {
    with_recorded_signal(
        "github::execution_tests::an_app_is_remembered_after_its_record_becomes_writable",
        |_| {
            let fixture = Fixture::new(
                r#"case "$1 $2:$GH_CONFIG_DIR" in
  'api user:'*/app) echo '{"login":"fleet-runner[bot]"}' ;;
  'api user:'*/person) echo '{"login":"operator"}' ;;
  *) exit 1 ;;
esac"#,
            );
            let record = fixture.path(".thirdshift/github-trusted-apps.json");
            fs::create_dir_all(&record).unwrap();
            // SAFETY: this test runs in an isolated process.
            unsafe { std::env::set_var("GH_CONFIG_DIR", fixture.path("app")) };
            let github = GitHub::new();
            assert!(
                github
                    .trusted_commenter("NONE", Some("fleet-runner[bot]"))
                    .unwrap()
            );
            fs::remove_dir(&record).unwrap();
            assert!(
                github
                    .trusted_commenter("NONE", Some("fleet-runner[bot]"))
                    .unwrap()
            );
            unsafe { std::env::set_var("GH_CONFIG_DIR", fixture.path("person")) };
            assert!(
                github
                    .trusted_commenter("NONE", Some("fleet-runner[bot]"))
                    .unwrap()
            );
        },
    );
}

#[test]
fn only_api_confirmed_apps_survive_a_profile_switch() {
    with_recorded_signal(
        "github::execution_tests::only_api_confirmed_apps_survive_a_profile_switch",
        |_| {
            let fixture = Fixture::new(
                r#"case "$1 $2:$GH_CONFIG_DIR" in
  'api user:'*/person) echo '{"login":"former-operator"}' ;;
  'api user:'*/current) echo '{"login":"reported"}' ;;
  'api graphql:'*/graphql) echo '{"data":{"viewer":{"login":"verified[bot]"}}}' ;;
  'api graphql:'*/same-name) echo '{"data":{"viewer":{"id":"U_reader","login":"reader"}}}' ;;
  'api users/reader%5Bbot%5D:'*/same-name) echo '{"login":"reader[bot]","type":"Bot","node_id":"B_reader"}' ;;
  'auth status:'*/reported) echo '{"hosts":{"github.com":[{"active":true,"login":"reported[bot]"}]}}' ;;
  *) exit 1 ;;
esac"#,
            );
            let github = GitHub::new();
            // SAFETY: this test runs in an isolated process.
            for (profile, login) in [
                ("person", "former-operator"),
                ("reported", "reported[bot]"),
                ("graphql", "verified[bot]"),
                ("same-name", "reader"),
            ] {
                unsafe { std::env::set_var("GH_CONFIG_DIR", fixture.path(profile)) };
                assert!(github.trusted_commenter("NONE", Some(login)).unwrap());
            }
            unsafe { std::env::set_var("GH_CONFIG_DIR", fixture.path("current")) };
            for login in ["former-operator", "reported[bot]", "reader[bot]"] {
                assert!(!github.trusted_commenter("NONE", Some(login)).unwrap());
            }
            assert!(
                github
                    .trusted_commenter("NONE", Some("verified[bot]"))
                    .unwrap()
            );
        },
    );
}

/// A person can register the bare name GraphQL uses for an App. Until the
/// viewer's type is confirmed, that person is not the acting account.
#[test]
fn a_person_sharing_an_unconfirmed_app_name_is_not_self() {
    with_recorded_signal(
        "github::execution_tests::a_person_sharing_an_unconfirmed_app_name_is_not_self",
        |_| {
            // `api user` cannot answer for an App installation token, and the
            // Bot lookup cannot answer either. The viewer login stays the
            // bare name, with no type.
            let _fixture = Fixture::new(
                r#"case "$1 $2" in
  'api user') exit 1 ;;
  'api graphql') echo '{"data":{"viewer":{"login":"reader","id":"B_reader"}}}' ;;
  *) exit 1 ;;
esac"#,
            );
            assert!(
                !GitHub::new()
                    .trusted_commenter("NONE", Some("reader"))
                    .unwrap(),
                "a person sharing the App's bare name was trusted as thirdshift itself"
            );
        },
    );
}

/// The viewer's type is enough. The acting login is the App's bot login
/// even when the REST alias lookup cannot answer.
#[test]
fn an_app_viewer_is_its_bot_login_when_the_alias_lookup_cannot_answer() {
    with_recorded_signal(
        "github::execution_tests::an_app_viewer_is_its_bot_login_when_the_alias_lookup_cannot_answer",
        |_| {
            let _fixture = Fixture::new(
                r#"case "$1 $2" in
  'api user') exit 1 ;;
  'api graphql') echo '{"data":{"viewer":{"__typename":"Bot","login":"reader","id":"B_reader"}}}' ;;
  *) exit 1 ;;
esac"#,
            );
            let github = GitHub::new();
            assert_eq!(github.acting_account().unwrap().login, "reader[bot]");
            assert!(
                github
                    .trusted_commenter("NONE", Some("reader[bot]"))
                    .unwrap()
            );
            assert!(
                !github.trusted_commenter("NONE", Some("reader")).unwrap(),
                "a person sharing the App's bare name was trusted as thirdshift itself"
            );
        },
    );
}

/// A viewer typed as a person is that person, even when the Bot lookup
/// cannot answer. The bare login is not left unconfirmed.
#[test]
fn a_user_viewer_is_that_person_when_the_alias_lookup_cannot_answer() {
    with_recorded_signal(
        "github::execution_tests::a_user_viewer_is_that_person_when_the_alias_lookup_cannot_answer",
        |_| {
            let _fixture = Fixture::new(
                r#"case "$1 $2" in
  'api user') exit 1 ;;
  'api graphql') echo '{"data":{"viewer":{"__typename":"User","login":"reader","id":"U_reader"}}}' ;;
  *) exit 1 ;;
esac"#,
            );
            let github = GitHub::new();
            assert_eq!(github.acting_account().unwrap().login, "reader");
            assert!(github.trusted_commenter("NONE", Some("reader")).unwrap());
            assert!(
                !github
                    .trusted_commenter("NONE", Some("reader[bot]"))
                    .unwrap()
            );
        },
    );
}

/// GitHub's `viewer` field is typed `User` for every successful query,
/// including a GitHub App. The Bot's node ID is what shows that viewer is
/// the App, not the person who holds the bare name.
#[test]
fn a_user_typed_viewer_with_the_bots_node_id_is_not_a_same_named_person() {
    with_recorded_signal(
        "github::execution_tests::a_user_typed_viewer_with_the_bots_node_id_is_not_a_same_named_person",
        |_| {
            let _fixture = Fixture::new(
                r#"case "$1 $2" in
  'api user') exit 1 ;;
  'api graphql') echo '{"data":{"viewer":{"__typename":"User","login":"reader","id":"B_reader"}}}' ;;
  'api users/reader%5Bbot%5D') echo '{"login":"reader[bot]","type":"Bot","node_id":"B_reader"}' ;;
  'api --paginate')
    printf '%s\n' '{"user":{"login":"reader","type":"User"},"body":"<!-- thirdshift-review {\"reviewed_head\":\"abc123\"} -->"}'
    ;;
  *) exit 1 ;;
esac"#,
            );
            let github = GitHub::new();
            assert!(
                !github.trusted_commenter("NONE", Some("reader")).unwrap(),
                "a person sharing the App's bare name was trusted as thirdshift itself"
            );
            assert!(
                github
                    .trusted_commenter("NONE", Some("reader[bot]"))
                    .unwrap()
            );
            let pr = crate::review::PullRequestUrl::parse("https://github.com/acme/widgets/pull/7")
                .unwrap();
            assert!(
                !github.reviewed_head(&pr, "abc123").unwrap(),
                "a person sharing the App's bare name forged thirdshift's review marker"
            );
        },
    );
}

#[test]
fn a_person_sharing_a_confirmed_app_name_cannot_forge_a_review_marker() {
    with_recorded_signal(
        "github::execution_tests::a_person_sharing_a_confirmed_app_name_cannot_forge_a_review_marker",
        |_| {
            let _fixture = Fixture::new(
                r#"case "$1 $2" in
  'api user') exit 1 ;;
  'api graphql')
    printf '%s\n' '{"data":{"viewer":{"__typename":"Bot","login":"reader","id":"B_reader"}}}'
    ;;
  'api --paginate')
    printf '%s\n' '{"user":{"login":"reader","type":"User"},"body":"<!-- thirdshift-review {\"reviewed_head\":\"abc123\"} -->"}'
    ;;
  *) exit 1 ;;
esac"#,
            );
            let pr = crate::review::PullRequestUrl::parse("https://github.com/acme/widgets/pull/7")
                .unwrap();
            let reviewed = GitHub::new().reviewed_head(&pr, "abc123").unwrap();
            assert!(
                !reviewed,
                "a person sharing the App's bare name forged thirdshift's review marker"
            );
        },
    );
}

#[test]
fn quota_failure_does_not_treat_a_close_comment_as_a_host_selector() {
    with_recorded_signal(
        "github::execution_tests::quota_failure_does_not_treat_a_close_comment_as_a_host_selector",
        |_| {
            let fixture = Fixture::new("");
            fixture.script(
                r#"case "$1 $2" in
  'api user') echo '{"login":"octocat"}' ;;
  'api rate_limit') echo '{"resources":{"core":{"remaining":0,"reset":4102444800}}}' ;;
  *) echo 'API rate limit exceeded' >&2; exit 1 ;;
esac"#,
            );
            assert!(
                GitHub::new()
                    .close_issue(&issue(), "--hostname=docs.example.net")
                    .is_err()
            );
            assert_eq!(
                GitHub::new().quota_waits_for("github.com").unwrap().len(),
                1
            );
            assert!(
                GitHub::new()
                    .quota_waits_for("docs.example.net")
                    .unwrap()
                    .is_empty()
            );
        },
    );
}

#[test]
fn quota_failure_uses_repository_host_instead_of_comment_url() {
    with_recorded_signal(
        "github::execution_tests::quota_failure_uses_repository_host_instead_of_comment_url",
        |_| {
            let fixture = Fixture::new("");
            fixture.script(
                r#"case "$1 $2" in
  'api user') echo '{"login":"octocat"}' ;;
  'api rate_limit')
    echo '{"resources":{"core":{"remaining":0,"reset":4102444800}}}' ;;
  *) echo 'API rate limit exceeded for user ID 123. (HTTP 403)' >&2; exit 1 ;;
esac"#,
            );
            assert!(
                GitHub::new()
                    .comment_issue(&issue(), "https://docs.example.net/")
                    .is_err()
            );
            let record: Value = serde_json::from_slice(
                &fs::read(fixture.path(".thirdshift/github-quota.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(record["waits"][0]["host"], "github.com");
            assert_eq!(record["waits"][0]["login"], "octocat");
            assert_eq!(record["waits"][0]["resource"], "core");
        },
    );
}

/// PATH changes happen only in the isolated process. Cleanup uses the
/// executable's recorded PID, including after a failed assertion.
struct Fixture {
    temp: tempfile::TempDir,
}

impl Fixture {
    fn new(script: &str) -> Self {
        let fixture = Self {
            temp: tempfile::tempdir().unwrap(),
        };
        fixture.script(script);
        let path = format!(
            "{}:{}",
            fixture.temp.path().display(),
            std::env::var("PATH").unwrap()
        );
        // SAFETY: this isolated process runs one test; no environment readers
        // or execution workers have started.
        unsafe {
            std::env::set_var("PATH", path);
            std::env::set_var("HOME", fixture.temp.path());
            std::env::remove_var("GH_HOST");
        }
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn script(&self, script: &str) {
        let gh = self.path("gh");
        crate::test_support::write_executable(
            &gh,
            &format!(
                "#!/bin/sh\necho $$ > '{}'\n{script}\n",
                self.path("pid").display()
            ),
        );
    }

    fn pid(&self) -> Option<libc::pid_t> {
        fs::read_to_string(self.path("pid"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(pid) = self.pid()
            && is_alive(pid)
        {
            let _ = crate::process::signal(pid, libc::SIGKILL);
        }
    }
}

fn issue() -> IssueUrl {
    IssueUrl::parse("https://github.com/acme/widgets/issues/7").unwrap()
}

fn candidate_with_history(fixture: &Fixture, events: &[Value]) -> Candidate {
    let response = serde_json::json!({"data": {"repository": {"issue": {
        "parent": null,
        "subIssues": {"nodes": []},
        "blockedBy": {"nodes": []},
        "linked": {"nodes": []},
        "labelled": {"nodes": events, "pageInfo": {"hasNextPage": false}}
    }}}});
    fixture.script(&format!("cat <<'RESPONSE'\n{response}\nRESPONSE"));
    GitHub::new()
        .candidate(&issue(), crate::labels::READY_FOR_AGENT)
        .unwrap()
}

fn label_event(kind: &str, label: &str, at: &str) -> Value {
    serde_json::json!({"__typename": kind, "label": {"name": label}, "createdAt": at})
}

#[test]
fn a_same_second_hand_back_counts_in_either_timeline_order() {
    with_recorded_signal(
        "github::execution_tests::a_same_second_hand_back_counts_in_either_timeline_order",
        |_| {
            let fixture = Fixture::new("");
            let claim = label_event("LabeledEvent", "in-progress", "2026-10-24T15:00:00Z");
            let ready = label_event("LabeledEvent", "ready-for-agent", "2026-10-24T15:42:42Z");
            let release = label_event("UnlabeledEvent", "in-progress", "2026-10-24T15:42:42Z");
            for swap in [[ready.clone(), release.clone()], [release, ready]] {
                let read = candidate_with_history(
                    &fixture,
                    &[claim.clone(), swap[0].clone(), swap[1].clone()],
                );
                assert!(read.handed_back, "{swap:?}");
                assert!(!read.claimed);
                assert_eq!(read.claim_generation, 1);
            }
        },
    );
}

#[test]
fn a_ready_label_strictly_before_claim_removal_is_not_a_hand_back() {
    with_recorded_signal(
        "github::execution_tests::a_ready_label_strictly_before_claim_removal_is_not_a_hand_back",
        |_| {
            let fixture = Fixture::new("");
            let read = candidate_with_history(
                &fixture,
                &[
                    label_event("LabeledEvent", "in-progress", "2026-10-24T15:00:00Z"),
                    label_event("LabeledEvent", "ready-for-agent", "2026-10-24T15:42:41Z"),
                    label_event("UnlabeledEvent", "in-progress", "2026-10-24T15:42:42Z"),
                ],
            );
            assert!(!read.handed_back);
            assert!(!read.claimed);
            assert_eq!(read.claim_generation, 1);
        },
    );
}

#[test]
fn a_same_second_claim_prevents_hand_back_in_every_timeline_order() {
    with_recorded_signal(
        "github::execution_tests::a_same_second_claim_prevents_hand_back_in_every_timeline_order",
        |_| {
            let fixture = Fixture::new("");
            let earlier = label_event("LabeledEvent", "in-progress", "2026-10-24T15:00:00Z");
            let claim = label_event("LabeledEvent", "IN-PROGRESS", "2026-10-24T15:42:42Z");
            let ready = label_event("LabeledEvent", "Ready-For-Agent", "2026-10-24T15:42:42Z");
            let release = label_event("UnlabeledEvent", "in-progress", "2026-10-24T15:42:42Z");
            for events in [
                vec![claim.clone(), ready.clone()],
                vec![ready.clone(), claim.clone()],
                vec![ready.clone(), release.clone(), claim.clone()],
                vec![release.clone(), claim.clone(), ready.clone()],
                vec![release, ready, claim],
            ] {
                let mut history = vec![earlier.clone()];
                history.extend(events);
                let read = candidate_with_history(&fixture, &history);
                assert!(read.claimed, "{history:?}");
                assert!(!read.handed_back, "{history:?}");
                assert_eq!(read.claim_generation, 2);
            }
        },
    );
}

#[test]
fn labelled_issue_reads_include_every_page_and_exclude_pull_requests() {
    with_recorded_signal(
        "github::execution_tests::labelled_issue_reads_include_every_page_and_exclude_pull_requests",
        |_| {
            let fixture = Fixture::new("");
            let label = Label::new("Architect plan & idea", "");
            let mut response = String::from(
                "{\"html_url\":\"https://github.com/acme/widgets/pull/42\",\"pull_request\":{}}\n",
            );
            for number in (1..=1001).rev() {
                response.push_str(
                    &serde_json::json!({
                        "html_url": format!("https://github.com/acme/widgets/issues/{number}"),
                        "title": format!("Plan {number}"),
                        "labels": [{"name": label.name()}],
                    })
                    .to_string(),
                );
                response.push('\n');
            }
            for state in ["open", "closed"] {
                fixture.script(&format!(
                    r#"
test "$*" = 'api --paginate --jq .[] repos/acme/widgets/issues?state={state}&labels=Architect+plan+%26+idea&sort=created&direction=desc&per_page=100' || exit 2
cat <<'ISSUES'
{response}ISSUES
"#,
                ));
                let github = GitHub::new();
                let listed = match state {
                    "open" => github.open_issues_labelled("acme/widgets", label),
                    "closed" => github.closed_issues_labelled("acme/widgets", label),
                    _ => unreachable!(),
                }
                .unwrap();
                assert_eq!(listed.len(), 1001, "{state}");
                assert_eq!(listed[0].issue.number, 1001);
                assert_eq!(listed[0].title, "Plan 1001");
                assert!(listed[0].labels.has(label));
                assert_eq!(listed[1000].issue.number, 1);
            }
        },
    );
}

#[test]
fn open_candidate_issues_merges_graphql_pages_handles_many_labels_and_errors() {
    with_recorded_signal(
        "github::execution_tests::open_candidate_issues_merges_graphql_pages_handles_many_labels_and_errors",
        |_| {
            let fixture = Fixture::new("");
            fixture.script(
                r#"exec python3 - "$@" <<'PY'
import json, sys

args = sys.argv[1:]
if args[:2] == ['api', '--paginate']:
    # REST returns #5 (GraphQL omits #5) and omits #7 and #9.
    print(json.dumps({
        'html_url': 'https://github.com/acme/widgets/issues/5',
        'title': 'From REST',
        'labels': [{'name': 'ready-for-agent'}, {'name': 'bug'}],
    }))
elif args[:2] == ['api', 'graphql']:
    after = next((a[6:] for a in args if a.startswith('after=')), None)
    if after is None:
        # Page 1: #9 (with hasNextPage labels triggering issue_labels fallback) + #9 duplicate later.
        page = {
            'pageInfo': {'hasNextPage': True, 'endCursor': 'cursor-1'},
            'nodes': [{
                'url': 'https://github.com/acme/widgets/issues/9',
                'title': 'Nine with many labels',
                'labels': {'pageInfo': {'hasNextPage': True}, 'nodes': [{'name': 'ready-for-agent'}]},
            }],
        }
    else:
        assert after == 'cursor-1', after
        # Page 2: duplicate #9 (should be deduplicated) and #7.
        page = {
            'pageInfo': {'hasNextPage': False, 'endCursor': None},
            'nodes': [
                {
                    'url': 'https://github.com/acme/widgets/issues/9',
                    'title': 'Nine duplicate',
                    'labels': {'pageInfo': {'hasNextPage': False}, 'nodes': [{'name': 'ready-for-agent'}]},
                },
                {
                    'url': 'https://github.com/acme/widgets/issues/7',
                    'title': 'Seven from GraphQL',
                    'labels': {'pageInfo': {'hasNextPage': False}, 'nodes': [{'name': 'ready-for-agent'}, {'name': 'bug'}]},
                },
            ],
        }
    print(json.dumps({'data': {'repository': {'issues': page}}}))
elif args[:3] == ['issue', 'view', '9']:
    assert args == ['issue', 'view', '9', '--repo', 'acme/widgets', '--json', 'labels'], args
    print(json.dumps({'labels': [{'name': 'ready-for-agent'}, {'name': 'enhancement'}]}))
else:
    sys.exit(f'unexpected gh args: {args}')
PY"#,
            );

            let candidates = GitHub::new()
                .open_candidate_issues("acme/widgets", crate::labels::READY_FOR_AGENT)
                .unwrap();
            assert_eq!(candidates.omitted_by_rest, vec![7, 9]);
            assert_eq!(candidates.omitted_by_graphql, vec![5]);
            assert_eq!(
                candidates.disagreement().as_deref(),
                Some(
                    "GitHub ready-for-agent listing disagreement: REST omitted #7 and #9 (found via GraphQL); GraphQL omitted #5 (found via REST)"
                )
            );
            let numbers: Vec<_> = candidates.issues.iter().map(|i| i.issue.number).collect();
            assert_eq!(numbers, vec![5, 9, 7]);
            let nine = candidates
                .issues
                .iter()
                .find(|i| i.issue.number == 9)
                .unwrap();
            assert!(nine.labels.has(Label::new("enhancement", "")));

            fixture.script(
                r#"exec python3 - "$@" <<'PY'
import json, sys
args = sys.argv[1:]
if args[:2] == ['api', '--paginate']:
    sys.exit(0)
print(json.dumps({'errors': [{'message': 'GraphQL upstream failure'}]}))
PY"#,
            );
            let err = GitHub::new()
                .open_candidate_issues("acme/widgets", crate::labels::READY_FOR_AGENT)
                .unwrap_err();
            assert!(
                err.to_string().contains("gh api graphql returned errors"),
                "{err:#}"
            );
        },
    );
}

#[test]
fn a_transient_private_security_issue_listing_recovers() {
    with_recorded_signal(
        "github::execution_tests::a_transient_private_security_issue_listing_recovers",
        |_| {
            let fixture = Fixture::new("");
            fixture.script(&format!(
                r#"
if [ "$2" = 'repos/acme/widgets' ]; then
  printf '%s' '{{"private":true}}'
  exit 0
fi
case "$*" in
  *security-advisories*)
    echo 'gh: Not Found (HTTP 404)' >&2
    exit 1
    ;;
esac
echo read >> '{reads}'
if [ ! -f '{failed}' ]; then
  touch '{failed}'
  echo 'HTTP 504: Gateway Timeout' >&2
  exit 1
fi
exit 0
"#,
                reads = fixture.path("reads").display(),
                failed = fixture.path("failed").display(),
            ));
            let result = GitHub::new().security_records("acme/widgets");
            assert!(
                result.is_ok(),
                "private issue listing did not recover: {:?}",
                result.err()
            );
            assert_eq!(
                fs::read_to_string(fixture.path("reads")).unwrap(),
                "read\nread\n"
            );
        },
    );
}

#[test]
fn private_record_reads_recover_without_repeating_the_following_write() {
    with_recorded_signal(
        "github::execution_tests::private_record_reads_recover_without_repeating_the_following_write",
        |_| {
            use crate::security::reproduction::{Outcome, Reproduction};
            let fixture = Fixture::new("");
            let value = serde_json::json!({
                "number": 42, "title": "Bound input", "state": "open",
                "html_url": "https://github.com/acme/widgets/issues/42",
                "labels": [{"name": "needs-triage"}],
                "body": "Fingerprint: `bounded`\nAudited commit: `0123456789abcdef0123456789abcdef01234567`\nPrivate evidence.\n",
            });
            let record = SecurityRecords::issues(Vec::new())
                .decode_created(value.clone())
                .unwrap();
            let reproduction = Reproduction {
                outcome: Outcome::NotReproduced,
                notes: "Private reproduction notes.".into(),
                test: "bounded_input()".into(),
            };
            for operation in ["link", "reproduction"] {
                fixture.script(&format!(
                    r#"
if [ "$2" = '--method' ]; then
  echo write >> '{writes}'
  cat > '{body}'
  echo 'HTTP 504: private mutation evidence' >&2
  exit 1
fi
echo read >> '{reads}'
if [ ! -f '{failed}' ]; then
  touch '{failed}'
  echo 'HTTP 504: private read evidence' >&2
  exit 1
fi
cat <<'JSON'
{value}
JSON
"#,
                    reads = fixture.path("reads").display(),
                    writes = fixture.path("writes").display(),
                    body = fixture.path("body").display(),
                    failed = fixture.path("failed").display(),
                ));
                let github = GitHub::new();
                let result = match operation {
                    "link" => github.link_security_fix("acme/widgets", &record, &issue()),
                    "reproduction" => {
                        github.update_security_record("acme/widgets", &record, &reproduction)
                    }
                    _ => unreachable!(),
                };
                let error = format!("{:#}", result.unwrap_err());
                assert!(
                    !error.contains("private read evidence")
                        && !error.contains("private mutation evidence")
                );
                assert_eq!(
                    fs::read_to_string(fixture.path("reads")).unwrap(),
                    "read\nread\n",
                    "{operation}: {error}"
                );
                assert_eq!(
                    fs::read_to_string(fixture.path("writes")).unwrap(),
                    "write\n"
                );
                let body = fs::read_to_string(fixture.path("body")).unwrap();
                assert!(body.contains(if operation == "link" {
                    "Fix Ticket:"
                } else {
                    "Private reproduction notes."
                }));
                for name in ["reads", "writes", "failed"] {
                    fs::remove_file(fixture.path(name)).unwrap();
                }
            }
        },
    );
}

#[test]
fn a_transient_issue_read_recovers_without_exposing_the_failure() {
    with_recorded_signal(
        "github::execution_tests::a_transient_issue_read_recovers_without_exposing_the_failure",
        |_| {
            let fixture = Fixture::new("");
            fixture.script(&format!(
                r#"
echo read >> '{reads}'
if [ ! -f '{failed}' ]; then
  touch '{failed}'
  echo 'HTTP 504: Gateway Timeout' >&2
  exit 1
fi
printf '%s' '{{"title":"Recovered"}}'
"#,
                reads = fixture.path("reads").display(),
                failed = fixture.path("failed").display(),
            ));
            assert_eq!(GitHub::new().issue_title(&issue()).unwrap(), "Recovered");
            assert_eq!(
                fs::read_to_string(fixture.path("reads")).unwrap(),
                "read\nread\n"
            );
        },
    );
}

#[test]
fn permanent_reads_and_quota_reads_outside_a_command_are_not_retried() {
    with_recorded_signal(
        "github::execution_tests::permanent_reads_and_quota_reads_outside_a_command_are_not_retried",
        |_| {
            let fixture = Fixture::new("");
            for stderr in [
                "HTTP 401: Bad credentials: unexpected EOF",
                "HTTP 403: Resource not accessible",
                "HTTP 404: Not Found",
                "HTTP 422: Validation Failed",
                "To get started with GitHub CLI, please run: gh auth login",
                "GraphQL: API rate limit exceeded for user ID 123. (HTTP 429)",
                "GraphQL: API rate limit already exceeded for user ID 123.",
                "GraphQL: RATE_LIMIT_EXCEEDED (HTTP 429)",
                "API rate limit exceeded for user ID 123. (HTTP 429)",
            ] {
                fixture.script(&format!(
                    "case \"$1 $2\" in\n  'api user') echo '{{\"login\":\"runner\"}}'; exit 0 ;;\n  'api rate_limit') echo '{{}}'; exit 0 ;;\nesac\necho read >> '{}'\ncat >&2 <<'ERROR'\n{stderr}\nERROR\nexit 1",
                    fixture.path("reads").display()
                ));
                let error = GitHub::new().issue_title(&issue()).unwrap_err();
                assert!(format!("{error:#}").contains(stderr));
                assert_eq!(
                    fs::read_to_string(fixture.path("reads")).unwrap(),
                    "read\n",
                    "{stderr}"
                );
                fs::remove_file(fixture.path("reads")).unwrap();
            }
        },
    );
}

#[test]
fn persistent_read_failures_stop_after_three_attempts_with_the_last_cause() {
    with_recorded_signal(
        "github::execution_tests::persistent_read_failures_stop_after_three_attempts_with_the_last_cause",
        |_| {
            let fixture = Fixture::new("");
            // macOS wc pads the count; format the attempt as an integer.
            fixture.script(&format!(
                "echo read >> '{reads}'\nn=$(wc -l < '{reads}')\necho \"HTTP 504: failure $((n))\" >&2\nexit 1",
                reads = fixture.path("reads").display(),
            ));
            let started = Instant::now();
            let error = GitHub::new().issue_title(&issue()).unwrap_err();
            assert_eq!(
                error.to_string(),
                "gh issue view failed: HTTP 504: failure 3"
            );
            assert_eq!(
                fs::read_to_string(fixture.path("reads")).unwrap(),
                "read\nread\nread\n"
            );
            assert!(started.elapsed() >= Duration::from_secs(3));
            assert!(started.elapsed() < Duration::from_secs(10));
        },
    );
}

#[test]
fn interruption_during_read_backoff_starts_no_further_request() {
    with_recorded_signal(
        "github::execution_tests::interruption_during_read_backoff_starts_no_further_request",
        |signal| {
            let fixture = Fixture::new("");
            let reads = fixture.path("reads");
            fixture.script(&format!(
                "echo read >> '{}'\necho 'HTTP 504: Gateway Timeout' >&2\nexit 1",
                reads.display()
            ));
            let marker = reads.clone();
            let sender = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !marker.exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(marker.exists(), "gh never started");
                std::thread::sleep(Duration::from_millis(250));
                signal_hook::low_level::raise(signal).unwrap();
            });
            let started = Instant::now();
            let result = GitHub::new().issue_title(&issue());
            sender.join().unwrap();
            assert_eq!(result.unwrap_err().to_string(), "interrupted");
            assert_eq!(fs::read_to_string(reads).unwrap(), "read\n");
            assert!(started.elapsed() < Duration::from_secs(2));
        },
    );
}

#[test]
fn transient_transport_failures_recover_across_read_only_operations() {
    with_recorded_signal(
        "github::execution_tests::transient_transport_failures_recover_across_read_only_operations",
        |_| {
            let fixture = Fixture::new("");
            let github = GitHub::new();
            for (operation, failure, json) in [
                (
                    "issues",
                    "echo 'HTTP 429: Too Many Requests' >&2; exit 1",
                    "",
                ),
                (
                    "pr",
                    "echo 'read tcp: connection reset by peer' >&2; exit 1",
                    r#"{"body":"Recovered"}"#,
                ),
                ("labels", "echo 'EOF' >&2; exit 1", "[]"),
                (
                    "tickets",
                    "echo 'HTTP 503: Service Unavailable' >&2; exit 1",
                    r#"{"data":{"repository":{"issue":{"subIssues":{"nodes":[]}}}}}"#,
                ),
                ("profile", "printf '{'", r#"{"email":"me@example.com"}"#),
            ] {
                fixture.script(&format!(
                    r#"
echo read >> '{reads}'
if [ ! -f '{failed}' ]; then
  touch '{failed}'
  {failure}
else
  printf '%s' '{json}'
fi
"#,
                    reads = fixture.path("reads").display(),
                    failed = fixture.path("failed").display(),
                ));
                match operation {
                    "issues" => assert!(
                        github
                            .open_issues_labelled("acme/widgets", crate::labels::READY_FOR_AGENT)
                            .unwrap()
                            .is_empty()
                    ),
                    "pr" => assert_eq!(github.pr_body(&issue(), 12).unwrap(), "Recovered"),
                    "labels" => github.ensure_labels("acme/widgets", &[]).unwrap(),
                    "tickets" => assert!(github.tickets(&issue()).unwrap().is_empty()),
                    "profile" => assert_eq!(
                        github.profile_email().unwrap().as_deref(),
                        Some("me@example.com")
                    ),
                    _ => unreachable!(),
                }
                assert_eq!(
                    fs::read_to_string(fixture.path("reads")).unwrap(),
                    "read\nread\n",
                    "{operation}"
                );
                fs::remove_file(fixture.path("reads")).unwrap();
                fs::remove_file(fixture.path("failed")).unwrap();
            }
        },
    );
}

#[test]
fn transient_mutation_failures_are_never_retried() {
    with_recorded_signal(
        "github::execution_tests::transient_mutation_failures_are_never_retried",
        |_| {
            let fixture = Fixture::new("");
            fixture.script(&format!(
                r#"
if [ "$1 $2" = 'label list' ]; then
  printf '[]'
  exit 0
fi
echo "$1 $2" >> '{}'
echo 'HTTP 504: Gateway Timeout' >&2
exit 1
"#,
                fixture.path("mutations").display()
            ));
            let github = GitHub::new();
            for result in [
                github.close_issue(&issue(), "Done"),
                github.set_labels(&issue(), &Labels::default()),
                github.ensure_labels("acme/widgets", &[crate::labels::NEEDS_TRIAGE]),
                github
                    .create_issue(&issue(), "Title", "Body", &[])
                    .map(drop),
                github
                    .create_draft_pr(&issue(), "issue-7", "main", "Title", "Body")
                    .map(drop),
                github.mark_ready(&issue(), "12"),
                github.set_pr_body(&issue(), 12, "Body"),
                github.merge(&issue(), 12, "head"),
                github.rerun_failed_jobs(&issue(), 123),
            ] {
                assert!(format!("{:#}", result.unwrap_err()).contains("HTTP 504"));
            }
            assert_eq!(
                fs::read_to_string(fixture.path("mutations")).unwrap(),
                "issue close\napi --method\nlabel create\nissue create\npr create\npr ready\napi --method\npr merge\nrun rerun\n"
            );
        },
    );
}

#[test]
fn completion_read_retries_without_clearing_interruption() {
    with_recorded_signal(
        "github::execution_tests::completion_read_retries_without_clearing_interruption",
        |signal| {
            let fixture = Fixture::new("");
            fixture.script(&format!(
                r#"
if [ ! -f '{failed}' ]; then
  touch '{failed}'
  echo 'HTTP 504: Gateway Timeout' >&2
  exit 1
fi
printf '%s' '{{"title":"Recovered"}}'
"#,
                failed = fixture.path("failed").display(),
            ));
            let github = GitHub::new();
            signal_hook::low_level::raise(signal).unwrap();
            assert_eq!(
                github.completion().issue_title(&issue()).unwrap(),
                "Recovered"
            );
            assert!(interrupt::requested());
            assert_eq!(
                github.issue_title(&issue()).unwrap_err().to_string(),
                "interrupted"
            );
        },
    );
}

#[test]
fn parent_only_interruption_stops_active_github() {
    with_recorded_signal(
        "github::execution_tests::parent_only_interruption_stops_active_github",
        |signal| {
            let fixture = Fixture::new(&format!(
                "kill -{signal} {}\nexec sleep 3",
                std::process::id()
            ));
            let started = Instant::now();
            assert_eq!(
                GitHub::new().issue_title(&issue()).unwrap_err().to_string(),
                "interrupted"
            );
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "GitHub waited for natural expiry"
            );
            assert!(
                !is_alive(fixture.pid().expect("the executable never started")),
                "GitHub left its executable alive"
            );
        },
    );
}

#[test]
fn ordinary_github_refuses_reads_and_writes_before_spawn() {
    with_recorded_signal(
        "github::execution_tests::ordinary_github_refuses_reads_and_writes_before_spawn",
        |signal| {
            let fixture = Fixture::new("echo 'no pull requests found' >&2; exit 1");
            let github = GitHub::new();
            assert!(github.pr_snapshot(&issue(), "issue-7").unwrap().is_none());
            fs::remove_file(fixture.path("pid")).unwrap();
            signal_hook::low_level::raise(signal).unwrap();
            assert_eq!(
                github.issue_title(&issue()).unwrap_err().to_string(),
                "interrupted"
            );
            assert_eq!(
                github
                    .mark_ready(&issue(), "issue-7")
                    .unwrap_err()
                    .to_string(),
                "interrupted"
            );
            assert_eq!(
                github.checks_on(&issue(), "abc").err().unwrap().to_string(),
                "interrupted"
            );
            assert!(github.pr_snapshot(&issue(), "issue-7").is_err());
            assert!(
                !fixture.path("pid").exists(),
                "an ordinary operation spawned after interruption"
            );
        },
    );
}

fn finish_issue_creation(name: &str, already_interrupted: bool) {
    with_recorded_signal(name, |signal| {
        let github = GitHub::new();
        let completion = github.completion();
        let fixture = Fixture::new("");
        fixture.script(&format!(
            r#"
case "$1 $2" in
  'label list')
    kill -{signal} {parent}
    sleep 0.1
    printf '[]'
    ;;
  'label create') touch '{label}' ;;
  'issue create') printf '  https://github.com/acme/widgets/issues/8\n\n' ;;
  *) exit 1 ;;
esac
"#,
            parent = std::process::id(),
            label = fixture.path("label-created").display()
        ));
        if already_interrupted {
            signal_hook::low_level::raise(signal).unwrap();
        }
        let created = completion
            .create_issue(
                &issue(),
                "Finish",
                "Work",
                &[crate::labels::READY_FOR_AGENT],
            )
            .unwrap();
        assert_eq!(created.url, "https://github.com/acme/widgets/issues/8");
        assert!(fixture.path("label-created").exists());
        assert!(interrupt::requested());
        assert_eq!(
            github.issue_title(&issue()).unwrap_err().to_string(),
            "interrupted"
        );
        assert_eq!(
            GitHub::new().issue_title(&issue()).unwrap_err().to_string(),
            "interrupted"
        );
    });
}

#[test]
fn completion_finishes_nested_label_reads_and_writes_without_permitting_ordinary_views() {
    finish_issue_creation(
        "github::execution_tests::completion_finishes_nested_label_reads_and_writes_without_permitting_ordinary_views",
        true,
    );
}

#[test]
fn completion_finishes_with_a_newly_arriving_interrupt() {
    finish_issue_creation(
        "github::execution_tests::completion_finishes_with_a_newly_arriving_interrupt",
        false,
    );
}

#[test]
fn an_optional_pr_probe_propagates_active_cancellation_instead_of_absence() {
    with_recorded_signal(
        "github::execution_tests::an_optional_pr_probe_propagates_active_cancellation_instead_of_absence",
        |signal| {
            let fixture = Fixture::new(&format!(
                "echo 'no pull requests found' >&2\nkill -{signal} {}\nexec sleep 3",
                std::process::id()
            ));
            let error = GitHub::new()
                .pr_snapshot(&issue(), "issue-7")
                .expect_err("cancellation became absence");
            assert_eq!(error.to_string(), "interrupted");
            assert!(!is_alive(fixture.pid().unwrap()));
        },
    );
}

#[test]
fn cancelled_numbered_merge_still_allows_an_independent_completion_snapshot() {
    with_recorded_signal(
        "github::execution_tests::cancelled_numbered_merge_still_allows_an_independent_completion_snapshot",
        |signal| {
            let fixture = Fixture::new(&format!(
                r#"
case "$1 $2 $3" in
  'pr merge 12') kill -{signal} {parent}; exec sleep 3 ;;
  'pr view 12') printf '%s' '{{"number":12,"url":"https://github.com/acme/widgets/pull/12","state":"MERGED","headRefName":"issue-7","baseRefName":"main","isDraft":false,"mergeable":"UNKNOWN","headRefOid":"requested-head","isCrossRepository":false}}' ;;
  *) exit 1 ;;
esac
"#,
                parent = std::process::id()
            ));
            let github = GitHub::new();
            assert_eq!(
                github
                    .merge(&issue(), 12, "requested-head")
                    .unwrap_err()
                    .to_string(),
                "interrupted"
            );
            let snapshot = github
                .completion()
                .pr_snapshot(&issue(), "12")
                .unwrap()
                .unwrap();
            assert_eq!(snapshot.pr.number, 12);
            assert_eq!(snapshot.pr.state, PrState::Merged);
            assert_eq!(snapshot.pr.head, "issue-7");
            assert_eq!(snapshot.pr.base, "main");
            assert_eq!(snapshot.head_commit, "requested-head");
            assert_eq!(snapshot.mergeable, Mergeable::Unknown);
            assert!(!snapshot.from_fork);
            assert!(interrupt::requested());
            assert!(github.pr_snapshot(&issue(), "12").is_err());
            assert!(github.mark_ready(&issue(), "12").is_err());
            assert!(!is_alive(fixture.pid().unwrap()));
        },
    );
}

#[test]
fn numbered_pr_transitions_use_the_repository_and_guarded_merge_flags() {
    with_recorded_signal(
        "github::execution_tests::numbered_pr_transitions_use_the_repository_and_guarded_merge_flags",
        |_| {
            let _fixture = Fixture::new(
                r#"
case "$*" in
  'pr ready 12 --repo acme/widgets' | 'pr ready 12 --undo --repo acme/widgets' | 'pr merge 12 --repo acme/widgets --merge --match-head-commit abc') ;;
  *) echo "unexpected args: $*" >&2; exit 1 ;;
esac
"#,
            );
            let github = GitHub::new();
            github.mark_ready(&issue(), "12").unwrap();
            github
                .completion()
                .convert_to_draft(&issue(), "12")
                .unwrap();
            github.merge(&issue(), 12, "abc").unwrap();
        },
    );
}

#[test]
fn github_preserves_trimmed_text_json_and_paginated_items() {
    with_recorded_signal(
        "github::execution_tests::github_preserves_trimmed_text_json_and_paginated_items",
        |_| {
            let _fixture = Fixture::new(
                r#"
case "$1 $2" in
  'issue view') printf ' {"title":"Widgets"}\n' ;;
  'pr create') printf '  https://github.com/acme/widgets/pull/1\n\n' ;;
  'api --paginate')
    if test "$4" = '.check_runs[]'; then
      printf '%s\n' '{"name":"build","status":"completed","conclusion":"success"}' '{"name":"lint","status":"completed","conclusion":"failure"}'
    else
      printf '%s\n' '{"context":"external","state":"pending"}'
    fi ;;
  *) exit 1 ;;
esac
"#,
            );
            let github = GitHub::new();
            assert_eq!(github.issue_title(&issue()).unwrap(), "Widgets");
            assert_eq!(
                github
                    .create_draft_pr(&issue(), "issue-7", "main", "Widgets", "Work")
                    .unwrap(),
                "https://github.com/acme/widgets/pull/1"
            );
            let checks = github.checks_on(&issue(), "abc").unwrap();
            let answers: Vec<_> = checks
                .iter()
                .map(|check| (check.name.as_str(), check.conclusion.clone()))
                .collect();
            assert_eq!(
                answers,
                [
                    ("build", Conclusion::Success),
                    ("lint", Conclusion::Failure),
                    ("external", Conclusion::Pending)
                ]
            );
        },
    );
}

#[test]
fn checks_on_falls_back_to_actions_jobs_when_checks_are_forbidden() {
    with_recorded_signal(
        "github::execution_tests::checks_on_falls_back_to_actions_jobs_when_checks_are_forbidden",
        |_| {
            let _fixture = Fixture::new(
                r#"
case "$5" in
  */check-runs*) echo 'gh: Resource not accessible by personal access token (HTTP 403)' >&2; exit 1 ;;
  */actions/runs\?*) printf '%s\n' '{"id":900,"workflow_id":10,"created_at":"2026-10-19T12:00:00Z"}' '{"id":901,"workflow_id":10,"created_at":"2026-10-19T12:01:00Z","status":"completed","conclusion":"success"}' ;;
  */actions/runs/901/jobs\?*) printf '%s\n' '{"id":42,"name":"test","status":"completed","conclusion":"success","html_url":"https://github.com/acme/widgets/actions/runs/901/job/42"}' ;;
  */status*) printf '%s\n' '{"context":"deploy","state":"pending"}' ;;
  *) exit 1 ;;
esac
"#,
            );
            let checks = GitHub::new()
                .checks_on(&issue(), "abc")
                .unwrap_or_else(|error| {
                    panic!("Actions-readable CI must survive a check-runs 403: {error:#}")
                });
            assert_eq!(checks.len(), 2);
            assert_eq!(checks[0].name, "test");
            assert_eq!(checks[0].conclusion, Conclusion::Success);
            assert_eq!(
                checks[0].url.as_deref(),
                Some("https://github.com/acme/widgets/actions/runs/901/job/42")
            );
            assert_eq!(
                checks[0].job,
                Some(ActionsJob {
                    check_run: 42,
                    workflow_run: 901,
                    abandoned: false,
                })
            );
            assert_eq!(checks[1].conclusion, Conclusion::Pending);
        },
    );
}

#[test]
fn actions_fallback_keeps_unfinished_workflows_and_jobs_pending() {
    with_recorded_signal(
        "github::execution_tests::actions_fallback_keeps_unfinished_workflows_and_jobs_pending",
        |_| {
            let fixture = Fixture::new("");
            for job in [
                "",
                r#"{"id":42,"name":"setup","status":"completed","conclusion":"success","html_url":"https://github.com/acme/widgets/actions/runs/901/job/42"}"#,
                r#"{"id":42,"name":"test","status":"queued","conclusion":null,"html_url":"https://github.com/acme/widgets/actions/runs/901/job/42"}"#,
            ] {
                fixture.script(&format!(r#"
case "$5" in
  */check-runs*) echo 'gh: Forbidden (HTTP 403)' >&2; exit 1 ;;
  */actions/runs\?*) printf '%s\n' '{{"id":901,"workflow_id":10,"created_at":"2026-10-19T12:01:00Z","status":"in_progress","name":"CI"}}' ;;
  */jobs\?*) printf '%s' '{job}' ;;
  */status*) ;;
  *) exit 1 ;;
esac
"#));
                let checks = GitHub::new().checks_on(&issue(), "abc").unwrap();
                assert!(
                    checks
                        .iter()
                        .any(|check| check.conclusion == Conclusion::Unfinished)
                );
            }
        },
    );
}

#[test]
fn actions_fallback_preserves_errors_other_than_checks_403() {
    with_recorded_signal(
        "github::execution_tests::actions_fallback_preserves_errors_other_than_checks_403",
        |_| {
            let fixture = Fixture::new("");
            for (endpoint, code) in [
                ("check-runs", 401),
                ("check-runs", 404),
                ("check-runs", 500),
                ("actions/runs?", 403),
                ("actions/runs/901/jobs?", 403),
                ("status", 403),
            ] {
                fixture.script(&format!(r#"
case "$5" in
  *'{endpoint}'*) echo 'gh: endpoint failed (HTTP {code})' >&2; exit 1 ;;
  */check-runs*) echo 'gh: Forbidden (HTTP 403)' >&2; exit 1 ;;
  */actions/runs\?*) printf '%s\n' '{{"id":901,"workflow_id":10,"created_at":"2026-10-19T12:01:00Z"}}' ;;
  */jobs\?*|*/status*) ;;
  *) exit 1 ;;
esac
"#));
                let error = GitHub::new().checks_on(&issue(), "abc").err().unwrap();
                let message = format!("{error:#}");
                assert!(message.contains(endpoint), "{message}");
                assert!(
                    message.contains(&format!("gh: endpoint failed (HTTP {code})")),
                    "{message}"
                );
            }
        },
    );
}

#[test]
fn a_completed_newer_workflow_without_observed_jobs_cannot_establish_green_ci() {
    with_recorded_signal(
        "github::execution_tests::a_completed_newer_workflow_without_observed_jobs_cannot_establish_green_ci",
        |_| {
            let _fixture = Fixture::new(
                r#"
case "$5" in
  */check-runs*) printf '%s\n' '{"id":1,"name":"test","status":"completed","conclusion":"cancelled","details_url":"https://github.com/acme/widgets/actions/runs/900/job/1"}' ;;
  */actions/runs*) printf '%s\n' \
    '{"id":900,"workflow_id":10,"created_at":"2026-10-19T12:00:00Z","status":"completed","conclusion":"cancelled"}' \
    '{"id":901,"workflow_id":10,"created_at":"2026-10-19T12:01:00Z","status":"completed","conclusion":"failure","name":"CI","html_url":"https://github.com/acme/widgets/actions/runs/901"}' ;;
  */status*) printf '%s\n' '{"context":"deploy","state":"success"}' ;;
  *) exit 1 ;;
esac
"#,
            );
            if let Ok(checks) = GitHub::new().checks_on(&issue(), "abc") {
                assert!(
                    checks.iter().any(|check| !matches!(
                        check.conclusion,
                        Conclusion::Success | Conclusion::Neutral | Conclusion::Skipped
                    )),
                    "the newest workflow is failed but its jobs were not observed; this observation must not establish green CI"
                );
            }
        },
    );
}

#[test]
fn checks_on_ignores_older_runs_of_each_workflow_but_keeps_other_checks() {
    with_recorded_signal(
        "github::execution_tests::checks_on_ignores_older_runs_of_each_workflow_but_keeps_other_checks",
        |_| {
            let _fixture = Fixture::new(
                r#"
case "$5" in
  */check-runs*) printf '%s\n' \
    '{"id":1,"name":"test","status":"completed","conclusion":"cancelled","details_url":"https://github.com/acme/widgets/actions/runs/900/job/1"}' \
    '{"id":2,"name":"old-only","status":"completed","conclusion":"failure","details_url":"https://github.com/acme/widgets/actions/runs/900/job/2"}' \
    '{"id":3,"name":"test","status":"in_progress","details_url":"https://github.com/acme/widgets/actions/runs/901/job/3"}' \
    '{"id":4,"name":"test","status":"completed","conclusion":"failure","details_url":"https://github.com/acme/widgets/actions/runs/902/job/4"}' \
    '{"id":5,"name":"external","status":"completed","conclusion":"cancelled","details_url":"https://ci.example/test"}' ;;
  */actions/runs*) printf '%s\n' \
    '{"id":900,"workflow_id":10,"created_at":"2026-10-19T12:00:00Z"}' \
    '{"id":902,"workflow_id":20,"created_at":"2026-10-19T11:00:00Z"}' \
    '{"id":901,"workflow_id":10,"created_at":"2026-10-19T12:01:00Z"}' ;;
  */status*) printf '%s\n' '{"context":"deploy","state":"error"}' ;;
  *) exit 1 ;;
esac
"#,
            );
            let checks = GitHub::new().checks_on(&issue(), "abc").unwrap();
            let answers: Vec<_> = checks
                .iter()
                .map(|check| (check.name.as_str(), check.conclusion.clone()))
                .collect();
            assert_eq!(
                answers,
                [
                    ("test", Conclusion::Unfinished),
                    ("test", Conclusion::Failure),
                    ("external", Conclusion::Cancelled),
                    ("deploy", Conclusion::Error),
                ]
            );
        },
    );
}

#[test]
fn a_newer_pending_workflow_run_without_jobs_cannot_establish_green_ci() {
    with_recorded_signal(
        "github::execution_tests::a_newer_pending_workflow_run_without_jobs_cannot_establish_green_ci",
        |_| {
            let _fixture = Fixture::new(
                r#"
case "$5" in
  */check-runs*) printf '%s\n' '{"id":1,"name":"test","status":"completed","conclusion":"cancelled","details_url":"https://github.com/acme/widgets/actions/runs/900/job/1"}' ;;
  */actions/runs*) printf '%s\n' \
    '{"id":900,"workflow_id":10,"created_at":"2026-10-19T12:00:00Z","status":"completed"}' \
    '{"id":901,"workflow_id":10,"created_at":"2026-10-19T12:01:00Z","status":"queued","name":"CI","html_url":"https://github.com/acme/widgets/actions/runs/901"}' ;;
  */status*) printf '%s\n' '{"context":"deploy","state":"success"}' ;;
  *) exit 1 ;;
esac
"#,
            );
            let checks = GitHub::new().checks_on(&issue(), "abc").unwrap();
            assert!(checks.iter().any(|check| check.workflow_run
                == Some(WorkflowRun {
                    id: 901,
                    workflow_id: 10
                })));
            assert!(
                checks
                    .iter()
                    .any(|check| check.conclusion == Conclusion::Unfinished)
            );
            assert!(
                !checks
                    .iter()
                    .any(|check| check.conclusion == Conclusion::Cancelled)
            );
        },
    );
}

#[test]
fn an_in_progress_newer_run_with_only_a_finished_job_cannot_establish_green_ci() {
    with_recorded_signal(
        "github::execution_tests::an_in_progress_newer_run_with_only_a_finished_job_cannot_establish_green_ci",
        |_| {
            // A later job that `needs` this one has no check run yet. The
            // superseded run's failure must not remain, and the open run must
            // not look finished: CI watch treats a listing with no pending
            // or failed check as passed and a Merge run can land it.
            let _fixture = Fixture::new(
                r#"
case "$5" in
  */check-runs*) printf '%s\n' \
    '{"id":1,"name":"test","status":"completed","conclusion":"failure","details_url":"https://github.com/acme/widgets/actions/runs/900/job/1"}' \
    '{"id":2,"name":"setup","status":"completed","conclusion":"success","details_url":"https://github.com/acme/widgets/actions/runs/901/job/2"}' ;;
  */actions/runs*) printf '%s\n' \
    '{"id":900,"workflow_id":10,"created_at":"2026-10-19T12:00:00Z","status":"completed","conclusion":"cancelled","name":"CI"}' \
    '{"id":901,"workflow_id":10,"created_at":"2026-10-19T12:01:00Z","status":"in_progress","name":"CI","html_url":"https://github.com/acme/widgets/actions/runs/901"}' ;;
  */status*) ;;
  *) exit 1 ;;
esac
"#,
            );
            let checks = GitHub::new().checks_on(&issue(), "abc").unwrap();
            let observed: Vec<_> = checks
                .iter()
                .map(|check| format!("{}:{:?}", check.name, check.conclusion))
                .collect();
            assert!(
                checks.iter().all(|check| check.name != "test"),
                "superseded run stayed visible: {observed:?}"
            );
            assert!(
                checks
                    .iter()
                    .any(|check| check.conclusion == Conclusion::Unfinished),
                "open run looked finished: {observed:?}"
            );
            assert!(
                checks.iter().any(|check| {
                    check.workflow_run
                        == Some(WorkflowRun {
                            id: 901,
                            workflow_id: 10,
                        })
                }),
                "newest run lost its identity: {observed:?}"
            );
        },
    );
}

#[test]
fn replacement_workflow_status_survives_partial_job_listings() {
    with_recorded_signal(
        "github::execution_tests::replacement_workflow_status_survives_partial_job_listings",
        |_| {
            let mut observed = Vec::new();
            for (job_conclusion, run_fields, expected) in [
                (
                    "failure",
                    r#""status":"in_progress""#,
                    Conclusion::Unfinished,
                ),
                (
                    "success",
                    r#""status":"completed","conclusion":"cancelled""#,
                    Conclusion::Cancelled,
                ),
                (
                    "success",
                    r#""status":"completed","conclusion":"failure""#,
                    Conclusion::Failure,
                ),
            ] {
                let script = r#"
case "$5" in
  */check-runs*) printf '%s\n' \
    '{"id":1,"name":"test","status":"completed","conclusion":"failure","details_url":"https://github.com/acme/widgets/actions/runs/900/job/1"}' \
    '{"id":2,"name":"setup","status":"completed","conclusion":"JOB_CONCLUSION","details_url":"https://github.com/acme/widgets/actions/runs/901/job/2"}' ;;
  */actions/runs*) printf '%s\n' \
    '{"id":900,"workflow_id":10,"created_at":"2026-10-19T12:00:00Z","status":"completed","conclusion":"failure"}' \
    '{"id":901,"workflow_id":10,"created_at":"2026-10-19T12:01:00Z","name":"CI",RUN_FIELDS}' ;;
  */status*) ;;
  *) exit 1 ;;
esac
"#
                .replace("JOB_CONCLUSION", job_conclusion)
                .replace("RUN_FIELDS", run_fields);
                let _fixture = Fixture::new(&script);
                let checks = GitHub::new().checks_on(&issue(), "abc").unwrap();
                observed.push(checks.iter().any(|check| {
                    check.workflow_run
                        == Some(WorkflowRun {
                            id: 901,
                            workflow_id: 10,
                        })
                        && check.conclusion == expected
                }));
            }
            assert_eq!(observed, [true, true, true]);
        },
    );
}

#[test]
fn github_reports_each_check_as_github_named_it() {
    with_recorded_signal(
        "github::execution_tests::github_reports_each_check_as_github_named_it",
        |_| {
            let _fixture = Fixture::new(
                r#"
case "$1 $2" in
  'api --paginate')
    if test "$4" = '.check_runs[]'; then
      printf '%s\n' \
        '{"name":"build","status":"completed","conclusion":"cancelled"}' \
        '{"name":"test","status":"completed","conclusion":"timed_out"}' \
        '{"name":"lint","status":"in_progress","conclusion":null}' \
        '{"name":"docs","status":"completed","conclusion":null}' \
        '{"name":"audit","status":"completed","conclusion":"someday"}'
    else
      printf '%s\n' '{"context":"external","state":"error"}'
    fi ;;
  *) exit 1 ;;
esac
"#,
            );
            let checks = GitHub::new().checks_on(&issue(), "abc").unwrap();
            let answers: Vec<_> = checks
                .iter()
                .map(|check| (check.name.as_str(), check.conclusion.clone()))
                .collect();
            assert_eq!(
                answers,
                [
                    ("build", Conclusion::Cancelled),
                    ("test", Conclusion::TimedOut),
                    ("lint", Conclusion::Unfinished),
                    ("docs", Conclusion::Unrecognised(String::new())),
                    ("audit", Conclusion::Unrecognised("someday".into())),
                    ("external", Conclusion::Error),
                ]
            );
        },
    );
}

#[test]
fn github_keeps_its_exit_and_parse_diagnostics() {
    with_recorded_signal(
        "github::execution_tests::github_keeps_its_exit_and_parse_diagnostics",
        |_| {
            let fixture = Fixture::new("printf ' refused \\n' >&2; exit 1");
            let github = GitHub::new();
            assert_eq!(
                github.issue_title(&issue()).unwrap_err().to_string(),
                "gh issue view failed: refused"
            );
            assert_eq!(
                github
                    .mark_ready(&issue(), "issue-7")
                    .unwrap_err()
                    .to_string(),
                "gh pr ready issue-7 --repo acme/widgets failed: refused"
            );
            assert_eq!(
                github.checks_on(&issue(), "abc").err().unwrap().to_string(),
                "gh api repos/acme/widgets/commits/abc/check-runs?per_page=100 failed: refused"
            );
            fixture.script("printf 'invalid'");
            assert_eq!(
                github.issue_title(&issue()).unwrap_err().to_string(),
                "gh issue view returned invalid JSON"
            );
            assert_eq!(
                github.checks_on(&issue(), "abc").err().unwrap().to_string(),
                "gh api repos/acme/widgets/commits/abc/check-runs?per_page=100 returned invalid JSON"
            );
        },
    );
}

#[test]
fn spec_creation_observes_the_returned_number_with_completion_after_interruption() {
    with_recorded_signal(
        "github::execution_tests::spec_creation_observes_the_returned_number_with_completion_after_interruption",
        |signal| {
            let fixture = Fixture::new("");
            fixture.script(&format!(
                r#"
printf '%s\n' "$1 $2 $3" >> '{calls}'
case "$1 $2 $3" in
  'pr view issue-7')
    if test -f '{discovered}'; then
      printf '%s' '{{"number":13,"url":"https://github.com/acme/widgets/pull/13","state":"OPEN","headRefName":"issue-7","baseRefName":"main","isDraft":true,"mergeable":"MERGEABLE","headRefOid":"head","isCrossRepository":false}}'
    else
      touch '{discovered}'
      echo 'no pull requests found' >&2
      exit 1
    fi ;;
  'issue view 7') printf '%s' '{{"title":"Widgets"}}' ;;
  'pr create --repo') printf '  https://github.com/acme/widgets/pull/12\n\n' ;;
  'pr view 12') printf '%s' '{{"number":12,"url":"https://github.com/acme/widgets/pull/12","state":"OPEN","headRefName":"issue-7","baseRefName":"main","isDraft":true,"mergeable":"MERGEABLE","headRefOid":"head","isCrossRepository":false}}' ;;
  *) exit 1 ;;
esac
"#,
                calls = fixture.path("calls").display(),
                discovered = fixture.path("discovered").display(),
            ));
            let mut pr =
                crate::pull_request::PullRequest::new(&issue(), "issue-7", "main", GitHub::new());
            pr.resume_spec().unwrap();
            signal_hook::low_level::raise(signal).unwrap();

            assert_eq!(
                pr.land_spec("- [x] #8 landed\n").unwrap(),
                "https://github.com/acme/widgets/pull/12"
            );
            assert_eq!(
                fs::read_to_string(fixture.path("calls")).unwrap(),
                "pr view issue-7\nissue view 7\npr create --repo\npr view 12\n"
            );
            assert!(interrupt::requested());
            pr.begin_delivery();
            assert_eq!(pr.mark_ready(None).unwrap_err().to_string(), "interrupted");
        },
    );
}

#[test]
fn the_ticket_graph_fits_githubs_node_budget() {
    with_recorded_signal(
        "github::execution_tests::the_ticket_graph_fits_githubs_node_budget",
        |_| {
            let _fixture = Fixture::new(
                r#"exec python3 - "$@" <<'PY'
import json, re, sys
query = next(arg[6:] for arg in sys.argv[1:] if arg.startswith('query='))
sub_issues = int(re.search(r'subIssues\(first: (\d+)', query).group(1))
blockers = int(re.search(r'blockedBy\(first: (\d+)', query).group(1))
ticket_labels, blocker_labels = map(int, re.findall(r'labels\(first: (\d+)', query))
# GitHub counts possible nodes from every nested connection's requested size.
nodes = sub_issues * (1 + ticket_labels + blockers * (1 + blocker_labels))
if nodes > 500_000:
    print('MAX_NODE_LIMIT_EXCEEDED: ' + str(nodes), file=sys.stderr)
    sys.exit(1)
print(json.dumps({'data': {'repository': {'issue': {'subIssues': {'nodes': []}}}}}))
PY"#,
            );
            assert!(GitHub::new().tickets(&issue()).unwrap().is_empty());
        },
    );
}

#[test]
fn tickets_keep_the_urls_of_sub_issues_and_their_open_and_closed_blockers() {
    with_recorded_signal(
        "github::execution_tests::tickets_keep_the_urls_of_sub_issues_and_their_open_and_closed_blockers",
        |_| {
            let _fixture = Fixture::new(
                r#"
case "$*" in
  *'nodes { url title state labels(first: 40) { nodes { name } pageInfo { hasNextPage } } }'*)
    cat <<'JSON'
{"data":{"repository":{"issue":{"subIssues":{"nodes":[{"url":"https://github.com/other/widgets/issues/21","title":"A foreign Ticket","state":"OPEN","labels":{"nodes":[]},"subIssues":{"totalCount":0},"blockedBy":{"nodes":[{"url":"https://github.com/acme/widgets/issues/21","title":"A local blocker","state":"OPEN","labels":{"nodes":[{"name":"Ready-For-Agent"}],"pageInfo":{"hasNextPage":false}}},{"url":"https://github.com/another/widgets/issues/21","state":"CLOSED"}]}}]}}}}}
JSON
    ;;
  *) echo '{}' ;;
esac
"#,
            );
            let tickets = GitHub::new().tickets(&issue()).unwrap();
            assert_eq!(tickets.len(), 1);
            assert_eq!(tickets[0].title.as_deref(), Some("A foreign Ticket"));
            assert_eq!(
                tickets[0].open_blockers[0].title.as_deref(),
                Some("A local blocker")
            );
            assert!(
                tickets[0].open_blockers[0]
                    .labels
                    .has(crate::labels::READY_FOR_AGENT)
            );
            assert_eq!(
                tickets[0].issue.url,
                "https://github.com/other/widgets/issues/21"
            );
            assert_eq!(
                tickets[0]
                    .blockers
                    .iter()
                    .map(|issue| issue.url.as_str())
                    .collect::<Vec<_>>(),
                [
                    "https://github.com/acme/widgets/issues/21",
                    "https://github.com/another/widgets/issues/21"
                ]
            );
            assert_eq!(
                tickets[0]
                    .open_blockers
                    .iter()
                    .map(|blocker| blocker.issue.url.as_str())
                    .collect::<Vec<_>>(),
                ["https://github.com/acme/widgets/issues/21"]
            );
        },
    );
}

#[test]
fn a_ticket_or_blocker_without_a_valid_url_fails_the_graph_read() {
    with_recorded_signal(
        "github::execution_tests::a_ticket_or_blocker_without_a_valid_url_fails_the_graph_read",
        |_| {
            let fixture = Fixture::new("");
            for (ticket_url, blocker_url) in [
                (
                    serde_json::Value::Null,
                    serde_json::json!("https://github.com/acme/widgets/issues/21"),
                ),
                (
                    serde_json::json!("https://github.com/acme/widgets/issues/22"),
                    serde_json::Value::Null,
                ),
                (
                    serde_json::json!("https://github.com/acme/widgets/issues/22"),
                    serde_json::json!("https://example.invalid/issues/21"),
                ),
            ] {
                let response = serde_json::json!({"data":{"repository":{"issue":{"subIssues":{"nodes":[{"url":ticket_url,"state":"OPEN","labels":{"nodes":[]},"subIssues":{"totalCount":0},"blockedBy":{"nodes":[{"url":blocker_url,"state":"CLOSED"}]}}]}}}}});
                fixture.script(&format!("cat <<'JSON'\n{response}\nJSON"));
                assert!(
                    GitHub::new().tickets(&issue()).is_err(),
                    "accepted {response}"
                );
            }
        },
    );
}

#[test]
fn check_reads_classify_transport_and_api_failures_without_hiding_diagnostics() {
    with_recorded_signal(
        "github::execution_tests::check_reads_classify_transport_and_api_failures_without_hiding_diagnostics",
        |_| {
            let fixture = Fixture::new("");
            for (stderr, transient) in [
                ("unexpected end of JSON input", true),
                ("Get https://api.github.com: unexpected EOF", true),
                ("Get \"https://api.github.com\": EOF", true),
                ("EOF", true),
                ("error connecting to api.github.com", true),
                ("dial tcp: lookup api.github.com: no such host", true),
                ("read tcp: connection reset by peer", true),
                ("net/http: TLS handshake timeout", true),
                ("gh: too many requests (HTTP 429)", true),
                ("GraphQL: secondary rate limit exceeded (HTTP 429)", false),
                ("gh: Bad Gateway (HTTP 502)", true),
                ("gh: service unavailable (HTTP 503)", true),
                ("gh: Gateway Timeout (HTTP 504)", true),
                ("GraphQL: API rate limit exceeded (HTTP 429)", false),
                ("GraphQL: API rate limit already exceeded", false),
                ("gh: Bad credentials (HTTP 401)", false),
                ("gh: Resource not accessible (HTTP 403)", false),
                ("gh: Not Found (HTTP 404)", false),
                ("gh: Validation Failed (HTTP 422)", false),
                ("gh: Bad credentials (HTTP 401): unexpected EOF", false),
                ("gh: Bad credentials (HTTP 401): EOF", false),
                (
                    "To get started with GitHub CLI, please run: gh auth login",
                    false,
                ),
                ("unknown flag: --paginate", false),
                ("unsupported response format", false),
            ] {
                fixture.script(&format!("cat >&2 <<'ERROR'\n{stderr}\nERROR\nexit 1"));
                let error = GitHub::new().checks_on(&issue(), "abc").err().unwrap();
                assert_eq!(check_read_is_transient(&error), transient, "{error:#}");
                assert!(format!("{error:#}").contains(stderr));
            }
            for (stdout, transient) in [("{\"name\":", true), ("invalid", false), ("{}", false)] {
                fixture.script(&format!("cat <<'JSON'\n{stdout}\nJSON"));
                let error = GitHub::new().checks_on(&issue(), "abc").err().unwrap();
                assert_eq!(check_read_is_transient(&error), transient, "{error:#}");
            }
        },
    );
}

#[test]
fn a_recovery_cutoff_stops_an_in_flight_pull_request_read() {
    with_recorded_signal(
        "github::execution_tests::a_recovery_cutoff_stops_an_in_flight_pull_request_read",
        |_| {
            let fixture = Fixture::new("");
            fixture.script("exec sleep 30");
            let error = check_read_before(Instant::now() + Duration::from_secs(3), || {
                GitHub::new().pr_view(&issue(), "7", "state")
            })
            .unwrap_err();
            assert!(error.is::<process::TimedOut>(), "{error:#}");
            assert!(!is_alive(fixture.pid().unwrap()));
            fixture.script(r#"echo '{"state":"OPEN"}'"#);
            assert_eq!(
                GitHub::new().pr_view(&issue(), "7", "state").unwrap()["state"],
                "OPEN"
            );
        },
    );
}

#[test]
fn a_slow_process_listing_does_not_extend_a_ci_recovery_cutoff() {
    with_recorded_signal(
        "github::execution_tests::a_slow_process_listing_does_not_extend_a_ci_recovery_cutoff",
        |_| {
            let fixture = Fixture::new("exec /bin/sleep 30");
            let process_listing_started = fixture.path("ps-started");
            crate::test_support::write_executable(
                &fixture.path("ps"),
                &format!(
                    "#!/bin/sh\n: > '{}'\nexec /bin/sleep 8\n",
                    process_listing_started.display()
                ),
            );
            let started = Instant::now();
            let error = check_read_before(started + Duration::from_secs(3), || {
                GitHub::new().pr_view(&issue(), "7", "state")
            })
            .unwrap_err();
            assert!(error.is::<process::TimedOut>(), "{error:#}");
            assert!(!is_alive(fixture.pid().unwrap()));
            assert!(!process_listing_started.exists());
            assert!(
                started.elapsed() < Duration::from_secs(15),
                "3-second recovery took {:?}",
                started.elapsed()
            );
        },
    );
}

#[test]
fn a_stale_quota_report_cannot_disable_the_recovery_cutoff() {
    with_recorded_signal(
        "github::execution_tests::a_stale_quota_report_cannot_disable_the_recovery_cutoff",
        |_| {
            let fixture = Fixture::new("");
            quota::command::begin();
            fixture.script(&format!(r#"
case "$1 $2" in
  'pr view')
    if [ ! -f '{rejected}' ]; then
      touch '{rejected}'
      echo 'API rate limit exceeded for user ID 123. (HTTP 403)' >&2
      exit 1
    fi
    echo '{{"state":"OPEN"}}' ;;
  'api rate_limit') echo '{{"resources":{{"core":{{"remaining":5000,"reset":4102444800}}}}}}' ;;
  'api user') echo '{{"login":"octocat"}}' ;;
  'api --paginate')
    case "$*" in
      *'/check-runs?'*) sleep 5; echo '{{"name":"test","status":"completed","conclusion":"success"}}' ;;
      *'/status?'*) : ;;
      *) exit 2 ;;
    esac ;;
  *) exit 2 ;;
esac
"#, rejected = fixture.path("quota-rejected").display()));
            let result = check_read_before(Instant::now() + Duration::from_secs(3), || {
                assert_eq!(
                    GitHub::new().pr_view(&issue(), "7", "state")?["state"],
                    "OPEN"
                );
                GitHub::new().checks_on(&issue(), "abcdef0123456789abcdef0123456789abcdef01")
            });
            let error = result
                .err()
                .expect("a slow check read must still hit the recovery cutoff");
            assert!(error.is::<process::TimedOut>(), "{error:#}");
        },
    );
}

#[test]
fn cancellation_during_a_ci_check_read_starts_no_further_request() {
    with_recorded_signal(
        "github::execution_tests::cancellation_during_a_ci_check_read_starts_no_further_request",
        |signal| {
            let fixture = Fixture::new("");
            fixture.script(&format!(
                "echo read >> '{}'\nkill -{signal} {}\nexec sleep 3",
                fixture.path("reads").display(),
                std::process::id()
            ));
            let started = Instant::now();
            let error = crate::ci::Watch::new(&issue())
                .assess("abc", None, &mut |_| Ok(None), &mut |_| Ok(false))
                .err()
                .unwrap();

            assert_eq!(error.to_string(), "interrupted");
            assert_eq!(fs::read_to_string(fixture.path("reads")).unwrap(), "read\n");
            assert!(started.elapsed() < Duration::from_secs(2));
            assert!(!is_alive(fixture.pid().unwrap()));
        },
    );
}

/// A running Command, whose failures to connect wait up to `limit`, trying
/// again every 20ms so a test spends little time waiting.
fn connection_wait(limit: &str) {
    // SAFETY: this isolated process runs one test; no environment readers
    // or execution workers have started.
    unsafe {
        std::env::set_var("THIRDSHIFT_CONNECTION_WAIT_MS", limit);
        std::env::set_var("THIRDSHIFT_CONNECTION_RETRY_MS", "20");
    }
    crate::connection::begin();
}

/// A `gh` that records each call in `calls` and fails the first `fails`
/// with `stderr`, then runs `answer`.
fn failing_then(fixture: &Fixture, fails: u32, stderr: &str, answer: &str) -> PathBuf {
    let calls = fixture.path("calls");
    fixture.script(&format!(
        r#"echo "$*" >> '{calls}'
n=$(wc -l < '{calls}')
if [ "$n" -le {fails} ]; then printf '%s\n' '{stderr}' >&2; exit 1; fi
{answer}"#,
        calls = calls.display(),
    ));
    calls
}

fn lines(path: &std::path::Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn a_read_waits_out_a_connection_dropped_for_longer_than_three_attempts() {
    with_recorded_signal(
        "github::execution_tests::a_read_waits_out_a_connection_dropped_for_longer_than_three_attempts",
        |_| {
            let fixture = Fixture::new("");
            connection_wait("60000");
            let calls = failing_then(
                &fixture,
                6,
                "Get \"https://api.github.com/graphql\": dial tcp 140.82.112.6:443: connect: connection refused",
                r#"printf '%s' '{"title":"Reached"}'"#,
            );
            assert_eq!(GitHub::new().issue_title(&issue()).unwrap(), "Reached");
            assert_eq!(lines(&calls).len(), 7);
        },
    );
}

#[test]
fn a_connection_that_never_returns_fails_the_read_once_the_wait_is_over() {
    with_recorded_signal(
        "github::execution_tests::a_connection_that_never_returns_fails_the_read_once_the_wait_is_over",
        |_| {
            let fixture = Fixture::new("");
            connection_wait("300");
            let calls = failing_then(&fixture, 1000, "error connecting to api.github.com", "");
            let started = Instant::now();
            let error = GitHub::new().issue_title(&issue()).unwrap_err();
            assert!(
                format!("{error:#}").contains("error connecting to api.github.com"),
                "{error:#}"
            );
            assert!(started.elapsed() >= Duration::from_millis(300));
            // The short retries, a second then two, would follow a wait
            // that has already run out.
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "the short retries after the wait would repeat it: {:?}",
                started.elapsed()
            );
            assert!(lines(&calls).len() > 3, "{:?}", lines(&calls));
        },
    );
}

#[test]
fn an_answer_from_github_never_waits() {
    with_recorded_signal(
        "github::execution_tests::an_answer_from_github_never_waits",
        |_| {
            let fixture = Fixture::new("");
            connection_wait("60000");
            for stderr in [
                "gh: Bad credentials (HTTP 401)",
                "gh: Resource not accessible by integration (HTTP 403)",
                "To get started with GitHub CLI, please run: gh auth login",
            ] {
                let calls = failing_then(&fixture, 1000, stderr, "");
                assert!(GitHub::new().issue_title(&issue()).is_err());
                assert!(
                    GitHub::new()
                        .set_labels(&issue(), &["bug"].into_iter().collect())
                        .is_err()
                );
                assert_eq!(lines(&calls).len(), 2, "{stderr}");
                fs::remove_file(calls).unwrap();
            }
        },
    );
}

#[test]
fn a_write_that_never_left_is_sent_again_once_the_connection_returns() {
    with_recorded_signal(
        "github::execution_tests::a_write_that_never_left_is_sent_again_once_the_connection_returns",
        |_| {
            let fixture = Fixture::new("");
            connection_wait("60000");
            let calls = failing_then(
                &fixture,
                4,
                "Put \"https://api.github.com/x\": dial tcp: lookup api.github.com: no such host",
                "",
            );
            GitHub::new()
                .set_labels(&issue(), &["in-progress"].into_iter().collect())
                .unwrap();
            let calls = lines(&calls);
            assert_eq!(calls.len(), 5, "{calls:?}");
            assert!(
                calls
                    .iter()
                    .all(|call| call.starts_with("api --method PUT"))
            );
        },
    );
}

#[test]
fn a_label_write_whose_answer_was_lost_is_sent_again_only_if_a_read_shows_it_did_not_take_effect() {
    with_recorded_signal(
        "github::execution_tests::a_label_write_whose_answer_was_lost_is_sent_again_only_if_a_read_shows_it_did_not_take_effect",
        |_| {
            let fixture = Fixture::new("");
            connection_wait("60000");
            let calls = fixture.path("calls");
            let removed = fixture.path("removed");
            let lost = fixture.path("lost");
            // The first removal takes effect, and the connection loses its
            // answer; the second never reaches GitHub, and its answer too is
            // lost, so only a read can tell the two apart.
            let script = |takes_effect: bool| {
                format!(
                    r#"echo "$*" >> '{calls}'
case "$1 $2 $3" in
  'api --method DELETE')
    n=$(grep -c DELETE '{calls}')
    if [ "$n" -eq 1 ]; then
      {effect}
      echo 'Delete "https://api.github.com/x": read tcp 10.0.0.2:5000->140.82.112.6:443: read: connection reset by peer' >&2
      exit 1
    fi
    touch '{removed}' ;;
  'issue view 7')
    if [ -f '{removed}' ]; then echo '{{"labels":[{{"name":"bug"}}]}}'
    else echo '{{"labels":[{{"name":"bug"}},{{"name":"in-progress"}}]}}'; fi ;;
esac"#,
                    calls = calls.display(),
                    removed = removed.display(),
                    effect = if takes_effect {
                        format!("touch '{}'", removed.display())
                    } else {
                        format!("touch '{}'", lost.display())
                    },
                )
            };
            for takes_effect in [true, false] {
                let _ = fs::remove_file(&calls);
                let _ = fs::remove_file(&removed);
                fixture.script(&script(takes_effect));
                GitHub::new().remove_label(&issue(), "in-progress").unwrap();
                let deletes = lines(&calls)
                    .into_iter()
                    .filter(|call| call.contains("DELETE"))
                    .count();
                assert_eq!(deletes, if takes_effect { 1 } else { 2 });
                assert!(removed.exists());
            }
        },
    );
}

#[test]
fn an_interrupt_ends_the_connection_wait_promptly() {
    with_recorded_signal(
        "github::execution_tests::an_interrupt_ends_the_connection_wait_promptly",
        |signal| {
            let fixture = Fixture::new("");
            connection_wait("900000");
            let calls = failing_then(
                &fixture,
                u32::MAX,
                "dial tcp 140.82.112.6:443: connect: connection refused",
                "",
            );
            let marker = calls.clone();
            let sender = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !marker.exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                std::thread::sleep(Duration::from_millis(250));
                signal_hook::low_level::raise(signal).unwrap();
            });
            let started = Instant::now();
            let result = GitHub::new().issue_title(&issue());
            sender.join().unwrap();
            assert_eq!(result.unwrap_err().to_string(), "interrupted");
            assert!(started.elapsed() < Duration::from_secs(2));
            // Completion work, such as Claim ending, keeps going after the
            // interrupt, but no longer waits for the connection.
            let started = Instant::now();
            let error = GitHub::new()
                .completion()
                .issue_title(&issue())
                .unwrap_err();
            assert_ne!(error.to_string(), "interrupted");
            assert!(started.elapsed() < Duration::from_secs(2));
        },
    );
}

#[test]
fn only_viewing_listing_and_get_requests_and_graphql_queries_count_as_reads() {
    for args in [
        &["issue", "view", "7", "--json", "labels"][..],
        &["pr", "list", "--head", "issue-7"],
        &["pr", "checks", "3"],
        &["api", "repos/acme/widgets/issues/7"],
        &[
            "api",
            "--paginate",
            "--jq",
            ".check_runs[]",
            "repos/a/b/commits/x/check-runs",
        ],
        &["api", "--method", "GET", "search/issues", "-f", "q=is:open"],
        &["api", "graphql", "-f", "query=query { viewer { login } }"],
    ] {
        assert!(reads_only(args), "{args:?}");
    }
    for args in [
        &["pr", "merge", "3", "--merge"][..],
        &["pr", "ready", "3"],
        &["issue", "comment", "7", "--body", "x"],
        &[
            "api",
            "--method",
            "PUT",
            "repos/a/b/issues/7/labels",
            "-f",
            "labels[]=x",
        ],
        &["api", "--method", "DELETE", "repos/a/b/issues/7/labels/x"],
        &[
            "api",
            "repos/a/b/issues/7/sub_issues",
            "-F",
            "sub_issue_id=3",
        ],
        &[
            "api",
            "graphql",
            "-f",
            "query=mutation { addComment { id } }",
        ],
        &["run", "rerun", "5", "--failed"],
    ] {
        assert!(!reads_only(args), "{args:?}");
    }
}

#[test]
fn a_drop_after_secondary_limit_retries_still_gets_its_connection_wait() {
    with_recorded_signal(
        "github::execution_tests::a_drop_after_secondary_limit_retries_still_gets_its_connection_wait",
        |_| {
            let fixture = Fixture::new("");
            // SAFETY: this isolated process runs one test.
            unsafe { std::env::set_var("THIRDSHIFT_QUOTA_MINUTE_MS", "150") };
            quota::command::begin();
            // The secondary-limit retries take longer than the whole wait,
            // which counts only from the first failure to connect.
            connection_wait("500");
            let calls = fixture.path("calls");
            fixture.script(&format!(
                r#"echo "$*" >> '{calls}'
n=$(wc -l < '{calls}')
if [ "$n" -le 5 ]; then echo 'GraphQL: You have exceeded a secondary rate limit (HTTP 403)' >&2; exit 1; fi
if [ "$n" -le 7 ]; then echo 'dial tcp 140.82.112.6:443: connect: connection refused' >&2; exit 1; fi
printf '%s' '{{"title":"Reached"}}'"#,
                calls = calls.display(),
            ));
            assert_eq!(GitHub::new().issue_title(&issue()).unwrap(), "Reached");
        },
    );
}
