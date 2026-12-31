use super::*;
use std::time::Instant;

#[test]
fn cron_run_now_preserves_pickup_skip_authors() {
    let scenario = fixture();
    for issue in [7, 8] {
        scenario.issue_is(issue, "OPEN");
        scenario.issue_labelled(issue, &["ready-for-agent"]);
    }
    let mut state = scenario.gh_state();
    state["issue_authors"] = json!({"7": "Alice", "8": "bob"});
    scenario.write_gh_state(&state);
    scenario.agent_does("exit 45\n");
    fs::write(
        scenario.path("home/crontab"),
        format!(
            "@daily cd '{}' && thirdshift pickup skip-author alice --skip-author bob\n",
            scenario.launch_dir().display()
        ),
    )
    .unwrap();
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = server(&scenario);
    let options = api::json(console.get("/api/v1/start-options"));
    assert_eq!(options["passes"].as_array().unwrap().len(), 1);
    let request: Value =
        serde_json::from_str(options["passes"][0]["request"].as_str().unwrap()).unwrap();

    let response = api::json(post(&console, &token, &request));

    // Clean up a wrongly dispatched detached Command before reporting failure.
    if let Some(name) = response["name"].as_str() {
        let _ = scenario.run(&["stop", name, "--json"]);
    }
    assert_eq!(response["outcome"], "skipped", "{response}");
    assert!(scenario.claude_calls().is_empty());
    for issue in [7, 8] {
        assert_eq!(scenario.issue_labels(issue), ["ready-for-agent"]);
        assert!(scenario.origin_log(&format!("issue-{issue}")).is_none());
    }
}

#[test]
fn cron_run_now_preserves_architect_and_secure_skip_authors() {
    let scenario = fixture();
    let directory = scenario.launch_dir();
    fs::write(
        scenario.path("home/crontab"),
        format!(
            "@daily cd '{0}' && thirdshift architect --plan-only skip-author Alice --skip-author bob\n\
             @daily cd '{0}' && thirdshift secure skip-author Alice --skip-author bob\n",
            directory.display()
        ),
    )
    .unwrap();
    let console = server(&scenario);
    let options = api::json(console.get("/api/v1/start-options"));
    let passes = options["passes"].as_array().unwrap();
    assert_eq!(passes.len(), 2, "{passes:?}");
    for pass in passes {
        let request: Value = serde_json::from_str(pass["request"].as_str().unwrap()).unwrap();
        assert_eq!(
            request["skip_authors"],
            json!(["Alice", "bob"]),
            "{request}"
        );
    }
}

#[test]
fn cron_run_now_preserves_a_fix_pass_behind_override() {
    let scenario = fixture();
    scenario.user_config_is("[console]\nport = 0\n[fix]\nbehind = { \"acme/widgets\" = 1 }\n");
    scenario.origin_has_branch("feature", "main", &["Feature"]);
    scenario.github_has_pr("feature", "main", "OPEN");
    scenario.origin_has_commit("main", "base.txt", "base update", "Advance base");
    let head = scenario.origin_git(&["rev-parse", "feature"]);
    let base = scenario.origin_git(&["rev-parse", "main"]);
    let mut state = scenario.gh_state();
    state["comparisons"][format!(
        "repos/acme/widgets/compare/{}...{}?per_page=1",
        head.trim(),
        base.trim()
    )] = json!({"ahead_by": 1});
    scenario.write_gh_state(&state);
    fs::write(
        scenario.path("home/crontab"),
        format!(
            "@daily cd '{}' && thirdshift fix behind 0 no-merge no-email\n",
            scenario.launch_dir().display()
        ),
    )
    .unwrap();
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = server(&scenario);
    let document = api::json(console.get("/api/v1/openapi.json"));
    // Clients tell a refused start from one that may still begin.
    let responses = &document["paths"]["/api/v1/runs"]["post"]["responses"];
    assert!(
        responses["422"]["description"]
            .as_str()
            .unwrap()
            .starts_with("Nothing started")
    );
    assert!(
        responses["504"]["description"]
            .as_str()
            .unwrap()
            .contains("may still start")
    );
    let schema = &document["paths"]["/api/v1/runs"]["post"]["requestBody"]["content"]["application/json"]
        ["schema"]["oneOf"];
    let fix = schema
        .as_array()
        .unwrap()
        .iter()
        .find(|variant| variant["properties"]["command"]["const"] == "fix")
        .unwrap();
    assert_eq!(
        fix["properties"]["behind"],
        json!({"type":"integer","minimum":0})
    );
    assert!(
        fix["not"]["anyOf"]
            .as_array()
            .unwrap()
            .iter()
            .any(|variant| variant["required"] == json!(["pull_request", "behind"]))
    );
    let options = api::json(console.get("/api/v1/start-options"));
    let request: Value =
        serde_json::from_str(options["passes"][0]["request"].as_str().unwrap()).unwrap();
    assert_eq!(request["behind"], 0);

    let response = api::json(post(&console, &token, &request));

    if let Some(name) = response["name"].as_str() {
        let _ = scenario.run(&["stop", name, "--json"]);
    }
    assert_eq!(response["outcome"], "skipped", "{response}");
    assert_eq!(scenario.origin_git(&["rev-parse", "feature"]), head);
    assert!(scenario.claude_calls().is_empty());
}

const RECORDS: &str = "home/.thirdshift/logs/acme/widgets/commands/issue";

#[test]
fn api_starts_custom_runner_experiments_and_shares_cli_refusals() {
    let scenario = fixture();
    scenario.agent_does("exit 1\n");
    // Arm preparation pins a Harness by canonical path; keep its argv[0]
    // identifying the fake provider after that canonicalization.
    for name in ["claude", "codex"] {
        let link = scenario.path(&format!("bin/{name}"));
        let pinned = scenario.path(&format!("versions/{name}"));
        fs::create_dir_all(pinned.parent().unwrap()).unwrap();
        support::copy_executable(&link.canonicalize().unwrap(), &pinned);
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(pinned, link).unwrap();
    }
    scenario.commit_locally("check.txt", "fixture\n", "Process fixture");
    let commit = scenario
        .launch_git(&["rev-parse", "HEAD"])
        .trim()
        .to_owned();
    let build = scenario.path(&format!("home/.thirdshift/evals/builds/{commit}"));
    fs::create_dir_all(&build).unwrap();
    support::copy_executable(
        Path::new(env!("CARGO_BIN_EXE_thirdshift")),
        &build.join("thirdshift"),
    );
    for (name, script) in [
        ("systemctl", "echo running"),
        (
            "systemd-run",
            "while [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"",
        ),
        ("journalctl", "exit 0"),
    ] {
        support::write_executable(
            &scenario.path(&format!("bin/{name}")),
            &format!("#!/bin/sh\n{script}\n"),
        );
    }
    let runners = scenario.path("home/.thirdshift/runners");
    fs::create_dir_all(&runners).unwrap();
    fs::write(runners.join("outside.toml"), "command = [\"false\"]\n").unwrap();
    let suite = scenario.path("home/.thirdshift/evals/suites/process");
    let task = suite.join("tasks/fixture");
    fs::create_dir_all(&task).unwrap();
    fs::write(task.join("issue.md"), "# Keep the fixture\n").unwrap();
    fs::write(suite.join("suite.toml"), "format = 1\ntrials_per_arm = 1\n[dependencies]\nfactory_skills = []\nsession_prompts = []\nharness_defaults = []\nmodel_defaults = []\neffort_defaults = []\n").unwrap();
    fs::write(
        task.join("task.toml"),
        format!(
            r#"format = 1
state = "approved"
session = "process"
provenance = "real"
environment = "host"
repository = {:?}
base = "{commit}"
change = "{commit}"
criteria = "Keep the fixture"
[inputs]
".thirdshift-issue.md" = "issue.md"
[trial]
issue_url = "https://github.com/acme/widgets/issues/7"
base = "main"
branch = "issue-7"
pr_url = "https://github.com/acme/widgets/pull/1"
[process_grading]
test_files = ["check.txt"]
fail_to_pass = [["true"]]
pass_to_pass = [["true"]]
"#,
            scenario.launch_dir()
        ),
    )
    .unwrap();
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let shell = scenario.path("login-shell");
    support::write_executable(&shell, "#!/bin/sh\nshift\nexec /bin/sh \"$@\"\n");
    let mut command = scenario.command(&["console", "--no-sign-in"]);
    command
        .env("SHELL", shell)
        .env("THIRDSHIFT_TRIAL_NO_SANDBOX", "1");
    let console = Console::start_command(command);
    let request =
        |options: Value| {
            reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(45)).build().unwrap()
        .post(format!("{}/api/v1/start", console.address)).bearer_auth(&token)
        .json(&json!({"repository":"acme/widgets", "command":"experiment", "experiment":options}))
        .send().unwrap()
        };
    for (selection, flags, native) in [
        (
            json!({"baseline_runner":"outside", "candidate":"HEAD"}),
            vec!["--baseline-runner", "outside", "HEAD"],
            Some("candidate"),
        ),
        (
            json!({"candidate_runner":"outside"}),
            vec!["--candidate-runner", "outside"],
            Some("baseline"),
        ),
        (
            json!({"baseline_runner":"outside", "candidate_runner":"outside"}),
            vec![
                "--baseline-runner",
                "outside",
                "--candidate-runner",
                "outside",
            ],
            None,
        ),
    ] {
        let mut options = json!({"suite":["process"], "draws":32, "yes":true, "no_wait":true});
        options
            .as_object_mut()
            .unwrap()
            .extend(selection.as_object().unwrap().clone());
        let response = request(options);
        assert_eq!(response.status(), 200, "{}", response.text().unwrap());
        // Wait for the detached Experiment to publish its terminal view.
        let deadline = Instant::now() + support::WAIT_BOUND;
        let view = loop {
            let views = api::json(console.get("/api/v1/experiments"));
            assert!(
                !views
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|view| view["state"] == "paused"),
                "{views}"
            );
            if let Some(view) = views.as_array().unwrap().iter().find(|view| {
                view["baseline"]["runner"].is_string() == (native != Some("baseline"))
                    && view["candidate"]["runner"].is_string() == (native != Some("candidate"))
                    && view["state"] == "completed"
            }) {
                break view.clone();
            }
            assert!(Instant::now() < deadline, "{views}");
            std::thread::sleep(Duration::from_millis(50));
        };
        if let Some(native) = native {
            assert_eq!(view[native]["commit"], commit);
        }
        // Completion is visible before the detached Command releases its lock.
        // Wait for the lock before repeating the Experiment through the CLI.
        let id = view["id"].as_str().unwrap();
        let lock_path = scenario.path(&format!("home/.thirdshift/evals/experiments/{id}/lock"));
        let lock = fs::File::open(lock_path).unwrap();
        loop {
            match lock.try_lock_shared() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) => {}
                Err(error) => panic!("could not lock Experiment {id}: {error}"),
            }
            assert!(
                Instant::now() < deadline,
                "Experiment {id} still holds its lock"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        drop(lock);

        let mut args = vec!["experiment"];
        args.extend(flags);
        args.extend([
            "--suite",
            "process",
            "--draws",
            "32",
            "--yes",
            "--no-wait",
            "--json",
        ]);
        let cli = scenario.run_with_env(&args, &[("THIRDSHIFT_TRIAL_NO_SANDBOX", "1")]);
        assert_eq!(cli.code, Some(0), "{}", cli.stderr);
        assert_eq!(serde_json::from_str::<Value>(&cli.stdout).unwrap(), view);
    }
    for options in [
        json!({"candidate_runner":"outside"}),
        json!({"candidate_runner":"outside", "suite":["process"], "release":true}),
        json!({"candidate_runner":"outside", "candidate":"HEAD", "suite":["process"]}),
        json!({"candidate_runner":"outside", "candidate_process":"ticket-run", "suite":["process"]}),
        json!({"baseline_runner":"outside", "baseline":"HEAD", "candidate":"HEAD", "suite":["process"]}),
        json!({"candidate_runner":"outside", "suite":["code-review"]}),
    ] {
        let response = request(options.clone());
        assert_eq!(
            response.status(),
            422,
            "{options}: {}",
            response.text().unwrap()
        );
    }
}

#[test]
fn release_start_requires_admin_including_the_named_person() {
    let scenario = fixture();
    scenario.user_config_is("[console]\nport = 0\nallowed_emails = ['owner@example.test']\n");
    let console = server(&scenario);
    let request = json!({"command":"release", "repository":"acme/unknown", "version":"1.2.3", "with_experiment":true,
        "harness":"codex", "model":"model-1", "effort":"high", "email":{"mode":"never"}});
    for path in ["/api/v1/runs", "/api/v1/start"] {
        for scope in ["read", "run", "read,run"] {
            let token = tokens::create(
                &scenario.path("home"),
                &format!("{path}-{scope}"),
                &["--scopes", scope],
            );
            let response = post_to(&console, path, &token, &request);
            assert_eq!(
                response.status(),
                403,
                "{path} {scope}: {}",
                response.text().unwrap()
            );
        }
    }
    let admin = tokens::create(&scenario.path("home"), "owner", &["--scopes", "admin"]);
    for path in ["/api/v1/runs", "/api/v1/start"] {
        let response = post_to(&console, path, &admin, &request);
        assert_eq!(response.status(), 422, "{}", response.text().unwrap());
        let error = response.json::<Value>().unwrap();
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .contains("no known Launch directory for acme/unknown"),
            "{error}"
        );
    }
    api::cli(
        &scenario.path("home"),
        &[
            "console",
            "scopes",
            "--email",
            "owner@example.test",
            "--scopes",
            "read,run",
            "--json",
        ],
    );
    let response = reqwest::blocking::Client::new()
        .post(format!("{}/api/v1/start", console.address))
        .bearer_auth(admin)
        .header("X-Thirdshift-Person", "owner@example.test")
        .json(&request)
        .send()
        .unwrap();
    assert_eq!(response.status(), 403, "{}", response.text().unwrap());
    assert!(!scenario.path("claude-calls.json").exists());
}

#[test]
fn release_start_schema_exposes_pass_bumps_and_standard_options() {
    let scenario = fixture();
    let console = server(&scenario);
    let document = api::json(console.get("/api/v1/openapi.json"));
    for path in ["/api/v1/runs", "/api/v1/start"] {
        let operation = &document["paths"][path]["post"];
        assert_eq!(operation["x-command-scopes"]["release"], "admin");
        assert_eq!(operation["x-command-scopes"]["ticket"], "run");
        let release = operation["requestBody"]["content"]["application/json"]["schema"]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|variant| variant["properties"]["command"]["const"] == "release")
            .unwrap();
        assert_eq!(release["x-scope"], "admin");
        assert_eq!(release["required"], json!(["repository", "command"]));
        let fields: std::collections::BTreeSet<_> = release["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            fields,
            std::collections::BTreeSet::from([
                "command",
                "repository",
                "version",
                "bump",
                "with_experiment",
                "email",
                "harness",
                "model",
                "effort"
            ])
        );
    }
    let admin = tokens::create(&scenario.path("home"), "owner", &["--scopes", "admin"]);
    for request in [
        json!({"command":"release", "repository":"acme/widgets", "version":"1.2.3", "bump":"patch"}),
        json!({"command":"release", "repository":"acme/widgets", "bump":"invalid"}),
        json!({"command":"release", "repository":"acme/widgets", "version":"--help"}),
        json!({"command":"release", "repository":"acme/widgets", "version":"1.2.3", "merge":true}),
        json!({"repository":"acme/widgets", "issue":7}),
    ] {
        let response = post(&console, &admin, &request);
        let expected = if request["command"] == "release" {
            422
        } else {
            403
        };
        assert_eq!(
            response.status(),
            expected,
            "{request}: {}",
            response.text().unwrap()
        );
    }
}

#[test]
fn release_start_accepts_versionless_and_pinned_passes_with_admin_scope() {
    let scenario = fixture();
    let output = Command::new("git")
        .current_dir(scenario.launch_dir())
        .args([
            "remote",
            "set-url",
            "origin",
            "https://github.com/JacobStephens2/thirdshift.git",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let mut state = scenario.gh_state();
    state["rate_limits"] = json!({"core":{"remaining":0,"reset":(chrono::Utc::now() + chrono::Duration::hours(1)).timestamp()}});
    scenario.write_gh_state(&state);
    let console = server(&scenario);
    let admin = tokens::create(&scenario.path("home"), "owner", &["--scopes", "admin"]);
    for path in ["/api/v1/start", "/api/v1/runs"] {
        for bump in [None, Some("major"), Some("minor"), Some("patch")] {
            let mut request = json!({"command":"release", "repository":"JacobStephens2/thirdshift", "with_experiment":true});
            if let Some(bump) = bump {
                request["bump"] = json!(bump);
            }
            // The request spans a whole Release Pass.
            let response = post_to(&console, path, &admin, &request);
            assert_eq!(response.status(), 200);
            let ended = response.json::<Value>().unwrap();
            assert_eq!(ended["outcome"], "skipped", "{request}: {ended}");
            assert!(
                ended["reason"].as_str().unwrap().contains("Quota wait"),
                "{ended}"
            );
        }
    }
    let cronjobs = api::json(console.get("/api/v1/cronjobs"));
    assert!(
        cronjobs["pass_starts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|pass| pass["kind"] == "Release run"),
        "{cronjobs}"
    );
}

#[test]
fn console_fix_trusts_an_app_confirmed_by_a_pickup_profile() {
    let scenario = fixture();
    scenario.issue_is(7, "CLOSED");
    scenario.origin_has_branch("app-work", "main", &["App feature"]);
    let pr = scenario.github_has_pr("app-work", "main", "OPEN");
    let mut state = scenario.gh_state();
    state["prs"][0]["author"] = json!("fleet-runner[bot]");
    state["prs"][0]["authorAssociation"] = json!("NONE");
    scenario.write_gh_state(&state);

    let console = server(&scenario);
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let request = json!({"command":"fix", "repository":"acme/widgets", "pull_request":pr});
    let cron_log = scenario.path("home/.thirdshift/logs/cron.log");
    let assert_refused = || {
        let before = fs::read_to_string(&cron_log).unwrap_or_default();
        let refused = post(&console, &token, &request);
        let status = refused.status();
        let body = refused.text().unwrap();
        assert_eq!(status, 422, "{body}");
        let log = fs::read_to_string(&cron_log).unwrap();
        let refusal = log.strip_prefix(&before).unwrap();
        assert!(
            refusal.contains("author is not a Trusted account"),
            "{refusal}"
        );
    };
    assert_refused();

    let app_profile = scenario.path("app-profile");
    let pickup = scenario.run_with_env(
        &["pickup"],
        &[
            ("GH_CONFIG_DIR", app_profile.to_str().unwrap()),
            ("FAKE_GH_LOGIN", "fleet-runner[bot]"),
        ],
    );
    assert_eq!(pickup.code, Some(0), "{}", pickup.stderr);
    let listed = scenario.run(&["trusted-apps"]);
    assert_eq!(listed.code, Some(0), "{}", listed.stderr);
    assert!(listed.stdout.contains("fleet-runner[bot]"));
    assert!(listed.stdout.contains("First seen (UTC)\tLast seen (UTC)"));

    let removed = scenario.run(&["trusted-apps", "remove", "FLEET-RUNNER[BOT]"]);
    assert_eq!(removed.code, Some(0), "{}", removed.stderr);
    assert_refused();

    let pickup = scenario.run_with_env(
        &["pickup"],
        &[
            ("GH_CONFIG_DIR", app_profile.to_str().unwrap()),
            ("FAKE_GH_LOGIN", "fleet-runner[bot]"),
        ],
    );
    assert_eq!(pickup.code, Some(0), "{}", pickup.stderr);
    let response = post(&console, &token, &request);
    let status = response.status();
    let body = response.text().unwrap();
    assert_eq!(status, 200, "{body}");
    let started: Value = serde_json::from_str(&body).unwrap();
    let name = started["name"].as_str().expect("started Fix Command");
    let _ = scenario.run(&["stop", name, "--json"]);
}

#[test]
fn targeted_fix_keeps_run_scope_csrf_and_launch_directory_checks() {
    let scenario = fixture();
    let console = server(&scenario);
    let request = json!({"command":"fix", "repository":"acme/widgets",
        "pull_request":"https://github.com/acme/widgets/pull/42"});
    for scope in ["read", "act"] {
        let token = tokens::create(&scenario.path("home"), scope, &["--scopes", scope]);
        assert_eq!(post(&console, &token, &request).status(), 403);
    }
    let client = reqwest::blocking::Client::new();
    assert_eq!(
        client
            .post(format!("{}/api/v1/runs", console.address))
            .json(&request)
            .send()
            .unwrap()
            .status(),
        403
    );
    let runner = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let unknown = json!({"command":"fix", "repository":"acme/unknown",
        "pull_request":"https://github.com/acme/unknown/pull/42"});
    assert_eq!(post(&console, &runner, &unknown).status(), 422);
    assert!(!scenario.path(RECORDS).exists());
    assert!(!scenario.path("claude-calls.json").exists());
}

#[test]
fn submission_captures_fresh_directories_instead_of_trusting_a_start_choice() {
    let scenario = fixture();
    let console = server(&scenario);
    let runner = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let options = api::json(console.get("/api/v1/start-options"));
    assert_eq!(
        options["form"]["repositories"][0]["repository"],
        "acme/widgets"
    );
    let request: Value =
        serde_json::from_str(options["passes"][0]["request"].as_str().unwrap()).unwrap();
    for change in ["crontab", "origin"] {
        if change == "crontab" {
            fs::write(scenario.path("home/crontab"), "").unwrap();
        } else {
            scenario.user_config_is(&format!(
                "launch_directories = [{}]\n[console]\nport = 0\n",
                serde_json::to_string(&scenario.launch_dir()).unwrap()
            ));
            let output = Command::new("git")
                .current_dir(scenario.launch_dir())
                .args([
                    "remote",
                    "set-url",
                    "origin",
                    "https://github.com/acme/changed.git",
                ])
                .output()
                .unwrap();
            assert!(output.status.success());
        }
        let response = post(&console, &runner, &request);
        assert_eq!(
            response.status(),
            422,
            "{change}: {}",
            response.text().unwrap()
        );
    }
    assert!(!scenario.path("claude-calls.json").exists());
}

#[test]
fn fix_row_action_keeps_other_account_commands_read_only() {
    let scenario = fixture();
    let machine = super::other_accounts::Machine::new();
    machine.setting("readable");
    let serving = machine.home("serving");
    fs::write(
        serving.join(".thirdshift/config.toml"),
        format!(
            "launch_directories = [{}]\n[console]\nport = 0\nother_accounts = 'readable'\n",
            serde_json::to_string(&scenario.launch_dir()).unwrap()
        ),
    )
    .unwrap();
    let foreign = machine.home("conductor");
    for (home, number) in [(&serving, 1), (&foreign, 7)] {
        let pull_request = format!("https://github.com/acme/widgets/pull/{}", number + 10);
        let mut ready = record(home, number, Some("ready for review"), 0);
        ready["issue"] = Value::Null;
        ready["kind"] = json!("Review run");
        ready["pull_request"] = json!(pull_request);
        write_record(home, number, &ready);
        fs::write(
            home.join(".thirdshift/logs/github-inbox.json"),
            json!({
                "version":1, "subjects":{(pull_request):{
                    "state":"Open", "ci":"red", "mergeable":"mergeable"
                }}
            })
            .to_string(),
        )
        .unwrap();
    }
    let console = Console::start_command({
        let mut command = machine.command();
        command.args(["console", "--no-sign-in"]);
        command
    });
    let html = console.get("/").text().unwrap();
    let rows = scraper::Html::parse_document(&html);
    let selector = scraper::Selector::parse(".command").unwrap();
    let mut checked = 0;
    for row in rows.select(&selector) {
        let foreign = row.html().contains("account-tag");
        assert_eq!(
            row.html().contains(">Start Fix run</button>"),
            !foreign,
            "{}",
            row.html()
        );
        checked += 1;
    }
    assert_eq!(checked, 2, "{html}");
}

#[test]
fn api_checks_the_same_named_process_as_the_cli() {
    let scenario = fixture();
    let directory = scenario.path("home/.thirdshift/processes");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("inspect.v1.toml"), "version = 1\ndescription = \"Inspect\"\n[[steps]]\nname = \"inspect\"\ncommand = \"printf inspected\"\n").unwrap();
    let expected = scenario.run(&["process", "check", "inspect.v1"]);
    assert_eq!(expected.code, Some(0), "{}", expected.stderr);
    let runner = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = Console::start_command(scenario.command(&["console", "--no-sign-in"]));
    let response = reqwest::blocking::Client::new()
        .post(format!("{}/api/v1/processes/check", console.address))
        .bearer_auth(runner)
        .json(&json!({"repository":"acme/widgets","name":"inspect.v1"}))
        .send()
        .unwrap();
    assert_eq!(api::json(response), json!(expected.stdout));
}

#[test]
fn api_checks_a_custom_runner_with_the_cli_report() {
    let scenario = fixture();
    let directory = scenario.path("home/.thirdshift/runners");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("runner.py"), "print('runner')\n").unwrap();
    let manifest = directory.join("fixture.toml");
    fs::write(
        &manifest,
        "command = [\"python3\", \"{runner_dir}/runner.py\"]\n[files]\n\"runner.py\" = \"runner.py\"\n",
    )
    .unwrap();
    let runner = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let reader = tokens::create(&scenario.path("home"), "reader", &[]);
    let console = Console::start_command(scenario.command(&["console", "--no-sign-in"]));
    let client = reqwest::blocking::Client::new();
    let post = |token: &str, body: Value| {
        client
            .post(format!("{}/api/v1/evals/check-runner", console.address))
            .bearer_auth(token)
            .json(&body)
            .send()
            .unwrap()
    };
    for (manifest_text, code) in [
        (None, Some(0)),
        (Some("\"missing.py\" = \"missing.py\"\n"), Some(1)),
    ] {
        if let Some(text) = manifest_text {
            let current = fs::read_to_string(&manifest).unwrap();
            fs::write(&manifest, current + text).unwrap();
        }
        let expected = scenario.run(&["evals", "check-runner", "fixture", "--json"]);
        assert_eq!(expected.code, code, "{}", expected.stderr);
        let expected: Value = serde_json::from_str(&expected.stdout).unwrap();
        assert_eq!(
            api::json(post(&runner, json!({"runner":"fixture"}))),
            expected
        );
    }
    assert_eq!(post(&reader, json!({"runner":"fixture"})).status(), 403);
    for (body, evidence) in [
        (json!({"runner":"fixture.toml"}), "CLI-only"),
        (
            json!({"runner":"fixture","suite":"process"}),
            "both --suite and --task",
        ),
        (
            json!({"runner":"fixture","suite":"process","task":"absent"}),
            "suites/process/suite.toml",
        ),
    ] {
        let refused = post(&runner, body.clone());
        assert_eq!(refused.status(), 422, "{body}");
        let message = refused.json::<Value>().unwrap()["error"].to_string();
        assert!(message.contains(evidence), "{body}: {message}");
    }
}

/// A `run` token cannot make the Console read a caller-chosen local `.toml`
/// file and echo its text back in a manifest problem (ADR 0026).
#[test]
fn api_check_runner_does_not_read_caller_selected_files() {
    let scenario = fixture();
    let secret = "dummy-check-runner-secret-6d1f";
    let private = scenario.path("home/private");
    fs::create_dir_all(&private).unwrap();
    let file = private.join("tool.toml");
    fs::write(&file, format!("api_key = \"{secret}\"\n")).unwrap();
    let runner = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = Console::start_command(scenario.command(&["console", "--no-sign-in"]));
    let response = reqwest::blocking::Client::new()
        .post(format!("{}/api/v1/evals/check-runner", console.address))
        .bearer_auth(&runner)
        .json(&json!({"runner": file.to_str().unwrap()}))
        .send()
        .unwrap();
    let status = response.status();
    let body = response.text().unwrap();
    assert!(!body.contains(secret), "{status}: {body}");
    assert_eq!(status, 422, "{body}");
}

#[test]
fn api_test_email_uses_the_cli_sender_and_is_audited() {
    let scenario = fixture();
    let resend = support::resend::ResendStandIn::replying(200, r#"{"id":"test-email"}"#);
    let admin = tokens::create(&scenario.path("home"), "owner", &["--scopes", "admin"]);
    let mut command = scenario.command(&["console", "--no-sign-in"]);
    command
        .env("RESEND_API_KEY", "re_test_123")
        .env("THIRDSHIFT_RESEND_URL", resend.url());
    let console = Console::start_command(command);
    let response = reqwest::blocking::Client::new()
        .post(format!("{}/api/v1/email-test", console.address))
        .bearer_auth(admin)
        .json(&json!({"address":"me@example.com"}))
        .send()
        .unwrap();
    assert_eq!(
        api::json(response),
        json!("accepted by Resend; check your inbox")
    );
    let requests = resend.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].body["to"], "me@example.com");
    assert_eq!(
        requests[0].authorization.as_deref(),
        Some("Bearer re_test_123")
    );
    let log = api::cli(&scenario.path("home"), &["console", "log", "--json"]);
    assert!(
        log.as_array()
            .unwrap()
            .iter()
            .any(|event| event["event"] == "api-call"
                && event["email"] == "owner"
                && event["endpoint"] == "/api/v1/email-test"
                && event["outcome"] == 200)
    );
}

#[test]
fn api_repeated_completed_experiment_is_successful() {
    use sha2::{Digest, Sha256};
    #[derive(serde::Serialize)]
    struct ArmFixture<'a> {
        commit: &'a str,
        harness: &'a str,
        model: Option<String>,
        effort: Option<String>,
    }
    let scenario = fixture();
    let output = Command::new("git")
        .current_dir(scenario.launch_dir())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let commit = String::from_utf8(output.stdout).unwrap();
    let commit = commit.trim();
    let baseline = ArmFixture {
        commit,
        harness: "claude",
        model: None,
        effort: None,
    };
    let candidate = ArmFixture {
        commit,
        harness: "codex",
        model: None,
        effort: None,
    };
    let id = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(&baseline, &candidate, ["code-review"])).unwrap())
    );
    let suite = scenario.path("home/.thirdshift/evals/suites/code-review");
    fs::create_dir_all(&suite).unwrap();
    fs::write(suite.join("suite.toml"), "format = 1\ntrials_per_arm = 1\n[dependencies]\nfactory_skills = []\nsession_prompts = []\nharness_defaults = []\nmodel_defaults = []\neffort_defaults = []\n").unwrap();
    let directory = scenario.path(&format!("home/.thirdshift/evals/experiments/{id}"));
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("started"), "").unwrap();
    fs::write(directory.join("experiment.json"), serde_json::to_vec(&json!({
        "format": 1, "id": id, "state": "completed", "created_at": "2026-10-24T10:00:00Z",
        "baseline": baseline, "candidate": candidate, "suites": ["code-review"], "prepared": null,
        "bar": {"margin": -0.1, "credible_level": 0.95, "prior": 1.0, "seed": 0, "draws": 100,
            "trials_per_task": {"code-review": 1}, "timeout_seconds": 1800,
            "void_rules": {"retries": 2, "causes": ["memory_cap"]}}, "tasks": []
    })).unwrap()).unwrap();
    let output = scenario.run(&[
        "experiment",
        "HEAD",
        "--baseline",
        "HEAD",
        "--baseline-harness",
        "claude",
        "--candidate-harness",
        "codex",
        "--suite",
        "code-review",
        "--pass-level",
        "0.95",
        "--fail-level",
        "0.95",
        "--draws",
        "100",
        "--json",
    ]);
    assert_eq!(output.code, Some(0), "{}", output.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&output.stdout).unwrap()["state"],
        "completed"
    );
    let runner = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = Console::start_command(scenario.command(&["console", "--no-sign-in"]));
    let response = post(
        &console,
        &runner,
        &json!({
            "repository":"acme/widgets", "command":"experiment", "experiment": {
                "candidate":"HEAD", "baseline":"HEAD", "baseline_harness":"claude", "candidate_harness":"codex",
                "suite":["code-review"], "pass_level":0.95, "fail_level":0.95, "draws":100, "no_wait":true
            }
        }),
    );
    assert_eq!(response.status(), 200, "{}", response.text().unwrap());
}

#[test]
fn api_experiment_release_skip_and_repository_verification_use_known_launch_directories() {
    let scenario = fixture();
    let runner = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let reader = tokens::create(&scenario.path("home"), "reader", &[]);
    let console = Console::start_command(scenario.command(&["console", "--no-sign-in"]));
    let result = api::json(post(
        &console,
        &runner,
        &json!({"repository":"acme/widgets", "command":"experiment", "experiment":{"candidate":"HEAD", "baseline":"HEAD", "release":true}}),
    ));
    assert_eq!(result["outcome"], "skipped");
    assert!(
        result["reason"]
            .as_str()
            .unwrap()
            .contains("no Eval suite touched")
    );
    let invalid = post(
        &console,
        &runner,
        &json!({"repository":"acme/widgets", "command":"experiment", "experiment":{"file":"/etc/passwd"}}),
    );
    assert_eq!(invalid.status(), 422);
    assert!(
        invalid
            .text()
            .unwrap()
            .contains("unknown Experiment option")
    );
    let base = Command::new("git")
        .current_dir(scenario.launch_dir())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(base.status.success());
    let base = String::from_utf8(base.stdout).unwrap();
    let client = reqwest::blocking::Client::new();
    let verify = |repository| {
        client
            .post(format!("{}/api/v1/evals/verify", console.address))
            .bearer_auth(&reader)
            .json(&json!({"repository":repository,"base":base.trim()}))
            .send()
            .unwrap()
    };
    assert_eq!(api::json(verify("acme/widgets")), json!({"safe":true}));
    assert_eq!(verify("/etc").status(), 422);
}

pub(super) fn fixture() -> support::Scenario {
    let scenario = support::Scenario::new();
    scenario.user_config_is("[console]\nport = 0\n");
    support::write_executable(
        &scenario.path("bin/crontab"),
        "#!/bin/sh\ncat \"$HOME/crontab\"\n",
    );
    fs::write(
        scenario.path("home/crontab"),
        format!(
            "*/5 * * * * cd '{}' && thirdshift pickup >> ~/.thirdshift/logs/cron.log 2>&1\n",
            scenario.launch_dir().display()
        ),
    )
    .unwrap();
    scenario
}

#[test]
fn fleet_cli_start_uses_the_tokens_holder_and_the_owners_launch_directory() {
    let scenario = fixture();
    scenario.agent_waits_for_release(&format!(
        "touch '{}'\nexit 1\n",
        scenario.path("completed").display()
    ));
    let _release = Release(&scenario);
    let owner = server(&scenario);
    let token = tokens::create(&scenario.path("home"), "cli-caller", &["--scopes", "run"]);
    let caller = support::Scenario::new();
    caller.user_config_is("");
    let paired = super::fleet::add(&caller.path("home"), "owner", &owner.address, &token);
    assert!(paired.status.success(), "{paired:?}");
    let options = caller.run(&["start", "--options", "--json", "--machine", "owner"]);
    assert_eq!(options.code, Some(0), "{}", options.stderr);
    let options: Value = serde_json::from_str(&options.stdout).unwrap();
    assert_eq!(
        options["form"]["repositories"][0]["repository"],
        "acme/widgets"
    );
    let started = caller.run(&[
        "start",
        "acme/widgets",
        "7",
        "no-email",
        "no-merge",
        "--machine",
        "owner",
    ]);
    assert_eq!(started.code, Some(0), "{}", started.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&started.stdout).unwrap()["name"],
        "acme/widgets#7"
    );
    wait_for(&scenario.path("started"));
    assert_eq!(
        scenario.command_record(RECORDS)["started_by"]["who"],
        "token cli-caller"
    );
    assert!(!caller.path(RECORDS).exists());
}

#[test]
fn launch_directories_api_and_cli_agree_on_cron_repositories() {
    let scenario = fixture();
    let output = scenario.run(&["launch-directories", "--json"]);
    assert_eq!(output.code, Some(0), "{}", output.stderr);
    let expected = json!({"directories": [{
        "repository": "acme/widgets", "path": scenario.launch_dir()
    }]});
    assert_eq!(
        serde_json::from_str::<Value>(&output.stdout).unwrap(),
        expected
    );
    let console = Console::start_command(scenario.command(&["console", "--no-sign-in"]));
    assert_eq!(
        api::json(console.get("/api/v1/launch-directories")),
        expected
    );
}

#[test]
fn launch_directories_understand_adjacent_shell_operators() {
    let scenario = fixture();
    let expected = json!({"directories": [{
        "repository": "acme/widgets", "path": scenario.launch_dir()
    }]});
    for separator in ["&& thirdshift", "&&thirdshift"] {
        fs::write(
            scenario.path("home/crontab"),
            format!(
                "*/5 * * * * cd '{}'{} pickup\n",
                scenario.launch_dir().display(),
                separator
            ),
        )
        .unwrap();
        let output = scenario.run(&["launch-directories", "--json"]);
        assert_eq!(output.code, Some(0), "{}", output.stderr);
        assert_eq!(
            serde_json::from_str::<Value>(&output.stdout).unwrap(),
            expected
        );
    }
}

#[test]
fn launch_directories_include_literal_env_wrapped_cron_commands() {
    let scenario = fixture();
    let expected = json!({"directories": [{
        "repository": "acme/widgets", "path": scenario.launch_dir()
    }]});
    for launcher in [
        "env NO_COLOR=1 thirdshift",
        "/usr/bin/env NO_COLOR=1 thirdshift",
    ] {
        fs::write(
            scenario.path("home/crontab"),
            format!(
                "*/5 * * * * cd '{}' && {launcher} pickup\n",
                scenario.launch_dir().display()
            ),
        )
        .unwrap();
        let output = scenario.run(&["launch-directories", "--json"]);
        assert_eq!(output.code, Some(0), "{}", output.stderr);
        assert_eq!(
            serde_json::from_str::<Value>(&output.stdout).unwrap(),
            expected,
            "{launcher}"
        );
    }
}

#[test]
fn launch_directories_merge_user_config_and_never_evaluate_cron_text() {
    let scenario = fixture();
    std::os::unix::fs::symlink(scenario.launch_dir(), scenario.path("home/repo")).unwrap();
    scenario.user_config_is("launch_directories = [\"~/repo\"]\n[console]\nport = 0\n");
    fs::write(
        scenario.path("home/crontab"),
        format!(
            "*/5 * * * * cd '{}' && thirdshift pickup\n\
         */5 * * * * cd $(touch {}/executed) && thirdshift pickup\n",
            scenario.launch_dir().display(),
            scenario.path("").display()
        ),
    )
    .unwrap();
    let expected = json!({"directories": [{
        "repository": "acme/widgets", "path": scenario.launch_dir()
    }]});
    for cron in [true, false] {
        if !cron {
            fs::write(scenario.path("home/crontab"), "").unwrap();
        }
        let output = scenario.run(&["launch-directories", "--json"]);
        assert_eq!(output.code, Some(0), "{}", output.stderr);
        assert_eq!(
            serde_json::from_str::<Value>(&output.stdout).unwrap(),
            expected
        );
    }
    assert!(!scenario.path("executed").exists());
}

pub(super) fn server(scenario: &support::Scenario) -> Console {
    let shell = scenario.path("login-shell");
    support::write_executable(
        &shell,
        "#!/bin/sh\n[ \"$1\" = -l ] || exit 91\nshift\n. \"$HOME/.profile\"\nexec /bin/sh \"$@\"\n",
    );
    fs::write(
        scenario.path("home/.profile"),
        "export LOGIN_MARKER=from-profile\n",
    )
    .unwrap();
    let mut command = scenario.command(&["console", "--no-sign-in"]);
    command.env("SHELL", shell);
    Console::start_command(command)
}

fn post(console: &Console, token: &str, body: &Value) -> reqwest::blocking::Response {
    post_to(console, "/api/v1/runs", token, body)
}

fn post_to(
    console: &Console,
    path: &str,
    token: &str,
    body: &Value,
) -> reqwest::blocking::Response {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(45))
        .build()
        .unwrap()
        .post(format!("{}{path}", console.address))
        .bearer_auth(token)
        .json(body)
        .send()
        .unwrap()
}

struct Release<'a>(&'a support::Scenario);
impl Drop for Release<'_> {
    fn drop(&mut self) {
        fs::write(self.0.path("release"), "").unwrap();
        if self.0.path("started").exists() {
            wait_for(&self.0.path("completed"));
        }
        if self.0.path(RECORDS).exists() {
            let _ = self.0.run(&["stop", "acme/widgets#7", "--json"]);
        }
    }
}

pub(super) fn wait_for(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "never appeared: {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn run_token_starts_an_attributed_ticket_that_survives_console_restart() {
    let scenario = fixture();
    fs::write(
        scenario.path("home/crontab"),
        format!(
            "*/5 * * * * cd '{}' && thirdshift pickup 2>&1\n",
            scenario.launch_dir().display()
        ),
    )
    .unwrap();
    // The CLI checks an explicitly named Model before it records the Command.
    scenario.agent_does_in_session(1, "exit 0\n");
    scenario.agent_waits_for_release(&format!(
        "test \"$LOGIN_MARKER\" = from-profile\necho detached-completed > '{}'\nexit 1\n",
        scenario.path("completed").display()
    ));
    let _release = Release(&scenario);
    let token = tokens::create(&scenario.path("home"), "laptop", &["--scopes", "run"]);
    let console = server(&scenario);
    let response = post(
        &console,
        &token,
        &json!({
            "repository":"acme/widgets", "issue":7, "merge":false,
            "email":{"mode":"never"}, "base_fix":false,
            "harness":"claude", "model":"opus", "effort":"high",
            "security_review":false, "security_fix":false
        }),
    );
    let response_status = response.status();
    let response_body = response.text().unwrap();
    assert_eq!(
        response_status,
        200,
        "{response_body}\ncron: {}\nrecords: {}",
        fs::read_to_string(scenario.path("home/.thirdshift/logs/cron.log")).unwrap_or_default(),
        if scenario.path(RECORDS).exists() {
            scenario.command_record(RECORDS).to_string()
        } else {
            "none".into()
        }
    );
    let response: Value = serde_json::from_str(&response_body).unwrap();
    assert_eq!(response, json!({"version":1,"name":"acme/widgets#7"}));
    let record = scenario.command_record(RECORDS);
    assert_eq!(record["started_by"]["who"], "token laptop");
    assert_eq!(record["model"], "opus");
    assert_eq!(record["effort"], "high");
    let pid = record["process_id"].as_u64().unwrap() as libc::pid_t;
    // SAFETY: getsid only reads the session ID of this fixture's process.
    assert_eq!(unsafe { libc::getsid(pid) }, pid);
    wait_for(&scenario.path("started"));
    let activity =
        fs::read_to_string(scenario.path("home/.thirdshift/logs/acme/widgets/activity.log"))
            .unwrap();
    assert!(
        activity.contains("from the Console by token laptop"),
        "{activity}"
    );
    drop(console);
    let restarted = server(&scenario);
    let status = api::json(restarted.get("/api/v1/status"));
    assert_eq!(status["active_runs"], 1, "{status}");
    fs::write(scenario.path("release"), "").unwrap();
    wait_for(&scenario.path("completed"));
    let events = api::cli(&scenario.path("home"), &["console", "log", "--json"]);
    assert!(
        events
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event"] == "api-call"
                && event["email"] == "laptop"
                && event["endpoint"] == "/api/v1/runs"
                && event["outcome"] == 200)
    );
    assert!(
        fs::read_to_string(scenario.path("home/.thirdshift/logs/cron.log"))
            .unwrap()
            .contains("starting on")
    );
}

#[test]
fn api_start_returns_the_record_for_case_insensitive_issue_inputs() {
    for (repository, issue) in [
        ("ACME/WIDGETS", json!(7)),
        (
            "acme/widgets",
            json!("https://github.com/ACME/WIDGETS/issues/7"),
        ),
    ] {
        let scenario = fixture();
        scenario.agent_does("exit 1\n");
        let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
        let console = server(&scenario);
        let response = post(
            &console,
            &token,
            &json!({"repository":repository, "issue":issue}),
        );
        let status = response.status();
        let body: Value = response.json().unwrap();
        assert_eq!(status, 200, "{repository}, {issue}: {body}");
        assert_eq!(body, json!({"version":1,"name":"ACME/WIDGETS#7"}));
        let shown = scenario.run(&["show", "ACME/WIDGETS#7", "--json"]);
        assert_eq!(shown.code, Some(0), "{}", shown.stderr);
        let _ = scenario.run(&["stop", "ACME/WIDGETS#7", "--json"]);
    }
}

#[test]
fn api_start_returns_mixed_case_pull_request_record() {
    for kind in ["review", "process"] {
        let scenario = fixture();
        scenario.agent_does("exit 1\n");
        scenario.origin_has_branch("colleague", "main", &["Colleague feature"]);
        let url = scenario
            .github_has_pr("colleague", "main", "OPEN")
            .replace("/acme/widgets/", "/ACME/WIDGETS/");
        let mut body = json!({"repository":"acme/widgets", "command":kind, "pull_request":url});
        if kind == "review" {
            body["recommend_only"] = json!(true);
        } else {
            let directory = scenario.path("home/.thirdshift/processes");
            fs::create_dir_all(&directory).unwrap();
            fs::write(directory.join("inspect.toml"), "version = 1\ndescription = \"Inspect\"\n[worktrees.review]\nkind = \"pull-request\"\n[[steps]]\nname = \"inspect\"\nskill = \"code-review\"\nworktree = \"review\"\n").unwrap();
            body["name"] = json!("inspect");
        }
        let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
        let console = server(&scenario);
        let response = post(&console, &token, &body);
        let status = response.status();
        let response: Value = response.json().unwrap();
        assert_eq!(status, 200, "{kind}: {response}");
        let name = response["name"].as_str().expect("started Command name");
        let shown = scenario.run(&["show", name, "--json"]);
        assert_eq!(shown.code, Some(0), "{kind}: {}", shown.stderr);
        let _ = scenario.run(&["stop", name, "--json"]);
    }
}

#[test]
fn api_review_start_returns_record_with_differently_cased_pr_url() {
    let scenario = fixture();
    scenario.agent_does("exit 1\n");
    scenario.origin_has_branch("colleague", "main", &["Colleague feature"]);
    let pr = scenario
        .github_has_pr("colleague", "main", "OPEN")
        .replace("/acme/widgets/", "/ACME/WIDGETS/");
    let runner = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = server(&scenario);
    let response = post(
        &console,
        &runner,
        &json!({
            "repository":"acme/widgets", "command":"review",
            "pull_request":pr, "recommend_only":true, "email":{"mode":"never"}
        }),
    );
    let status = response.status();
    let body = response.text().unwrap();
    assert_eq!(status, 200, "{body}");
    let started: Value = serde_json::from_str(&body).unwrap();
    assert!(started["name"].is_string(), "{started}");
    let _ = scenario.run(&["stop", started["name"].as_str().unwrap(), "--json"]);
}

#[test]
fn only_run_scope_can_start_and_unknown_repositories_start_nothing() {
    let scenario = fixture();
    let console = server(&scenario);
    for scope in ["read", "act"] {
        let token = tokens::create(&scenario.path("home"), scope, &["--scopes", scope]);
        let response = post(
            &console,
            &token,
            &json!({"repository":"acme/widgets","issue":7}),
        );
        assert_eq!(response.status(), 403);
        assert!(
            response.json::<Value>().unwrap()["error"]
                .as_str()
                .unwrap()
                .contains("run")
        );
    }
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    for body in [
        json!({"repository":"acme/outside","issue":7}),
        json!({"repository":"acme/widgets","issue":"https://github.com/acme/outside/issues/7"}),
        json!({"repository":"acme/widgets","issue":0}),
        json!({"repository":"acme/widgets","issue":7,"harness":"unknown"}),
        json!({"repository":"acme/widgets","issue":7,"path":"/tmp"}),
    ] {
        let response = post(&console, &token, &body);
        assert_eq!(
            response.status(),
            422,
            "{body}: {}",
            response.text().unwrap()
        );
    }
    assert!(!scenario.path(RECORDS).exists());
    assert!(!scenario.path("claude-calls.json").exists());
    let events = api::cli(&scenario.path("home"), &["console", "log", "--json"]);
    assert_eq!(
        events
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["event"] == "api-call")
            .count(),
        7
    );
}

#[test]
fn api_start_appends_to_the_repository_cron_log() {
    let scenario = fixture();
    let log = scenario.path("home/scheduled-output.log");
    fs::write(&log, "existing cron output\n").unwrap();
    fs::write(
        scenario.path("home/crontab"),
        format!(
            "*/5 * * * * cd '{}' && thirdshift pickup >>'{}' 2>&1\n",
            scenario.launch_dir().display(),
            log.display()
        ),
    )
    .unwrap();
    scenario.agent_does("exit 1\n");
    let _release = Release(&scenario);
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = server(&scenario);
    assert_eq!(
        post(
            &console,
            &token,
            &json!({"repository":"acme/widgets","issue":7})
        )
        .status(),
        200
    );
    let output = fs::read_to_string(log).unwrap();
    assert!(output.starts_with("existing cron output\n"));
    assert!(
        output.contains("starting on https://github.com/acme/widgets/issues/7"),
        "{output}"
    );
}

#[test]
fn issue_with_subissues_starts_a_spec_and_names_person_and_machine() {
    let scenario = fixture();
    scenario.user_config_is("[console]\nport = 0\nallowed_emails = [\"owner@example.test\"]\n");
    scenario.spec_has_tickets(7, &[(8, &[])]);
    scenario.agent_waits_for_release(&format!(
        "touch '{}'\nexit 1\n",
        scenario.path("completed").display()
    ));
    let _release = Release(&scenario);
    let token = tokens::create(
        &scenario.path("home"),
        "office-console",
        &["--scopes", "run"],
    );
    let console = server(&scenario);
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(45))
        .build()
        .unwrap()
        .post(format!("{}/api/v1/runs", console.address))
        .bearer_auth(token)
        .header("X-Thirdshift-Person", "owner@example.test")
        .json(&json!({"repository":"ACME/WIDGETS","issue":scenario.issue_url(7)}))
        .send()
        .unwrap();
    assert_eq!(api::json(response)["name"], "acme/widgets#7");
    wait_for(&scenario.path("started"));
    let record = scenario.command_record(RECORDS);
    assert_eq!(record["kind"], "Spec run");
    assert_eq!(record["started_by"]["who"], "owner@example.test");
    assert_eq!(record["started_by"]["console_holder"], "office-console");
    let activity =
        fs::read_to_string(scenario.path("home/.thirdshift/logs/acme/widgets/activity.log"))
            .unwrap();
    assert!(
        activity.contains("by owner@example.test from the Console on office-console"),
        "{activity}"
    );
}

#[test]
fn api_ticket_still_runs_when_the_repository_is_at_its_command_limit() {
    let scenario = fixture();
    scenario.issue_is(8, "OPEN");
    scenario.agent_waits_for_release(&format!(
        "touch '{}'\nexit 1\n",
        scenario.path("completed").display()
    ));
    let held = HeldFixture {
        run: Some(scenario.run_until(&[&scenario.issue_url(8)], &[], "started")),
        release: scenario.path("release"),
    };
    let _release = Release(&scenario);
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = server(&scenario);
    assert_eq!(
        api::json(post(
            &console,
            &token,
            &json!({"repository":"acme/widgets","issue":"7"})
        ))["name"],
        "acme/widgets#7"
    );
    let status = api::json(console.get("/api/v1/status"));
    assert_eq!(status["active_runs"], 2, "{status}");
    drop(held);
}

#[test]
fn api_pickup_at_the_command_limit_returns_crons_skip_and_activity() {
    let scenario = fixture();
    scenario.agent_waits_for_release("exit 1\n");
    let held = HeldFixture {
        run: Some(scenario.run_until(&[&scenario.issue_url(7)], &[], "started")),
        release: scenario.path("release"),
    };
    let cli = scenario.run(&["pickup"]);
    assert_eq!(cli.code, Some(0), "{}", cli.stderr);
    let activity_path = scenario.path("home/.thirdshift/logs/acme/widgets/activity.log");
    let cron_activity = fs::read_to_string(&activity_path).unwrap();
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = server(&scenario);
    let response = api::json(post(
        &console,
        &token,
        &json!({"repository":"acme/widgets","command":"pickup"}),
    ));
    assert_eq!(
        response,
        json!({"version":1,"outcome":"skipped", "reason":
        "at the Command limit on acme/widgets: 1 Command is running, pass.command_limit is 1"})
    );
    // The shared skip suppression also keeps the API from adding a duplicate.
    assert_eq!(fs::read_to_string(&activity_path).unwrap(), cron_activity);
    let events = api::cli(&scenario.path("home"), &["console", "log", "--json"]);
    assert!(
        events
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event"] == "api-call"
                && event["email"] == "runner"
                && event["outcome"] == 200)
    );
    drop(held);
}

#[test]
fn api_starts_other_commands_with_cli_options_and_requester() {
    for kind in [
        "architect",
        "review",
        "fix",
        "process",
        "skill",
        "score",
        "triage",
        "secure",
    ] {
        let scenario = fixture();
        scenario.agent_does("exit 1\n");
        let mut body = json!({"repository":"acme/widgets","command":kind});
        match kind {
            "architect" => {
                body["focus"] = json!("the session module");
                body["base"] = json!("main");
                body["plan_only"] = json!(true);
            }
            "review" | "fix" => {
                scenario.origin_has_branch("colleague", "main", &["Colleague feature"]);
                body["pull_request"] = json!(scenario.github_has_pr("colleague", "main", "OPEN"));
                if kind == "review" {
                    body["recommend_only"] = json!(true);
                }
            }
            "process" => {
                let directory = scenario.path("home/.thirdshift/processes");
                fs::create_dir_all(&directory).unwrap();
                fs::write(
                    directory.join("inspect.toml"),
                    "version = 1\ndescription = \"Inspect the issue\"\n[[steps]]\nname = \"inspect\"\nskill = \"code-review\"\n",
                )
                .unwrap();
                body["name"] = json!("inspect");
                body["issue"] = json!(7);
            }
            "skill" => {
                body["name"] = json!("to-spec");
                body["issue"] = json!(7);
            }
            "triage" => {
                body["report"] = json!("Canary fails when the cache is empty.\nInvestigate.");
                body["read_machine"] = json!(false);
                body["recommend_only"] = json!(true);
            }
            _ => {}
        }
        let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
        let console = server(&scenario);
        let response = post(&console, &token, &body);
        let status = response.status();
        let response: Value = response.json().unwrap();
        assert_eq!(
            status,
            200,
            "{kind}: {response}\n{}",
            fs::read_to_string(scenario.path("home/.thirdshift/logs/cron.log")).unwrap_or_default()
        );
        if kind == "skill" {
            let pid = response["process_id"].as_u64().unwrap() as libc::pid_t;
            let deadline = Instant::now() + Duration::from_secs(30);
            // SAFETY: signal zero only observes this fixture's exact child.
            while unsafe { libc::kill(pid, 0) } == 0 {
                assert!(Instant::now() < deadline, "skill process {pid} did not end");
                std::thread::sleep(Duration::from_millis(25));
            }
        } else {
            let name = response["name"].as_str().unwrap();
            let shown = scenario.run(&["show", name, "--json"]);
            assert_eq!(shown.code, Some(0), "{kind}: {}", shown.stderr);
            assert!(
                shown.stdout.contains("token runner"),
                "{kind}: {}",
                shown.stdout
            );
            let _ = scenario.run(&["stop", name, "--json"]);
        }
        let repository = if kind == "score" {
            "JacobStephens2/thirdshift"
        } else {
            "acme/widgets"
        };
        let activity = fs::read_to_string(
            scenario.path(&format!("home/.thirdshift/logs/{repository}/activity.log")),
        )
        .unwrap();
        assert!(
            activity.contains("from the Console by token runner"),
            "{kind}: {activity}"
        );
    }
}

#[test]
fn api_rejects_paths_and_options_its_cli_twin_cannot_take_before_spawning() {
    let scenario = fixture();
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = server(&scenario);
    support::write_executable(
        &scenario.path("login-shell"),
        &format!(
            "#!/bin/sh\ntouch '{}'\nexit 92\n",
            scenario.path("spawned").display()
        ),
    );
    for options in [
        json!({"command":"triage","file":"/etc/passwd"}),
        json!({"command":"triage","report":"text","path":"/etc/passwd"}),
        json!({"command":"triage","report":"  "}),
        json!({"command":"triage","report":"text","merge":true}),
        json!({"command":"triage","report":"text","arguments":["--file","/etc/passwd"]}),
        json!({"command":"architect","plan_only":true,"merge":false}),
        json!({"command":"architect","focus":"merge"}),
        json!({"command":"secure","order":"highest-first"}),
        json!({"command":"pickup","focus":"area"}),
        json!({"command":"review","author":"--merge"}),
        json!({"command":"review","pull_request":"https://github.com/acme/other/pull/1"}),
        json!({"command":"review","author":"jacob","merge":true}),
        json!({"command":"fix","pull_request":"https://github.com/acme/other/pull/1"}),
        json!({"command":"fix","pull_request":"https://github.com/acme/widgets/pull/1","base":"main"}),
        json!({"command":"fix","pull_request":"https://github.com/acme/widgets/pull/1","author":"jacob"}),
        json!({"command":"fix","pull_request":"https://github.com/acme/widgets/pull/1","behind":0}),
        json!({"command":"pickup","behind":0}),
        json!({"command":"fix","author":"--merge"}),
        json!({"command":"fix","parallel":2}),
        json!({"command":"fix","security_review":false}),
        json!({"command":"fix","security_fix":false}),
        json!({"command":"fix","security_close":false}),
        json!({"command":"process","name":"list"}),
        json!({"command":"process","name":"inspect","issue":7,"pull_request":"https://github.com/acme/widgets/pull/1"}),
        json!({"command":"skill","name":"to-spec","model":"opus"}),
        json!({"command":"score","email":{"mode":"never"}}),
        json!({"command":"score","report":"text"}),
    ] {
        let mut body = options;
        body["repository"] = json!("acme/widgets");
        let response = post(&console, &token, &body);
        assert_eq!(
            response.status(),
            422,
            "{body}: {}",
            response.text().unwrap()
        );
        assert!(
            !scenario.path("spawned").exists(),
            "{body} started a process"
        );
    }
}

#[test]
fn api_triage_delivers_report_text_verbatim_to_the_harness() {
    let scenario = fixture();
    scenario.use_triage_sandbox_fallback();
    scenario.agent_does(&format!(
        "touch '{}'\nexit 1\n",
        scenario.path("completed").display()
    ));
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = server(&scenario);
    let report = "Report with 'quotes', $(touch /tmp/must-not-run) and\nnewlines.";
    let response = api::json(post(
        &console,
        &token,
        &json!({
            "repository":"acme/widgets","command":"triage","report":report,
            "read_machine":false,"recommend_only":true,"email":{"mode":"never"}
        }),
    ));
    wait_for(&scenario.path("completed"));
    let _ = scenario.run(&["stop", response["name"].as_str().unwrap(), "--json"]);
    let calls = scenario.claude_calls();
    let encoded_report = serde_json::to_string(report).unwrap();
    assert!(
        calls.iter().any(|call| call["prompt"]
            .as_str()
            .is_some_and(|prompt| prompt.contains(&encoded_report))),
        "the Harness did not receive the complete JSON-quoted Report"
    );
}

#[test]
fn api_passes_return_quiet_skips_and_review_by_author_uses_the_cli_gate() {
    let scenario = fixture();
    scenario.user_config_is("[console]\nport = 0\n[activity]\nquiet_skips = true\n");
    scenario.agent_waits_for_release("exit 1\n");
    let held = HeldFixture {
        run: Some(scenario.run_until(&[&scenario.issue_url(7)], &[], "started")),
        release: scenario.path("release"),
    };
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = server(&scenario);
    for kind in ["pickup", "architect", "secure", "review", "fix"] {
        let mut body = json!({"repository":"acme/widgets","command":kind});
        if kind == "review" {
            body["author"] = json!("colleague");
        }
        for _ in 0..2 {
            let response = api::json(post(&console, &token, &body));
            assert_eq!(response["outcome"], "skipped", "{kind}: {response}");
            assert_eq!(
                response["reason"],
                "at the Command limit on acme/widgets: 1 Command is running, pass.command_limit is 1"
            );
        }
    }
    drop(held);
}

#[test]
fn api_options_reach_each_cli_parser_as_literal_words() {
    for kind in [
        "architect",
        "pickup",
        "secure",
        "review",
        "fix",
        "process",
        "triage",
    ] {
        let scenario = fixture();
        scenario.agent_does("exit 1\n");
        scenario.agent_does_in_session(1, "exit 0\n");
        let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
        let console = server(&scenario);
        // Observe the login-shell seam, then execute the real CLI parser.
        support::write_executable(
            &scenario.path("login-shell"),
            &format!(
                "#!/usr/bin/python3\nimport json, os, sys\nwith open({:?}, 'w') as out: json.dump(sys.argv[7:], out)\nos.execv('/bin/sh', ['/bin/sh'] + sys.argv[2:])\n",
                scenario.path("cli-words.json").to_str().unwrap()
            ),
        );
        let mut body = json!({"repository":"acme/widgets","command":kind,
            "email":{"mode":"never"},"harness":"claude","model":"opus","effort":"high"});
        let mut expected = vec![kind.to_string()];
        match kind {
            "architect" => {
                body["base"] = json!("main");
                body["focus"] = json!("the session module");
                expected.extend(["--base", "main", "the session module"].map(String::from));
            }
            "pickup" => {
                body["base"] = json!("main");
                body["order"] = json!("highest-first");
                expected.extend(["--base", "main", "--highest-first"].map(String::from));
            }
            "secure" => {
                body["base"] = json!("main");
                expected.extend(["--base", "main"].map(String::from));
            }
            "review" => {
                body["author"] = json!("colleague");
                body["recommend_only"] = json!(true);
                expected.extend(["--author", "colleague", "--recommend-only"].map(String::from));
            }
            "fix" => {
                body["base"] = json!("main");
                body["author"] = json!("acme");
                expected.extend(["--author", "acme", "--base", "main"].map(String::from));
            }
            "process" => {
                let directory = scenario.path("home/.thirdshift/processes");
                fs::create_dir_all(&directory).unwrap();
                fs::write(directory.join("inspect.toml"),
                    "version = 1\ndescription = \"Inspect\"\n[worktrees.review]\nkind = \"pull-request\"\n[[steps]]\nname = \"inspect\"\nskill = \"code-review\"\nworktree = \"review\"\n").unwrap();
                body["name"] = json!("inspect");
                body["pull_request"] = json!("https://github.com/acme/widgets/pull/1");
                scenario.origin_has_branch("colleague", "main", &["Colleague feature"]);
                scenario.github_has_pr("colleague", "main", "OPEN");
                expected.extend(
                    [
                        "inspect",
                        "pull-request",
                        "https://github.com/acme/widgets/pull/1",
                    ]
                    .map(String::from),
                );
            }
            "triage" => {
                body["report"] = json!("Report text");
                body["read_machine"] = json!(true);
                body["recommend_only"] = json!(true);
                body["allow_ready_for_agent"] = json!(true);
                expected.extend(
                    [
                        "--recommend-only",
                        "--read-machine",
                        "--allow-ready-for-agent",
                    ]
                    .map(String::from),
                );
            }
            _ => unreachable!(),
        }
        if matches!(kind, "architect" | "pickup" | "secure") {
            body["skip_authors"] = json!(["Alice", "bob"]);
            expected.extend(["--skip-author", "Alice", "--skip-author", "bob"].map(String::from));
            body["merge"] = json!(false);
            body["parallel"] = json!(2);
            body["base_fix"] = json!(false);
            body["security_fix"] = json!(false);
            body["security_close"] = json!(false);
            body["security_review"] = json!(false);
            expected.extend(
                [
                    "--no-merge",
                    "--no-email",
                    "parallel",
                    "2",
                    "no-security-fix",
                    "no-security-close",
                    "no-security-review",
                    "harness",
                    "claude",
                    "model",
                    "opus",
                    "effort",
                    "high",
                    "no-base-fix",
                ]
                .map(String::from),
            );
        } else if kind == "fix" {
            body["merge"] = json!(false);
            body["base_fix"] = json!(false);
            expected.extend(
                [
                    "--no-merge",
                    "--no-email",
                    "harness",
                    "claude",
                    "model",
                    "opus",
                    "effort",
                    "high",
                    "no-base-fix",
                ]
                .map(String::from),
            );
        } else {
            body["security_review"] = if kind == "triage" {
                Value::Null
            } else {
                json!(false)
            };
            expected.push("--no-email".into());
            if kind != "triage" {
                expected.push("no-security-review".into());
            }
            expected
                .extend(["harness", "claude", "model", "opus", "effort", "high"].map(String::from));
        }
        let response = post(&console, &token, &body);
        let status = response.status();
        let response: Value = response.json().unwrap();
        assert_eq!(
            status,
            200,
            "{kind}: {response}\n{}",
            fs::read_to_string(scenario.path("home/.thirdshift/logs/cron.log")).unwrap_or_default()
        );
        let actual: Vec<String> =
            serde_json::from_slice(&fs::read(scenario.path("cli-words.json")).unwrap()).unwrap();
        assert_eq!(actual, expected, "{kind}");
        if let Some(name) = response["name"].as_str() {
            let _ = scenario.run(&["stop", name, "--json"]);
        }
    }
}

#[test]
fn api_start_does_not_return_an_old_record_after_pid_reuse() {
    let scenario = fixture();
    scenario.agent_does("exit 1\n");
    scenario.run(&[&scenario.issue_url(7)]);
    let record = scenario.path(RECORDS).join(
        scenario
            .entries(RECORDS)
            .into_iter()
            .find(|name| name.ends_with(".command.json"))
            .unwrap(),
    );
    scenario.issue_is(8, "OPEN");
    scenario.agent_does(&format!(
        "touch '{}'\nexit 1\n",
        scenario.path("completed").display()
    ));
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = server(&scenario);
    support::write_executable(
        &scenario.path("login-shell"),
        &format!(
            "#!/bin/sh\nshift\npython3 - \"$$\" '{}' <<'PY'\n\
         import json, pathlib, sys\n\
         path = pathlib.Path(sys.argv[2])\n\
         record = json.loads(path.read_text())\n\
         record['process_id'] = int(sys.argv[1])\n\
         path.write_text(json.dumps(record))\n\
         PY\nexec /bin/sh \"$@\"\n",
            record.display()
        ),
    );
    let response = api::json(post(
        &console,
        &token,
        &json!({"repository":"acme/widgets","issue":8}),
    ));
    wait_for(&scenario.path("completed"));
    let _ = scenario.run(&["stop", "acme/widgets#8", "--json"]);
    assert_eq!(response["name"], "acme/widgets#8");
}

#[test]
fn structured_email_addresses_cannot_become_cli_flags() {
    let scenario = fixture();
    let token = tokens::create(&scenario.path("home"), "runner", &["--scopes", "run"]);
    let console = server(&scenario);
    support::write_executable(
        &scenario.path("login-shell"),
        &format!(
            "#!/bin/sh\ntouch '{}'\nexit 92\n",
            scenario.path("spawned").display()
        ),
    );
    for mode in ["always", "unless_merged"] {
        for address in ["--merge", "merge", "--security-review", "not-an-address"] {
            let response = post(
                &console,
                &token,
                &json!({
                    "repository":"acme/widgets", "issue":7, "email":{"mode":mode,"address":address}
                }),
            );
            assert_eq!(response.status(), 422);
            assert!(
                response.json::<Value>().unwrap()["error"]
                    .as_str()
                    .unwrap()
                    .contains("email address")
            );
            assert!(
                !scenario.path("spawned").exists(),
                "{address} started a Command"
            );
        }
    }
}
