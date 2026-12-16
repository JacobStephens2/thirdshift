use super::*;

/// A `gh` that answers the fleet check's two reads with fixed JSON.
const GH: &str = r#"#!/bin/sh
case "$2" in
rate_limit) echo '{"resources":{"core":{"remaining":4321,"limit":5000,"reset":4102444800},"graphql":{"remaining":4999,"limit":5000,"reset":4102444800}}}' ;;
search/issues) echo '{"total_count":1,"incomplete_results":false,"items":[{"number":7,"title":"Widgets fail","html_url":"https://github.com/acme/widgets/issues/7","repository_url":"https://api.github.com/repos/acme/widgets","labels":[{"name":"agent-failed"}]}]}' ;;
*) exit 1 ;;
esac
"#;

#[test]
fn the_steward_check_api_answers_the_cli_json() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let config = home.path().join(".thirdshift/config.toml");
    let settings = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        format!("{settings}\n[steward]\nowners = [\"acme\"]\n"),
    )
    .unwrap();
    let bin = home.path().join("console-fixture-bin");
    fs::create_dir_all(&bin).unwrap();
    support::write_executable(&bin.join("gh"), GH);
    fs::create_dir_all(home.path().join(".thirdshift/fleet")).unwrap();
    fs::write(
        home.path().join(".thirdshift/fleet/last-tick"),
        "2026-12-15 09:00:00\n",
    )
    .unwrap();
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home.path());
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let output = Command::new(env!("CARGO_BIN_EXE_thirdshift"))
        .args(["steward", "--check", "--json"])
        .env("HOME", home.path())
        .env("PATH", std::env::join_paths(paths).unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut cli: Value = serde_json::from_slice(&output.stdout).unwrap();
    let mut observed = api::json(console.get("/api/v1/steward/check"));
    assert_eq!(observed["quota"]["facts"]["rest"]["remaining"], 4321);
    assert_eq!(observed["agent_failed"]["facts"][0]["number"], 7);
    for document in [&mut cli, &mut observed] {
        document.as_object_mut().unwrap().remove("now");
    }
    assert_eq!(observed, cli);
}
