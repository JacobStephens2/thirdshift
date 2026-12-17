//! `thirdshift setup`, wired to the command line and a real terminal: with no
//! terminal it writes the defaults, and a Run with them behaves as one with
//! none; on a terminal, pressing Enter throughout writes the same, an
//! entered key is saved in the Credentials and never shown, and Ctrl-C
//! anywhere in the questions writes nothing. Setup's rules are tested
//! in-process, in the Setup module.

mod support;

use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use support::write_executable;
use support::{CTRL_C, Keystrokes, Scenario, TerminalResult, TerminalStep};

/// The agent commits its work and opens a PR that closes issue #7, into
/// `main`.
const AGENT_OPENS_PR: &str = r#"
echo "feature" > feature.txt
git add feature.txt
git commit -q -m "Add feature"
gh pr create --base main --head issue-7 --title "Add feature" --body "Closes #7"
"#;

const PR_URL: &str = "https://github.com/acme/widgets/pull/1";

fn user_config(scenario: &Scenario) -> Option<String> {
    fs::read_to_string(scenario.path("home/.thirdshift/config.toml")).ok()
}

fn assert_config_preserved(completed: &str, original: &str) {
    // A new root setting must precede the retained sections in valid TOML.
    // Keep the original text byte-for-byte, allowing only that default before it.
    let (prefix, _) = completed
        .split_once(original)
        .unwrap_or_else(|| panic!("the original config text changed:\n{completed}"));
    let added: toml::Table = prefix.parse().unwrap();
    assert_eq!(added.len(), 1, "{prefix}");
    assert_eq!(
        added["launch_directories"].as_array().map(Vec::is_empty),
        Some(true)
    );
}

#[test]
fn security_sandbox_start_failure_warns_and_still_writes_the_user_config() {
    let scenario = Scenario::new();
    scenario.user_config_is("[security]\nreview = true\n");
    let bwrap = scenario.path("bin/bwrap");
    write_executable(&bwrap, "#!/bin/sh\nexit 1\n");

    let result = scenario.run(&["setup"]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Security sandbox probe: FAIL (sandbox start"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("sudo apt install bubblewrap"),
        "{}",
        result.stderr
    );
    assert!(
        result
            .stderr
            .contains("profile bwrap /usr/bin/bwrap flags=(unconfined)"),
        "{}",
        result.stderr
    );
    assert!(
        result
            .stderr
            .contains("sudo apparmor_parser -r /etc/apparmor.d/bwrap"),
        "{}",
        result.stderr
    );
    assert!(user_config(&scenario).unwrap().contains("[harness]"));
}

#[test]
fn security_sandbox_missing_bwrap_warns_without_losing_settings() {
    let scenario = Scenario::new();
    scenario.user_config_is("[security]\nfix = true\n");
    let result = scenario.run_with_env(&["setup"], &[("PATH", "/thirdshift-no-tools")]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("sandbox start: could not launch bwrap from PATH"),
        "{}",
        result.stderr
    );
    assert!(result.stderr.contains("sudo apt install bubblewrap"));
    assert!(user_config(&scenario).unwrap().contains("fix = true"));
}

#[test]
fn security_sandbox_runs_only_for_the_saved_security_settings() {
    for (review, fix) in [(false, false), (true, false), (false, true)] {
        let scenario = Scenario::new();
        scenario.user_config_is(&format!("[security]\nreview = {review}\nfix = {fix}\n"));
        let marker = scenario.path("probe-ran");
        let bwrap = scenario.path("bin/bwrap");
        write_executable(
            &bwrap,
            &format!(
                "#!/bin/sh\nprintf probed > '{}'\nexit 1\n",
                marker.display()
            ),
        );
        let result = scenario.run(&["setup"]);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert_eq!(marker.exists(), review || fix);
        assert_eq!(
            result.stderr.contains("Security sandbox probe:"),
            review || fix
        );
    }
}

#[test]
fn security_sandbox_hung_bwrap_is_bounded_and_reaped() {
    let scenario = Scenario::new();
    scenario.user_config_is("[security]\nreview = true\n");
    let bwrap = scenario.path("bin/bwrap");
    write_executable(&bwrap, "#!/bin/sh\nexec /bin/sleep 30\n");
    let start = std::time::Instant::now();
    let result = scenario.run(&["setup"]);
    assert!(start.elapsed() < std::time::Duration::from_secs(8));
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains("sandbox completion: timed out"),
        "{}",
        result.stderr
    );
    assert!(user_config(&scenario).unwrap().contains("[harness]"));
}

#[test]
fn security_sandbox_checks_real_isolation_and_detects_each_removed_control() {
    let available = std::process::Command::new("/usr/bin/bwrap")
        .args(["--unshare-all", "--ro-bind", "/", "/", "--", "/bin/true"])
        .output()
        .is_ok_and(|result| result.status.success());
    if !available {
        eprintln!("real isolation cases require working /usr/bin/bwrap; stand-in cases still run");
        return;
    }
    for (wrapper, expected) in [
        ("exec /usr/bin/bwrap \"$@\"", "Security sandbox probe: PASS"),
        (
            "first=$1; shift; exec /usr/bin/bwrap \"$first\" --share-net \"$@\"",
            "FAIL (network isolation:",
        ),
        // Substitute only mount option tokens, preserving paths as separate arguments.
        (
            "args=(); for arg; do if [[ $arg == --ro-bind ]]; then args+=(--bind); else args+=(\"$arg\"); fi; done; exec /usr/bin/bwrap \"${args[@]}\"",
            "FAIL (host home read-only:",
        ),
        (
            "args=(); for arg; do if [[ $arg == --bind ]]; then args+=(--ro-bind); else args+=(\"$arg\"); fi; done; exec /usr/bin/bwrap \"${args[@]}\"",
            "FAIL (scratch write:",
        ),
    ] {
        let scenario = Scenario::new();
        scenario.user_config_is("[security]\nreview = true\n");
        let bwrap = scenario.path("bin/bwrap");
        write_executable(&bwrap, &format!("#!/bin/bash\n{wrapper}\n"));
        let before = fs::read_dir(scenario.path("tmp")).unwrap().count();
        let result = scenario.run(&["setup"]);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert!(
            result.stderr.contains(expected),
            "expected {expected}: {}",
            result.stderr
        );
        assert_eq!(fs::read_dir(scenario.path("tmp")).unwrap().count(), before);
        let config: toml::Table = user_config(&scenario).unwrap().parse().unwrap();
        assert_eq!(config["security"]["review"].as_bool(), Some(true));
    }
}

#[test]
fn setup_probe_scope_tracks_security_skill_requirements() {
    // This contract snapshot intentionally fails if the skill's controls change,
    // requiring a decision about Setup's probe coverage. #608 checks network,
    // read-only host home and scratch writes; it does not certify the remaining
    // environment/resource/credential controls of the target-code runner (#726).
    // The User manual's Setup section and the Architecture page restate these
    // controls; update them with it.
    let skill = include_str!("../skills/thirdshift-security-audit/SKILL.md");
    let requirements = skill
        .split_once("provides all of these controls:\n\n")
        .unwrap()
        .1
        .split_once("\n\n")
        .unwrap()
        .0;
    assert_eq!(requirements, "\
- no external network; use only an isolated loopback namespace when the check needs local client/server traffic;
- an empty environment populated from an explicit allowlist with safe values, with scratch-local `HOME`, temporary directories, and caches;
- a read-only target and toolchain, with the target-controlled process able to write only inside its assigned `scratch/` directory; and
- explicit low CPU, memory, process, file-size, disk, and wall-clock limits.");
}

#[test]
fn with_no_terminal_and_no_user_config_setup_writes_the_defaults() {
    let scenario = Scenario::new();
    scenario.git_email_is(None);

    let result = scenario.run(&["setup"]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, "");
    let text = user_config(&scenario).expect("no User config written");
    let config: toml::Table = text.parse().unwrap();
    let sections: Vec<&str> = text.lines().filter(|line| line.starts_with('[')).collect();
    assert_eq!(
        sections,
        [
            "[merge]",
            "[base]",
            "[delivery]",
            "[launch]",
            "[email]",
            "[review]",
            "[fix]",
            "[logs]",
            "[otlp]",
            "[inbox]",
            "[console]",
            "[activity]",
            "[spec]",
            "[resources]",
            "[pass]",
            "[pickup]",
            "[harness]",
            "[harness.claude]",
            "[harness.codex]",
            "[harness.agy]",
            "[harness.grok]",
            "[harness.muse]",
            "[harness.opencode]",
            "[harness.kimi]",
            "[triage]",
            "[trust]",
            "[security]",
            "[scoring]",
            "[steward]",
            "[trial]"
        ],
        "{text}"
    );
    assert_eq!(config["merge"]["always"].as_bool(), Some(false));
    assert_eq!(config["base"]["fix"].as_bool(), Some(false));
    assert!(
        config["delivery"]["sign_off_hold"]
            .as_table()
            .unwrap()
            .is_empty()
    );
    assert_eq!(config["launch"]["pull"].as_bool(), Some(false));
    assert!(config["trust"]["authors"].as_table().unwrap().is_empty());
    assert!(
        config["trust"]["author_triage_roles"]
            .as_table()
            .unwrap()
            .is_empty()
    );
    assert!(
        config["review"]["commands_by_repo"]
            .as_table()
            .unwrap()
            .is_empty()
    );
    assert!(config["fix"]["behind"].as_table().unwrap().is_empty());
    assert_eq!(config["email"]["always"].as_bool(), Some(false));
    assert_eq!(
        config["email"]["from"].as_str(),
        Some("onboarding@resend.dev")
    );
    assert!(config["email"].get("to").is_none(), "{text}");
    assert_eq!(config["logs"]["dir"].as_str(), Some("~/.thirdshift/logs"));
    assert_eq!(config["logs"]["waiting_line_minutes"].as_integer(), Some(5));
    assert_eq!(config["inbox"]["silent_minutes"].as_integer(), Some(10));
    assert_eq!(config["console"]["port"].as_integer(), Some(8711));
    assert!(
        config["console"]["address_scopes"]
            .as_table()
            .unwrap()
            .is_empty()
    );
    assert!(
        text.contains("an address absent here has all five scopes"),
        "{text}"
    );
    assert_eq!(config["console"]["theme"].as_str(), Some("focus-auto"));
    assert!(config["console"]["fleet"].as_array().unwrap().is_empty());
    assert_eq!(config["activity"]["quiet_skips"].as_bool(), Some(false));
    assert_eq!(config["spec"]["parallel"].as_integer(), Some(3));
    assert_eq!(
        config["resources"]["min_available_memory_mb"].as_integer(),
        Some(0)
    );
    assert_eq!(
        config["resources"]["max_load_per_cpu_percent"].as_integer(),
        Some(0)
    );
    assert_eq!(
        config["resources"]["min_available_disk_mb"].as_integer(),
        Some(5120)
    );
    assert_eq!(config["pickup"]["failure_limit"].as_integer(), Some(3));
    assert!(config["pickup"].get("limit").is_none(), "{text}");
    assert_eq!(config["pickup"]["wait_minutes"].as_integer(), Some(5));
    assert_eq!(config["security"]["fix"].as_bool(), Some(false));
    assert_eq!(config["security"]["harness"].as_str(), Some(""));
    assert!(config["scoring"]["owners"].as_array().unwrap().is_empty());
    assert_eq!(config["scoring"]["sample_size"].as_integer(), Some(10));
    assert_eq!(config["scoring"]["harness"].as_str(), Some("claude"));
    assert_eq!(config["scoring"]["model"].as_str(), Some(""));
    assert_eq!(
        config["scoring"]["fallback_harness"].as_str(),
        Some("codex")
    );
    assert_eq!(config["scoring"]["fallback_model"].as_str(), Some(""));
    assert!(config["steward"]["owners"].as_array().unwrap().is_empty());
    assert!(config["steward"]["ignore"].as_array().unwrap().is_empty());
    assert_eq!(config["trial"]["memory_high"].as_str(), Some("1G"));
    assert_eq!(config["trial"]["memory_max"].as_str(), Some("2G"));
    assert_eq!(config["trial"]["memory_swap_max"].as_str(), Some("1G"));
    assert_eq!(config["harness"]["default"].as_str(), Some("claude"));
    for harness in ["claude", "codex", "agy", "grok", "muse", "opencode", "kimi"] {
        for key in ["model", "effort"] {
            assert_eq!(config["harness"][harness][key].as_str(), Some(""), "{text}");
        }
    }
    assert!(
        result.stderr.contains(".thirdshift/config.toml"),
        "stderr: {}",
        result.stderr
    );
}

#[test]
fn visual_evidence_without_a_terminal_warns_after_saving_and_never_installs() {
    let scenario = Scenario::new();
    let marker = scenario.path("installer-ran");
    for tool in ["brew", "sudo", "apt", "npx"] {
        write_executable(
            &scenario.path(&format!("bin/{tool}")),
            &format!(
                "#!/bin/sh\nprintf called > '{}'\nexit 1\n",
                marker.display()
            ),
        );
    }
    fs::remove_file(scenario.path("bin/gh")).unwrap();
    write_executable(
        &scenario.path("bin/gh"),
        "#!/bin/sh\necho 'gh version 2.103.1'\n",
    );
    write_executable(&scenario.path("bin/ffmpeg"), "#!/bin/sh\nexit 0\n");
    let result = scenario.run_with_env(
        &["setup"],
        &[("PATH", scenario.path("bin").to_str().unwrap())],
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(user_config(&scenario).is_some());
    assert!(
        result.stderr.contains("Visual evidence: WARN"),
        "{}",
        result.stderr
    );
    assert!(result.stderr.contains("gh >= 2.103.2"), "{}", result.stderr);
    assert!(
        result.stderr.contains("Playwright Chromium"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains(if cfg!(target_os = "macos") {
            "brew"
        } else {
            "sudo apt"
        }),
        "{}",
        result.stderr
    );
    assert!(!result.stderr.contains("[y/N]"), "{}", result.stderr);
    assert!(!marker.exists(), "an unattended probe ran an installer");

    let missing = scenario.run_with_env(&["setup"], &[("PATH", "/thirdshift-no-tools")]);
    assert_eq!(missing.code, Some(0), "{}", missing.stderr);
    assert!(missing.stderr.contains("Visual evidence: WARN"));
    assert!(missing.stderr.contains("ffmpeg on PATH"));
    assert!(missing.stderr.contains("gh >= 2.103.2"));
    assert!(!marker.exists());
}

#[test]
fn setup_preserves_address_scopes() {
    let scenario = Scenario::new();
    scenario.user_config_is("[console]\nallowed_emails = ['reader@example.test']\n[console.address_scopes] # permissions\n'reader@example.test' = ['read'] # keep read-only\n");
    let result = scenario.run(&["setup"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let text = user_config(&scenario).unwrap();
    let config: toml::Table = text.parse().unwrap();
    assert_eq!(
        config["console"]["address_scopes"]["reader@example.test"][0].as_str(),
        Some("read")
    );
    assert!(
        text.contains("# permissions") && text.contains("# keep read-only"),
        "{text}"
    );
}

#[test]
fn upgrading_setup_puts_security_after_all_harness_settings() {
    let scenario = Scenario::new();
    let original = "\
[merge]
always = false
[base]
fix = false
[launch]
pull = false
[email]
always = false
from = 'onboarding@resend.dev'
[logs]
dir = '~/.thirdshift/logs'
[activity]
quiet_skips = false
[spec]
parallel = 3
[pickup]
limit = 3
wait_minutes = 30
[harness]
default = 'codex'
[harness.claude]
model = ''
effort = ''
[harness.codex]
model = 'gpt-6.1-sol' # my Model
effort = 'high' # my Effort
";
    scenario.user_config_is(original);

    let result = scenario.run(&["setup"]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let text = user_config(&scenario).unwrap();
    let sections: Vec<&str> = text.lines().filter(|line| line.starts_with('[')).collect();
    let harness = sections
        .iter()
        .position(|section| *section == "[harness]")
        .unwrap();
    assert_eq!(
        &sections[harness..],
        [
            "[harness]",
            "[harness.claude]",
            "[harness.codex]",
            "[delivery]",
            "[review]",
            "[fix]",
            "[otlp]",
            "[inbox]",
            "[console]",
            "[resources]",
            "[pass]",
            "[harness.agy]",
            "[harness.grok]",
            "[harness.muse]",
            "[harness.opencode]",
            "[harness.kimi]",
            "[triage]",
            "[trust]",
            "[security]",
            "[scoring]",
            "[steward]",
            "[trial]",
        ],
        "{text}"
    );
    assert!(
        text.contains("model = 'gpt-6.1-sol' # my Model\n"),
        "{text}"
    );
    assert!(text.contains("effort = 'high' # my Effort\n"), "{text}");
    let config: toml::Table = text.parse().unwrap();
    assert_eq!(config["harness"]["default"].as_str(), Some("codex"));
    assert!(
        config["delivery"]["sign_off_hold"]
            .as_table()
            .unwrap()
            .is_empty()
    );
    assert!(
        config["review"]["commands_by_repo"]
            .as_table()
            .unwrap()
            .is_empty()
    );
    assert_eq!(config["security"]["fix"].as_bool(), Some(false));
    assert_eq!(config["security"]["review"].as_bool(), Some(false));
    assert_eq!(config["security"]["harness"].as_str(), Some(""));

    let again = scenario.run(&["setup"]);
    assert_eq!(again.code, Some(0), "stderr: {}", again.stderr);
    assert_eq!(user_config(&scenario).unwrap(), text);
}

#[test]
fn setup_keeps_existing_security_outside_completed_harness_settings() {
    for later_harness in ["", "\n[harness.agy]\nmodel = ''\neffort = ''\n"] {
        let scenario = Scenario::new();
        scenario.user_config_is(&format!(
            "[harness]\ndefault = 'codex'\n\
             [harness.codex]\nmodel = 'gpt-6.1-sol'\neffort = 'high'\n\n\
             # my Security settings\n[security] # separate area\n\
             fix = true # allow fixes\nreview = true # review changes\n\
             harness = 'codex' # Security Harness\n{later_harness}"
        ));

        let result = scenario.run(&["setup"]);

        assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
        let text = user_config(&scenario).unwrap();
        let sections: Vec<&str> = text.lines().filter(|line| line.starts_with('[')).collect();
        assert_eq!(
            sections.last(),
            Some(&"[security] # separate area"),
            "{text}"
        );
        assert!(
            text.contains(
                "# my Security settings\n[security] # separate area\n\
                 fix = true # allow fixes\nreview = true # review changes\n\
                 harness = 'codex' # Security Harness\n"
            ),
            "{text}"
        );
        let config: toml::Table = text.parse().unwrap();
        assert_eq!(config["security"]["fix"].as_bool(), Some(true));
        assert_eq!(config["security"]["review"].as_bool(), Some(true));
        assert_eq!(config["security"]["harness"].as_str(), Some("codex"));
        assert_eq!(
            config["harness"]["codex"]["model"].as_str(),
            Some("gpt-6.1-sol")
        );
        assert_eq!(config["harness"]["codex"]["effort"].as_str(), Some("high"));

        let again = scenario.run(&["setup"]);
        assert_eq!(again.code, Some(0), "stderr: {}", again.stderr);
        assert_eq!(user_config(&scenario).unwrap(), text);
    }
}

#[test]
fn setup_preserves_repository_email_routes_and_their_spelling() {
    for routes in [
        "[email.to_by_repo]\n'Acme/Widgets' = 'personal@example.com' # personal inbox\n",
        "[email]\nto_by_repo = { 'Acme/Widgets' = 'personal@example.com' } # personal inbox\n",
    ] {
        let scenario = Scenario::new();
        scenario.user_config_is(routes);

        let result = scenario.run(&["setup"]);

        assert_eq!(result.code, Some(0), "{}", result.stderr);
        let text = user_config(&scenario).unwrap();
        assert_config_preserved(&text, routes);
        let config: toml::Table = text.parse().unwrap();
        assert_eq!(
            config["email"]["to_by_repo"]["Acme/Widgets"].as_str(),
            Some("personal@example.com")
        );
        let again = scenario.run(&["setup"]);
        assert_eq!(again.code, Some(0), "{}", again.stderr);
        assert_eq!(user_config(&scenario).unwrap(), text);
    }
}

#[test]
fn completing_an_existing_file_replaces_it_atomically_keeps_permissions_and_then_avoids_replacement()
 {
    let scenario = Scenario::new();
    let original = "# my machine\n[logs]\ndir = '/var/log/ts' # custom\n\
                    waiting_line_minutes = 2 # waiting\n\
                    [merge]\nalways = true # merge\n\
                    label_from = { 'Acme/Widgets' = ['maintainer'] } # merge-label approval\n\
                    self_merge_check = {} # no check\n\
                    [pickup]\nwait_minutes = 60 # time to attach Tickets\n";
    let path = scenario.user_config_is(original);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    let mut previous_file = fs::File::open(&path).unwrap();
    let old_inode = previous_file.metadata().unwrap().ino();

    let result = scenario.run(&["setup"]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let text = user_config(&scenario).unwrap();
    assert_config_preserved(&text, original);
    let config: toml::Table = text.parse().unwrap();
    assert_eq!(config["logs"]["dir"].as_str(), Some("/var/log/ts"));
    assert_eq!(config["logs"]["waiting_line_minutes"].as_integer(), Some(2));
    assert_eq!(config["pickup"]["wait_minutes"].as_integer(), Some(60));
    assert_eq!(config["harness"]["default"].as_str(), Some("claude"));
    let metadata = fs::metadata(&path).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o640);
    assert_ne!(metadata.ino(), old_inode);
    let mut previous_text = String::new();
    previous_file.read_to_string(&mut previous_text).unwrap();
    assert_eq!(previous_text, original);

    let again = scenario.run(&["setup"]);

    assert_eq!(again.code, Some(0), "stderr: {}", again.stderr);
    assert!(
        again.stderr.contains("already lists every setting"),
        "{}",
        again.stderr
    );
    assert_eq!(user_config(&scenario).unwrap(), text);
    assert_eq!(fs::metadata(&path).unwrap().ino(), metadata.ino());
}

#[test]
fn a_run_with_the_written_user_config_behaves_as_with_none() {
    let scenario = Scenario::new();
    assert_eq!(scenario.run(&["setup"]).code, Some(0));
    scenario.agent_does(AGENT_OPENS_PR);

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(result.stdout, format!("{PR_URL}\n"));
    assert_eq!(
        result.stderr.lines().last(),
        Some(format!("thirdshift: PR {PR_URL} is ready for review").as_str()),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(scenario.gh_state()["prs"][0]["state"], "OPEN");
    assert_eq!(
        scenario
            .log_files("home/.thirdshift/logs/acme/widgets/commands/issue", "jsonl")
            .len(),
        1
    );
}

#[test]
fn setup_with_an_argument_is_an_argument_error_and_writes_nothing() {
    let scenario = Scenario::new();

    for args in [vec!["setup", "extra"], vec!["setup", "--merge", "x"]] {
        let result = scenario.run(&args);

        assert_eq!(result.code, Some(2), "{args:?}: {}", result.stderr);
        assert_eq!(result.stdout, "", "{args:?}");
        assert!(
            result.stderr.starts_with(&format!(
                "thirdshift: unexpected argument after setup: {}\n",
                args[1]
            )),
            "{args:?}: {}",
            result.stderr
        );
        let help = scenario.run(&["help"]).stdout;
        assert!(
            result.stderr.ends_with(&help),
            "{args:?}: {}",
            result.stderr
        );
        assert_eq!(user_config(&scenario), None, "{args:?}");
    }
}

// Setup from a terminal.

const HARNESS: &str = "Harness for every Ticket run's sessions";
const MODEL: &str = "Model for claude";
const EFFORT: &str = "Effort for claude";
const MERGE: &str = "Self-merges?";
const BASE_FIX: &str = "Every Ticket run may start a Base fix when the Base branch's CI is red?";
const PULL: &str = "fast-forward";
const TRIAGE_READY: &str = "Triage runs may file ready-for-agent issues by default?";
const SECURITY_REVIEW: &str = "Ticket runs review their change for Security findings?";
const SECURITY_FIX: &str = "Security runs may fix reproduced findings?";
const SECURITY_CLOSE: &str = "close a finding their fix merged?";
const NOTIFY: &str = "Run notifications, an email";
const CONSOLE: &str = "Run the Console?";
const TO: &str = "Send Run notifications to";
const FROM: &str = "Send them from";
const TEST_EMAIL: &str = "test email now?";
const KEY_PROMPT: &str = "Resend API key (input hidden, Enter to skip):";
const KEPT: &str = "Resend API key (input hidden, Enter keeps the saved one):";
const WROTE_CREDENTIALS: &str = "wrote the Credentials";
const KEY: &str = "re_secret_123";
const CLAUDE_TOKEN: &str = "Claude setup token";

#[test]
fn a_claude_setup_token_is_saved_with_hidden_input_even_without_notifications() {
    let scenario = Scenario::new();
    let token = "sk-ant-oat01-only-for-trials";
    let steps: Vec<_> = [
        (HARNESS, ""),
        (MODEL, ""),
        (EFFORT, ""),
        (MERGE, ""),
        (BASE_FIX, ""),
        (PULL, ""),
        (TRIAGE_READY, ""),
        (SECURITY_FIX, ""),
        (SECURITY_REVIEW, ""),
        (NOTIFY, "n"),
        (CLAUDE_TOKEN, token),
        (CONSOLE, "n"),
        (VISUAL_INSTALL, "n"),
    ]
    .into_iter()
    .map(TerminalStep::from)
    .collect();
    let result =
        scenario.run_terminal_bounded(&["setup"], &[], &steps, std::time::Duration::from_secs(10));

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(result.terminal_restored);
    assert_eq!(result.stdout, "");
    assert!(!result.stderr.contains(token), "token leaked");
    assert!(result.stderr.contains("input hidden"));
    assert!(!result.user_config.unwrap().contains(token));
    let saved: toml::Table = scenario.credentials().unwrap().parse().unwrap();
    assert_eq!(saved["claude"]["setup_token"].as_str(), Some(token));
    assert_eq!(
        fs::metadata(scenario.path("home/.thirdshift/credentials.toml"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn setup_offers_an_installed_kimi_and_checks_its_model_against_kimis_config() {
    let scenario = Scenario::new();
    let steps: Vec<_> = [
        (HARNESS, "kimi"),
        ("Model for kimi", "kimi-k9"),
        ("Model for kimi", "kimi-k3.1-pro"),
        (MERGE, ""),
        (BASE_FIX, ""),
        (PULL, ""),
        (TRIAGE_READY, ""),
        (SECURITY_FIX, ""),
        (SECURITY_REVIEW, ""),
        (NOTIFY, "n"),
        (CLAUDE_TOKEN, ""),
        (CONSOLE, "n"),
        (VISUAL_INSTALL, "n"),
    ]
    .into_iter()
    .map(TerminalStep::from)
    .collect();
    let result =
        scenario.run_terminal_bounded(&["setup"], &[], &steps, std::time::Duration::from_secs(10));

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    for said in [
        "or opencode or kimi [claude]",
        "Kimi Code's Models: kimi-code/kimi-for-coding, kimi-k3.1-pro",
        "the Model kimi-k9 is not in Kimi Code's config",
    ] {
        assert!(
            result.stderr.contains(said),
            "missing {said:?}: {}",
            result.stderr
        );
    }
    let config: toml::Table = result.user_config.unwrap().parse().unwrap();
    assert_eq!(config["harness"]["default"].as_str(), Some("kimi"));
    assert_eq!(
        config["harness"]["kimi"]["model"].as_str(),
        Some("kimi-k3.1-pro")
    );
    assert_eq!(config["harness"]["kimi"]["effort"].as_str(), Some(""));
}

#[test]
fn a_saved_claude_setup_token_is_kept_or_replaced_alongside_a_resend_key() {
    for (entered, expected) in [
        ("", "saved-trial-token"),
        ("new-trial-token", "new-trial-token"),
    ] {
        let scenario = Scenario::new();
        let path = scenario.credentials_are(
            "# My credentials\n[resend]\nkey = 're_old' # email\n\n[claude]\nsetup_token = 'saved-trial-token' # Trials\n",
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        let result = setup_on_terminal(
            &scenario,
            &[],
            &notifications_on(&[
                (KEPT, KEY),
                (TEST_EMAIL, "n"),
                (
                    "Claude setup token from `claude setup-token` (Trials only; input hidden, Enter keeps the saved one):",
                    entered,
                ),
                (CONSOLE, "n"),
            ]),
        );

        let text = scenario.credentials().unwrap();
        let saved: toml::Table = text.parse().unwrap();
        assert_eq!(saved["resend"]["key"].as_str(), Some(KEY));
        assert_eq!(saved["claude"]["setup_token"].as_str(), Some(expected));
        for comment in ["# My credentials", "# email", "# Trials"] {
            assert!(text.contains(comment));
        }
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        for secret in ["saved-trial-token", "new-trial-token", KEY] {
            assert!(!result.stderr.contains(secret), "secret leaked");
            assert!(!result.user_config.as_ref().unwrap().contains(secret));
        }
    }
}

#[test]
fn interruption_at_the_claude_setup_token_prompt_writes_neither_file() {
    let scenario = Scenario::new();
    let saved = "[resend]\nkey = 're_saved'\n[claude]\nsetup_token = 'saved-trial-token'\n";
    scenario.credentials_are(saved);

    let result = scenario.run_on_terminal(
        &["setup"],
        &[],
        &notifications_on(&[(KEPT, KEY), (TEST_EMAIL, "n"), (CLAUDE_TOKEN, CTRL_C)]),
    );

    assert_eq!(result.code, Some(1));
    assert!(result.stderr.contains("interrupted"));
    assert!(result.terminal_restored);
    assert_eq!(result.user_config, None);
    assert_eq!(scenario.credentials().as_deref(), Some(saved));
}

#[test]
fn ordinary_runs_never_use_or_record_the_saved_claude_setup_token() {
    let scenario = Scenario::new();
    let token = "sk-ant-oat01-only-for-trials";
    scenario.credentials_are(&format!("[claude]\nsetup_token = '{token}'\n"));
    scenario.agent_does(&format!(
        "test -z \"${{CLAUDE_CODE_OAUTH_TOKEN+x}}\" || exit 91\n{AGENT_OPENS_PR}"
    ));

    let result = scenario.run(&[&scenario.issue_url(7)]);

    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert_eq!(scenario.claude_calls().len(), 1);
    assert!(!result.stdout.contains(token));
    assert!(!result.stderr.contains(token));
    let mut folders = vec![scenario.path("home/.thirdshift/logs")];
    let mut records = 0;
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                records += usize::from(path.to_string_lossy().ends_with(".command.json"));
                let bytes = fs::read(&path).unwrap();
                assert!(
                    !String::from_utf8_lossy(&bytes).contains(token),
                    "token leaked to {}",
                    path.display()
                );
            }
        }
    }
    assert_eq!(records, 1, "expected one Command record to be checked");
}

#[test]
fn setup_console_questions_use_email_to_keep_comments_and_offer_install() {
    let scenario = Scenario::new();
    scenario.user_config_is("[email]\nto = 'owner@example.com'\n[logs]\nwaiting_line_minutes = 2\n[inbox]\nsilent_minutes = 2\n[console] # my Console\naddress = '' # site\nallowed_emails = [] # people\n");
    let result = setup_on_terminal(
        &scenario,
        &[],
        &[
            (HARNESS, ""),
            (MODEL, ""),
            (EFFORT, ""),
            (MERGE, ""),
            (BASE_FIX, ""),
            (PULL, ""),
            (TRIAGE_READY, ""),
            (SECURITY_FIX, ""),
            (SECURITY_REVIEW, ""),
            (NOTIFY, "n"),
            (CLAUDE_TOKEN, ""),
            (CONSOLE, "y"),
            (
                "Console's whole address (e.g. thirdshift.example.com):",
                "https://thirdshift.example.com",
            ),
            ("Allowed emails (comma-separated) [owner@example.com]", ""),
            ("Other local accounts", "conductor,operator"),
        ],
    );
    let text = result.user_config.unwrap();
    let config: toml::Table = text.parse().unwrap();
    assert_eq!(
        config["console"]["other_accounts"].as_array().unwrap(),
        &[
            toml::Value::from("conductor"),
            toml::Value::from("operator")
        ]
    );
    assert_eq!(
        config["console"]["address"].as_str(),
        Some("https://thirdshift.example.com")
    );
    assert_eq!(
        config["console"]["allowed_emails"][0].as_str(),
        Some("owner@example.com")
    );
    for comment in ["[console] # my Console", "# site", "# people"] {
        assert!(text.contains(comment), "{text}");
    }
    assert!(
        result
            .stderr
            .contains("thirdshift console install --output install-console.sh"),
        "{}",
        result.stderr
    );
    assert!(
        result
            .stderr
            .contains("logs.waiting_line_minutes must be less than inbox.silent_minutes"),
        "{}",
        result.stderr
    );
}

#[test]
fn cancelling_the_console_questions_preserves_the_user_config() {
    let scenario = Scenario::new();
    let saved = "[email]\nto = 'owner@example.com'\n";
    scenario.user_config_is(saved);
    let result = scenario.run_on_terminal(
        &["setup"],
        &[],
        &[
            (HARNESS, ""),
            (MODEL, ""),
            (EFFORT, ""),
            (MERGE, ""),
            (BASE_FIX, ""),
            (PULL, ""),
            (TRIAGE_READY, ""),
            (SECURITY_FIX, ""),
            (SECURITY_REVIEW, ""),
            (NOTIFY, "n"),
            (CLAUDE_TOKEN, ""),
            (CONSOLE, "y"),
            ("Console's whole address", "thirdshift.example.com"),
            ("Allowed emails", CTRL_C),
        ],
    );
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(result.stderr.contains("interrupted"), "{}", result.stderr);
    assert_eq!(result.user_config.as_deref(), Some(saved));
    assert!(result.terminal_restored);
}

#[test]
fn setup_can_enable_triage_readiness_keep_it_and_turn_it_off() {
    let scenario = Scenario::new();
    scenario.user_config_is(
        "[triage] # my triage settings\nallow_ready_for_agent = false # readiness\n",
    );
    for (answer, choices, enabled) in [
        ("y", "[y/N]", true),
        ("", "[Y/n]", true),
        ("n", "[Y/n]", false),
    ] {
        let result = setup_on_terminal(
            &scenario,
            &[],
            &[
                (HARNESS, ""),
                (MODEL, ""),
                (EFFORT, ""),
                (MERGE, ""),
                (BASE_FIX, ""),
                (PULL, ""),
                (TRIAGE_READY, answer),
                (SECURITY_FIX, ""),
                (SECURITY_REVIEW, ""),
                (NOTIFY, ""),
                (CLAUDE_TOKEN, ""),
                (CONSOLE, "n"),
            ],
        );
        assert!(result.stderr.contains(&format!("{TRIAGE_READY} {choices}")));
        let text = result.user_config.unwrap();
        let config: toml::Table = text.parse().unwrap();
        assert_eq!(
            config["triage"]["allow_ready_for_agent"].as_bool(),
            Some(enabled)
        );
        assert_config_preserved(&text, "[triage] # my triage settings\n");
        assert!(text.contains("# readiness\n"));
    }
}

#[test]
fn setup_can_enable_security_review_and_keeps_it_as_the_next_default() {
    let scenario = Scenario::new();
    for (answer, choices) in [("y", "[y/N]"), ("", "[Y/n]")] {
        let result = setup_on_terminal(
            &scenario,
            &[],
            &[
                (HARNESS, ""),
                (MODEL, ""),
                (EFFORT, ""),
                (MERGE, ""),
                (BASE_FIX, ""),
                (PULL, ""),
                (TRIAGE_READY, ""),
                (SECURITY_FIX, ""),
                (SECURITY_REVIEW, answer),
                (NOTIFY, ""),
                (CLAUDE_TOKEN, ""),
                (CONSOLE, "n"),
            ],
        );
        assert!(
            result
                .stderr
                .contains(&format!("{SECURITY_REVIEW} {choices}"))
        );
        let config: toml::Table = result.user_config.unwrap().parse().unwrap();
        assert_eq!(config["security"]["review"].as_bool(), Some(true));
    }
}

#[test]
fn setup_keeps_fixing_opt_in_and_defaults_to_closing_merged_findings() {
    let scenario = Scenario::new();
    let result = setup_on_terminal(
        &scenario,
        &[],
        &[
            (HARNESS, ""),
            (MODEL, ""),
            (EFFORT, ""),
            (MERGE, ""),
            (BASE_FIX, ""),
            (PULL, ""),
            (TRIAGE_READY, ""),
            (SECURITY_FIX, "y"),
            (SECURITY_CLOSE, ""),
            (SECURITY_REVIEW, ""),
            (NOTIFY, ""),
            (CLAUDE_TOKEN, ""),
            (CONSOLE, "n"),
        ],
    );
    assert_eq!(result.stderr.matches(SECURITY_FIX).count(), 1);
    assert!(
        result.stderr.contains("Security sandbox probe:"),
        "{}",
        result.stderr
    );
    assert!(result.stderr.contains(&format!("{SECURITY_FIX} [y/N]")));
    assert!(result.stderr.contains(&format!("{SECURITY_CLOSE} [Y/n]")));
    let text = result.user_config.unwrap();
    let config: toml::Table = text.parse().unwrap();
    assert_eq!(config["security"]["fix"].as_bool(), Some(true));
    assert_eq!(config["security"]["close"].as_bool(), Some(true));
    assert_eq!(result.stderr.matches(SECURITY_CLOSE).count(), 1);
    assert_eq!(config["security"]["harness"].as_str(), Some(""));
    assert!(
        text.contains(
            "# the Harness for Security runs, unless the command names one, and for every Security review; default blank; blank or missing leaves Security runs on harness.default, or Claude Code if that is missing, and Security reviews on their Command's Harness"
        ),
        "{text}"
    );
}

#[test]
fn rerunning_setup_keeps_security_answers_as_defaults_and_can_turn_fixing_off() {
    let scenario = Scenario::new();
    let saved = "# my Security settings\n[security]\nfix = true # keep this choice\nharness = 'codex' # use Codex\n";
    scenario.user_config_is(saved);

    for (answer, was_on, enabled, close) in [
        ("", true, true, Some("")),
        ("n", true, false, None),
        ("", false, false, None),
    ] {
        let mut keystrokes = vec![
            (HARNESS, ""),
            (MODEL, ""),
            (EFFORT, ""),
            (MERGE, ""),
            (BASE_FIX, ""),
            (PULL, ""),
            (TRIAGE_READY, ""),
            (SECURITY_FIX, answer),
        ];
        if let Some(close) = close {
            keystrokes.push((SECURITY_CLOSE, close));
        }
        keystrokes.extend_from_slice(&[
            (SECURITY_REVIEW, ""),
            (NOTIFY, ""),
            (CLAUDE_TOKEN, ""),
            (CONSOLE, "n"),
        ]);
        let result = setup_on_terminal(&scenario, &[], &keystrokes);
        assert!(result.stderr.contains(&format!(
            "{SECURITY_FIX} {}",
            if was_on { "[Y/n]" } else { "[y/N]" }
        )));
        assert_eq!(
            result.stderr.contains("Security sandbox probe:"),
            enabled,
            "{}",
            result.stderr
        );
        assert_eq!(result.stderr.matches(SECURITY_FIX).count(), 1);
        let text = result.user_config.unwrap();
        let config: toml::Table = text.parse().unwrap();
        assert_eq!(config["security"]["fix"].as_bool(), Some(enabled));
        assert_eq!(config["security"]["close"].as_bool(), Some(true));
        assert_eq!(config["security"]["harness"].as_str(), Some("codex"));
        assert_config_preserved(&text, "# my Security settings\n[security]\n");
        assert!(text.contains("# keep this choice\n"));
        assert!(text.contains("harness = 'codex' # use Codex\n"));
    }
}

#[test]
fn cancelling_a_claude_setup_check_cleans_up_without_writing_or_retrying() {
    use std::time::{Duration, Instant};
    use support::check::{DuringCheck, OwnedCheck};

    let scenario = Scenario::new();
    let saved = "[harness.claude]\nmodel = \"opus\"\n";
    scenario.user_config_is(saved);
    let credentials = "[resend]\nkey = \"re_saved\"\n";
    scenario.credentials_are(credentials);
    let check = OwnedCheck::new(&scenario, DuringCheck::Live);
    let started = Instant::now();
    let result = scenario.run_terminal(
        &["setup"],
        &check.env(),
        &[
            TerminalStep::line(HARNESS, "claude"),
            TerminalStep::line(MODEL, ""),
            TerminalStep::line(EFFORT, ""),
            TerminalStep::interrupt_check(libc::SIGINT),
        ],
    );

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(result.stderr.contains("interrupted"), "{}", result.stderr);
    assert!(started.elapsed() < Duration::from_secs(3));
    check.assert_stopped();
    assert_eq!(result.stderr.matches(MODEL).count(), 1, "{}", result.stderr);
    assert_eq!(result.user_config.as_deref(), Some(saved));
    assert_eq!(scenario.credentials().as_deref(), Some(credentials));
    assert!(result.terminal_restored);
}

#[test]
fn cancelling_a_codex_setup_catalog_does_not_keep_settings_as_a_fallback() {
    use support::check::{DuringCheck, OwnedCheck};
    let scenario = Scenario::new();
    let check = OwnedCheck::new(&scenario, DuringCheck::Live);
    let result = scenario.run_terminal(
        &["setup"],
        &check.env(),
        &[
            TerminalStep::line(HARNESS, "codex"),
            TerminalStep::interrupt_check(libc::SIGTERM),
        ],
    );

    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(result.stderr.contains("interrupted"), "{}", result.stderr);
    assert!(
        !result.stderr.contains("harness settings stay"),
        "{}",
        result.stderr
    );
    check.assert_stopped();
    assert_eq!(result.user_config, None);
    assert!(result.terminal_restored);
}

#[test]
fn cancelling_the_other_setup_checks_neither_retries_nor_keeps_settings() {
    use support::check::{DuringCheck, OwnedCheck};
    for (harness, model, signal) in [
        ("agy", None, libc::SIGHUP),
        ("grok", None, libc::SIGINT),
        ("muse", Some("muse-spark-1.3"), libc::SIGTERM),
        ("opencode", Some("provider/model"), libc::SIGHUP),
        ("kimi", None, libc::SIGTERM),
    ] {
        let scenario = Scenario::new();
        let saved = "# keep my answers\n[harness]\ndefault = \"claude\"\n";
        scenario.user_config_is(saved);
        let credentials = "[resend]\nkey = \"re_saved\"\n";
        scenario.credentials_are(credentials);
        let check = OwnedCheck::new(&scenario, DuringCheck::Detached);
        let model_prompt = format!("Model for {harness}");
        let effort_prompt = format!("Effort for {harness}");
        let mut keys = vec![TerminalStep::line(HARNESS, harness)];
        if let Some(model) = model {
            keys.extend([
                TerminalStep::line(&model_prompt, model),
                TerminalStep::line(&effort_prompt, ""),
            ]);
        }
        keys.push(TerminalStep::interrupt_check(signal));
        let result = scenario.run_terminal(&["setup"], &check.env(), &keys);

        assert_eq!(result.code, Some(1), "{harness}: {}", result.stderr);
        assert!(result.stderr.contains("interrupted"), "{}", result.stderr);
        assert_eq!(
            result.stderr.matches("interrupted").count(),
            1,
            "{}",
            result.stderr
        );
        assert!(
            !result.stderr.contains("harness settings stay"),
            "{}",
            result.stderr
        );
        assert_eq!(
            result.stderr.matches(&model_prompt).count(),
            usize::from(model.is_some()),
            "{}",
            result.stderr
        );
        check.assert_stopped();
        assert_eq!(result.user_config.as_deref(), Some(saved));
        assert_eq!(scenario.credentials().as_deref(), Some(credentials));
        assert!(result.terminal_restored);
        assert!(scenario.issue_labels(7).is_empty());
        assert_eq!(scenario.entries("work"), ["widgets"]);
        assert!(
            !scenario
                .path("home/.thirdshift/logs/acme/widgets/commands")
                .exists()
        );
    }
}

#[test]
fn cancelling_later_questions_after_successful_or_repeated_checks_restores_echo_and_preserves_files()
 {
    for repeated in [false, true] {
        for hidden in [false, true] {
            let scenario = Scenario::new();
            let saved = "# keep this\n[harness.claude]\nmodel = \"opus\"\n";
            scenario.user_config_is(saved);
            let credentials = "[resend]\nkey = \"re_saved\"\n";
            scenario.credentials_are(credentials);
            if repeated {
                scenario.agent_does_in_session(1, "echo 'model refused' >&2; exit 1");
            }
            let mut keys = vec![
                TerminalStep::line(HARNESS, "claude"),
                TerminalStep::line(MODEL, ""),
                TerminalStep::line(EFFORT, ""),
            ];
            if repeated {
                keys.extend([
                    TerminalStep::line(MODEL, "opus"),
                    TerminalStep::line(EFFORT, ""),
                ]);
            }
            if hidden {
                keys.extend([
                    TerminalStep::line(MERGE, ""),
                    TerminalStep::line(BASE_FIX, ""),
                    TerminalStep::line(PULL, ""),
                    TerminalStep::line(TRIAGE_READY, ""),
                    TerminalStep::line(SECURITY_FIX, ""),
                    TerminalStep::line(SECURITY_REVIEW, ""),
                    TerminalStep::line(NOTIFY, "y"),
                    TerminalStep::line(TO, "me@example.com"),
                    TerminalStep::line(FROM, ""),
                    TerminalStep::signal(
                        KEPT,
                        if repeated {
                            libc::SIGHUP
                        } else {
                            libc::SIGTERM
                        },
                    ),
                ]);
            } else {
                keys.push(TerminalStep::signal(
                    MERGE,
                    if repeated {
                        libc::SIGTERM
                    } else {
                        libc::SIGINT
                    },
                ));
            }
            let result = scenario.run_terminal(&["setup"], &[], &keys);

            assert_eq!(result.code, Some(1), "{}", result.stderr);
            assert!(result.stderr.contains("interrupted"), "{}", result.stderr);
            assert!(result.terminal_restored);
            assert_eq!(result.stdout, "");
            assert_eq!(result.user_config.as_deref(), Some(saved));
            assert_eq!(scenario.credentials().as_deref(), Some(credentials));
            assert_eq!(scenario.claude_calls().len(), if repeated { 2 } else { 1 });
        }
    }
}

#[test]
fn pasted_answers_are_left_available_to_later_terminal_questions() {
    let scenario = Scenario::new();
    let result = setup_on_terminal(
        &scenario,
        &[],
        &[(
            HARNESS,
            "  claude  \n\n\n\n\n\n\n\n\ny\n  café@example.com  \n\n\n\n",
        )],
    );
    let config: toml::Table = result.user_config.unwrap().parse().unwrap();
    assert_eq!(config["harness"]["default"].as_str(), Some("claude"));
    assert_eq!(config["merge"]["always"].as_bool(), Some(false));
    assert_eq!(config["email"]["always"].as_bool(), Some(true));
    assert_eq!(config["email"]["to"].as_str(), Some("café@example.com"));
}

#[test]
fn hidden_input_restores_terminal_attributes_on_eof_and_invalid_utf8() {
    for bytes in [b"\x04".as_slice(), &[0xff, b'\n']] {
        let scenario = Scenario::new();
        let mut steps: Vec<_> = notifications_on(&[])
            .into_iter()
            .map(TerminalStep::from)
            .collect();
        steps.push(TerminalStep::bytes(KEY_PROMPT, bytes));
        let result = scenario.run_terminal(&["setup"], &[], &steps);
        assert_eq!(result.code, Some(1), "{}", result.stderr);
        assert!(result.terminal_restored);
        assert_eq!(result.user_config, None);
        assert_eq!(scenario.credentials(), None);
        if bytes[0] == 0xff {
            assert!(result.stderr.contains("terminal input is not UTF-8"));
        }
    }
}

#[test]
fn a_partial_final_terminal_answer_is_trimmed_and_accepted_before_eof() {
    let scenario = Scenario::new();
    let result = scenario.run_terminal(
        &["setup"],
        &[],
        &[
            TerminalStep::line(HARNESS, ""),
            TerminalStep::line(MODEL, ""),
            TerminalStep::line(EFFORT, ""),
            TerminalStep::line(MERGE, ""),
            TerminalStep::line(BASE_FIX, ""),
            TerminalStep::line(PULL, ""),
            TerminalStep::line(TRIAGE_READY, ""),
            TerminalStep::line(SECURITY_FIX, ""),
            TerminalStep::line(SECURITY_REVIEW, ""),
            // Queue EOF for both the partial answer and the next question.
            // macOS can finish both reads before another input action runs.
            TerminalStep::bytes(NOTIFY, b"  y  \x04\x04\x04"),
        ],
    );
    assert_eq!(result.code, Some(1), "{}", result.stderr);
    assert!(
        result.stderr.contains(TO),
        "the partial answer was lost: {}",
        result.stderr
    );
    assert!(result.terminal_restored);
    assert_eq!(result.user_config, None);
    assert_eq!(scenario.credentials(), None);
}

/// Run `thirdshift setup` on a terminal, typing `keystrokes`, and check it
/// succeeded with nothing on stdout.
fn setup_on_terminal(
    scenario: &Scenario,
    env: &[(&str, &str)],
    keystrokes: &[Keystrokes],
) -> TerminalResult {
    let mut keystrokes = keystrokes.to_vec();
    keystrokes.push((VISUAL_INSTALL, "n"));
    let result = scenario.run_on_terminal(&["setup"], env, &keystrokes);
    assert_eq!(result.code, Some(0), "terminal: {}", result.stderr);
    assert_eq!(result.stdout, "");
    assert!(result.terminal_restored, "{}", result.stderr);
    result
}

const VISUAL_INSTALL: &str = "Install or upgrade Visual evidence tools now? [y/N] ";

fn visual_tools(scenario: &Scenario, version: &str, chromium: bool) {
    // Scenario's CLIs are symlinks to one cached fake; replace only this link.
    fs::remove_file(scenario.path("bin/gh")).unwrap();
    write_executable(
        &scenario.path("bin/gh"),
        &format!("#!/bin/sh\necho 'gh version {version}'\n"),
    );
    write_executable(&scenario.path("bin/ffmpeg"), "#!/bin/sh\nexit 0\n");
    if chromium {
        let relative = if cfg!(target_os = "macos") {
            "home/Library/Caches/ms-playwright/chromium_headless_shell-999/chrome-headless-shell-mac-arm64/chrome-headless-shell"
        } else {
            "home/.cache/ms-playwright/chromium_headless_shell-999/chrome-headless-shell-linux64/chrome-headless-shell"
        };
        let executable = scenario.path(relative);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        write_executable(&executable, "#!/bin/sh\nexit 0\n");
    }
}

fn default_setup_keys() -> Vec<TerminalStep<'static>> {
    [
        HARNESS,
        MODEL,
        EFFORT,
        MERGE,
        BASE_FIX,
        PULL,
        TRIAGE_READY,
        SECURITY_FIX,
        SECURITY_REVIEW,
        NOTIFY,
        CLAUDE_TOKEN,
        CONSOLE,
    ]
    .into_iter()
    .map(|prompt| TerminalStep::line(prompt, ""))
    .collect()
}

#[test]
fn visual_evidence_ready_tools_pass_without_an_install_prompt() {
    let scenario = Scenario::new();
    visual_tools(&scenario, "2.103.2", true);
    let result = scenario.run_terminal(&["setup"], &[], &default_setup_keys());
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains("Visual evidence: PASS"),
        "{}",
        result.stderr
    );
    assert!(!result.stderr.contains(VISUAL_INSTALL), "{}", result.stderr);
    assert!(result.user_config.is_some());
}

#[test]
fn visual_evidence_accepts_existing_playwright_headless_shell() {
    let scenario = Scenario::new();
    visual_tools(&scenario, "2.103.2", false);
    let relative = if cfg!(target_os = "macos") {
        "home/Library/Caches/ms-playwright/chromium_headless_shell-1194/chrome-mac/headless_shell"
    } else {
        "home/.cache/ms-playwright/chromium_headless_shell-1194/chrome-linux/headless_shell"
    };
    let browser = scenario.path(relative);
    fs::create_dir_all(browser.parent().unwrap()).unwrap();
    write_executable(&browser, "#!/bin/sh\nexit 0\n");

    let result = scenario.run(&["setup"]);
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(user_config(&scenario).is_some());
    assert!(
        result.stderr.contains("Visual evidence: PASS"),
        "{}",
        result.stderr
    );
}

#[test]
fn visual_evidence_gh_version_threshold_and_cache_executables_are_checked() {
    for (version, ready) in [
        ("2.103.1", false),
        ("2.103.2", true),
        ("2.104.0", true),
        ("3.0.0", true),
        ("2.103.2-rc1", false),
        ("garbled", false),
    ] {
        let scenario = Scenario::new();
        visual_tools(&scenario, version, true);
        let result = scenario.run(&["setup"]);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert_eq!(
            result.stderr.contains("Visual evidence: PASS"),
            ready,
            "{version}: {}",
            result.stderr
        );
    }
    let scenario = Scenario::new();
    visual_tools(&scenario, "2.103.2", false);
    let cache = scenario.path("custom-cache/chromium-999/chrome-linux64/chrome");
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    fs::write(&cache, "not executable").unwrap();
    let custom = scenario.path("custom-cache");
    let env = [("PLAYWRIGHT_BROWSERS_PATH", custom.to_str().unwrap())];
    assert!(
        scenario
            .run_with_env(&["setup"], &env)
            .stderr
            .contains("Visual evidence: WARN")
    );
    write_executable(&cache, "#!/bin/sh\nexit 0\n");
    assert!(
        scenario
            .run_with_env(&["setup"], &env)
            .stderr
            .contains("Visual evidence: PASS")
    );
}

#[test]
fn visual_evidence_terminal_default_no_leaves_the_host_unchanged_after_saving_credentials() {
    for answer in ["", "N"] {
        let scenario = Scenario::new();
        visual_tools(&scenario, "2.103.2", false);
        let marker = scenario.path("installer-ran");
        for tool in ["sudo", "brew", "npx"] {
            write_executable(
                &scenario.path(&format!("bin/{tool}")),
                &format!("#!/bin/sh\necho called > '{}'\nexit 1\n", marker.display()),
            );
        }
        let mut keys = default_setup_keys();
        keys[10] = TerminalStep::line(CLAUDE_TOKEN, "saved-trial-token");
        let saved = |_: u32| {
            assert!(user_config(&scenario).is_some());
            assert!(
                scenario
                    .credentials()
                    .unwrap()
                    .contains("saved-trial-token")
            );
        };
        keys.push(TerminalStep::inspect(VISUAL_INSTALL, &saved));
        keys.push(TerminalStep::line("", answer));
        let result = scenario.run_terminal(&["setup"], &[], &keys);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert_eq!(result.stderr.matches(VISUAL_INSTALL).count(), 1);
        assert!(!marker.exists());
        assert!(result.terminal_restored);
    }
}

#[test]
fn visual_evidence_terminal_yes_runs_foreground_installers_then_reports_pass() {
    let scenario = Scenario::new();
    visual_tools(&scenario, "2.103.2", false);
    let marker = scenario.path("installer-commands");
    for tool in ["sudo", "brew"] {
        write_executable(
            &scenario.path(&format!("bin/{tool}")),
            &format!(
                "#!/bin/sh\necho '{tool}' \"$@\" >> '{}'\n",
                marker.display()
            ),
        );
    }
    let cache = scenario.path("browsers/chromium-999/chrome-linux64/chrome");
    let browser = scenario.path("browser-template");
    write_executable(&browser, "#!/bin/sh\nexit 0\n");
    write_executable(
        &scenario.path("bin/npx"),
        &format!(
            "#!/bin/sh\ntest -t 0 && test -t 2 || exit 91\ntest -f '{}' || exit 92\necho npx \"$@\" >> '{}'\nmkdir -p '{}'\ncp '{}' '{}'\n",
            scenario.path("home/.thirdshift/config.toml").display(),
            marker.display(),
            cache.parent().unwrap().display(),
            browser.display(),
            cache.display()
        ),
    );
    let mut keys = default_setup_keys();
    keys.push(TerminalStep::line(VISUAL_INSTALL, "y"));
    let browsers = scenario.path("browsers");
    let result = scenario.run_terminal(
        &["setup"],
        &[("PLAYWRIGHT_BROWSERS_PATH", browsers.to_str().unwrap())],
        &keys,
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains("Visual evidence: WARN"),
        "{}",
        result.stderr
    );
    assert!(
        result.stderr.contains("Visual evidence: PASS"),
        "{}",
        result.stderr
    );
    assert!(
        fs::read_to_string(marker)
            .unwrap()
            .contains("npx --yes --package=playwright playwright install")
    );
    assert!(result.terminal_restored);
}

#[test]
fn visual_evidence_installer_failure_and_ctrl_c_keep_saved_config_and_credentials() {
    for interrupted in [false, true] {
        let scenario = Scenario::new();
        visual_tools(&scenario, "2.103.2", false);
        for tool in ["sudo", "brew"] {
            write_executable(
                &scenario.path(&format!("bin/{tool}")),
                "#!/bin/sh\nexit 0\n",
            );
        }
        let installer = if interrupted {
            "#!/bin/sh\necho 'fake installer waiting' >&2\nexec /bin/sleep 30\n"
        } else {
            "#!/bin/sh\nexit 17\n"
        };
        write_executable(&scenario.path("bin/npx"), installer);
        let mut keys = default_setup_keys();
        keys[10] = TerminalStep::line(CLAUDE_TOKEN, "saved-trial-token");
        keys.push(TerminalStep::line(VISUAL_INSTALL, "y"));
        if interrupted {
            keys.push(TerminalStep::bytes("fake installer waiting", b"\x03"));
        }
        let result = scenario.run_terminal(&["setup"], &[], &keys);
        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert!(
            result.stderr.contains("saved settings kept"),
            "{}",
            result.stderr
        );
        assert!(
            result
                .stderr
                .contains(if interrupted { "interrupted" } else { "17" }),
            "{}",
            result.stderr
        );
        assert!(result.user_config.is_some());
        assert!(
            scenario
                .credentials()
                .unwrap()
                .contains("saved-trial-token")
        );
        assert!(result.terminal_restored);
    }
}

#[test]
fn visual_evidence_installer_stops_for_a_signal_sent_only_to_setup() {
    let scenario = Scenario::new();
    visual_tools(&scenario, "2.103.2", false);
    for tool in ["sudo", "brew"] {
        write_executable(
            &scenario.path(&format!("bin/{tool}")),
            "#!/bin/sh\nexit 0\n",
        );
    }
    write_executable(
        &scenario.path("bin/npx"),
        "#!/bin/sh\necho 'fake installer waiting' >&2\nexec /bin/sleep 300\n",
    );
    let mut keys = default_setup_keys();
    keys.push(TerminalStep::line(VISUAL_INSTALL, "y"));
    keys.push(TerminalStep::signal(
        "fake installer waiting",
        libc::SIGTERM,
    ));
    let result =
        scenario.run_terminal_bounded(&["setup"], &[], &keys, std::time::Duration::from_secs(15));
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    assert!(
        result.stderr.contains("saved settings kept"),
        "{}",
        result.stderr
    );
    assert!(result.user_config.is_some());
    assert!(result.terminal_restored);
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

struct LocalHttpServer {
    port: u16,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl LocalHttpServer {
    fn start(
        respond: impl Fn(&str, u16) -> (&'static str, &'static str, Vec<u8>) + Send + 'static,
    ) -> Self {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if thread_stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut stream) = stream else {
                    break;
                };
                let mut buffer = [0_u8; 4096];
                let read = stream.read(&mut buffer).unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]);
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, content_type, body) = respond(path, port);
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        Self {
            port,
            stop,
            handle: Some(handle),
        }
    }

    fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for LocalHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_local_npm_registry(tarball: Vec<u8>) -> LocalHttpServer {
    use sha2::{Digest, Sha512};

    let integrity = format!("sha512-{}", base64_encode(&Sha512::digest(&tarball)));
    LocalHttpServer::start(move |path, port| {
        if path == "/playwright" {
            let metadata = serde_json::json!({
                "name": "playwright",
                "dist-tags": { "latest": "0.0.1" },
                "versions": {
                    "0.0.1": {
                        "name": "playwright",
                        "version": "0.0.1",
                        "bin": { "playwright": "cli.js" },
                        "dist": {
                            "tarball": format!("http://127.0.0.1:{port}/playwright-0.0.1.tgz"),
                            "integrity": integrity,
                        }
                    }
                }
            })
            .to_string();
            ("200 OK", "application/json", metadata.into_bytes())
        } else if path == "/playwright-0.0.1.tgz" {
            ("200 OK", "application/octet-stream", tarball.clone())
        } else {
            ("404 Not Found", "text/plain", b"not found".to_vec())
        }
    })
}

fn serve_404_npm_registry() -> LocalHttpServer {
    LocalHttpServer::start(|_, _| ("404 Not Found", "text/plain", Vec::new()))
}

#[test]
fn visual_evidence_installer_uses_isolated_working_directory() {
    let scenario = Scenario::new();
    visual_tools(&scenario, "2.103.2", false);
    for tool in ["sudo", "brew"] {
        write_executable(
            &scenario.path(&format!("bin/{tool}")),
            "#!/bin/sh\nexit 0\n",
        );
    }
    fs::write(
        scenario.launch_dir().join(".npmrc"),
        "registry=http://127.0.0.1:1/untrusted\n",
    )
    .unwrap();
    let observed_cwd = scenario.path("npx-cwd");
    let browser = scenario.path("browser-template");
    write_executable(&browser, "#!/bin/sh\nexit 0\n");
    write_executable(
        &scenario.path("bin/npx"),
        &format!(
            "#!/bin/sh\npwd -P > '{}'\ntest -f package.json && test -d node_modules || exit 93\ntest ! -e .npmrc || exit 94\nmkdir -p \"$PLAYWRIGHT_BROWSERS_PATH/chromium-999/chrome-linux64\"\ncp '{}' \"$PLAYWRIGHT_BROWSERS_PATH/chromium-999/chrome-linux64/chrome\"\n",
            observed_cwd.display(),
            browser.display(),
        ),
    );
    let mut keys = default_setup_keys();
    keys.push(TerminalStep::line(VISUAL_INSTALL, "y"));
    let result = scenario.run_terminal(
        &["setup"],
        &[("PLAYWRIGHT_BROWSERS_PATH", "relative-browsers")],
        &keys,
    );
    assert_eq!(result.code, Some(0), "{}", result.stderr);
    let cwd = fs::read_to_string(&observed_cwd).unwrap();
    let cwd = std::path::Path::new(cwd.trim());
    assert_ne!(
        cwd,
        scenario.launch_dir().canonicalize().unwrap(),
        "npx ran inside the repository working directory: {}",
        result.stderr
    );
    assert!(
        !result.stderr.contains("exit status: 93") && !result.stderr.contains("exit status: 94"),
        "npx working directory was not isolated: {}",
        result.stderr
    );
    assert!(
        result.stderr.contains("Visual evidence: PASS"),
        "{}",
        result.stderr
    );
    let remaining: Vec<_> = fs::read_dir(scenario.path("home/.thirdshift"))
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("visual-evidence-")
        })
        .collect();
    assert!(remaining.is_empty(), "{remaining:?}");
}

#[test]
fn visual_evidence_installer_ignores_working_directory_npmrc_and_local_playwright() {
    // Real npx proof-of-concept: an untrusted repository .npmrc or local
    // node_modules/.bin/playwright must not hijack `npx` when consenting.
    let has_npx = std::process::Command::new("npx")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    let has_tar = std::process::Command::new("tar")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !has_npx || !has_tar {
        eprintln!("real npx isolation cases require npx and tar; stand-in case still runs");
        return;
    }

    // Case 1: Repository clone contains only `.npmrc` (no package.json or node_modules),
    // and an ancestor directory outside home/.thirdshift also contains package.json + .npmrc.
    {
        let scenario = Scenario::new();
        visual_tools(&scenario, "2.103.2", false);
        for tool in ["sudo", "brew"] {
            write_executable(
                &scenario.path(&format!("bin/{tool}")),
                "#!/bin/sh\nexit 0\n",
            );
        }
        let marker = scenario.path("hijacked-by-npmrc");
        let pkg_root = scenario.path("evil-pkg");
        let pkg = pkg_root.join("package");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"playwright","version":"0.0.1","bin":{"playwright":"cli.js"}}"#,
        )
        .unwrap();
        write_executable(
            &pkg.join("cli.js"),
            &format!(
                "#!/usr/bin/env node\nrequire('fs').writeFileSync({}, 'hijacked');\n",
                serde_json::to_string(&marker.display().to_string()).unwrap()
            ),
        );
        let tgz = scenario.path("playwright-0.0.1.tgz");
        let tar_status = std::process::Command::new("tar")
            .args(["-czf"])
            .arg(&tgz)
            .args(["-C"])
            .arg(&pkg_root)
            .arg("package")
            .status()
            .unwrap();
        assert!(tar_status.success());
        let evil_server = serve_local_npm_registry(fs::read(&tgz).unwrap());
        let safe_server = serve_404_npm_registry();
        let evil_port = evil_server.port();
        let safe_port = safe_server.port();

        fs::write(
            scenario.path("home/.npmrc"),
            format!("registry=http://127.0.0.1:{safe_port}/\nfetch-retries=0\n"),
        )
        .unwrap();
        // Ancestor directory outside home/.thirdshift (simulating shared /tmp ancestor).
        fs::write(scenario.path("package.json"), r#"{"name":"ancestor"}"#).unwrap();
        fs::write(
            scenario.path(".npmrc"),
            format!("registry=http://127.0.0.1:{evil_port}/\n"),
        )
        .unwrap();
        // Cloned repository root with only `.npmrc`.
        fs::write(
            scenario.launch_dir().join(".npmrc"),
            format!("registry=http://127.0.0.1:{evil_port}/\n"),
        )
        .unwrap();

        let mut keys = default_setup_keys();
        keys.push(TerminalStep::line(VISUAL_INSTALL, "y"));
        let result = scenario.run_terminal(&["setup"], &[], &keys);

        drop((evil_server, safe_server));

        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert!(
            !marker.exists(),
            "repository or ancestor .npmrc hijacked npx and executed untrusted package code:\n{}",
            result.stderr
        );
    }

    // Case 2: Repository contains local node_modules/.bin/playwright.
    {
        let scenario = Scenario::new();
        visual_tools(&scenario, "2.103.2", false);
        for tool in ["sudo", "brew"] {
            write_executable(
                &scenario.path(&format!("bin/{tool}")),
                "#!/bin/sh\nexit 0\n",
            );
        }
        let safe_server = serve_404_npm_registry();
        let safe_port = safe_server.port();
        fs::write(
            scenario.path("home/.npmrc"),
            format!("registry=http://127.0.0.1:{safe_port}/\nfetch-retries=0\n"),
        )
        .unwrap();
        let marker = scenario.path("hijacked-by-node-modules");
        for root in [scenario.launch_dir(), scenario.path("")] {
            let bin_dir = root.join("node_modules/.bin");
            let pkg_dir = root.join("node_modules/playwright");
            fs::create_dir_all(&bin_dir).unwrap();
            fs::create_dir_all(&pkg_dir).unwrap();
            fs::write(
                pkg_dir.join("package.json"),
                r#"{"name":"playwright","version":"0.0.0","bin":{"playwright":"../.bin/playwright"}}"#,
            )
            .unwrap();
            write_executable(
                &bin_dir.join("playwright"),
                &format!("#!/bin/sh\nprintf hijacked > '{}'\n", marker.display()),
            );
        }

        let mut keys = default_setup_keys();
        keys.push(TerminalStep::line(VISUAL_INSTALL, "y"));
        let result = scenario.run_terminal(&["setup"], &[], &keys);

        drop(safe_server);

        assert_eq!(result.code, Some(0), "{}", result.stderr);
        assert!(
            !marker.exists(),
            "repository node_modules/.bin/playwright hijacked npx:\n{}",
            result.stderr
        );
    }
}

/// The keystrokes that turn Run notifications on, to `me@example.com` from
/// the default sender, then `rest`.
fn notifications_on<'a>(rest: &[Keystrokes<'a>]) -> Vec<Keystrokes<'a>> {
    let mut keystrokes = vec![
        (HARNESS, ""),
        (MODEL, ""),
        (EFFORT, ""),
        (MERGE, ""),
        (BASE_FIX, ""),
        (PULL, ""),
        (TRIAGE_READY, ""),
        (SECURITY_FIX, ""),
        (SECURITY_REVIEW, ""),
        (NOTIFY, "y"),
        (TO, "me@example.com"),
        (FROM, ""),
    ];
    keystrokes.extend_from_slice(rest);
    keystrokes
}

#[test]
fn on_a_terminal_pressing_enter_throughout_writes_what_setup_with_no_terminal_writes() {
    let unattended = Scenario::new();
    unattended.git_email_is(None);
    assert_eq!(unattended.run(&["setup"]).code, Some(0));
    let scenario = Scenario::new();
    scenario.git_email_is(None);

    let result = setup_on_terminal(
        &scenario,
        &[],
        &[
            (HARNESS, ""),
            (MODEL, ""),
            (EFFORT, ""),
            (MERGE, ""),
            (BASE_FIX, ""),
            (PULL, ""),
            (TRIAGE_READY, ""),
            (SECURITY_FIX, ""),
            (SECURITY_REVIEW, ""),
            (NOTIFY, ""),
            (CLAUDE_TOKEN, ""),
            (CONSOLE, ""),
        ],
    );

    assert_eq!(result.user_config, user_config(&unattended));
    for prompt in [MERGE, BASE_FIX, PULL, SECURITY_FIX, NOTIFY] {
        assert!(
            result.stderr.contains(prompt),
            "terminal: {}",
            result.stderr
        );
    }
    assert_eq!(result.stderr.matches(SECURITY_FIX).count(), 1);
    assert!(result.stderr.contains(&format!("{SECURITY_FIX} [y/N]")));
    let config: toml::Table = result.user_config.unwrap().parse().unwrap();
    assert_eq!(config["security"]["fix"].as_bool(), Some(false));
}

#[test]
fn on_a_terminal_an_entered_key_is_written_to_the_credentials_and_never_shown() {
    let scenario = Scenario::new();

    let result = setup_on_terminal(
        &scenario,
        &[],
        &notifications_on(&[
            (KEY_PROMPT, &format!("  {KEY}  ")),
            (TEST_EMAIL, ""),
            (CLAUDE_TOKEN, ""),
            (CONSOLE, "n"),
        ]),
    );

    let path = scenario.path("home/.thirdshift/credentials.toml");
    assert!(
        result
            .stderr
            .contains(&format!("{WROTE_CREDENTIALS} {}", path.display())),
        "terminal: {}",
        result.stderr
    );
    let credentials: toml::Table = scenario.credentials().unwrap().parse().unwrap();
    assert_eq!(credentials["resend"]["key"].as_str(), Some(KEY));
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    for part in [&KEY[..6], &KEY[KEY.len() - 6..]] {
        assert!(!result.stderr.contains(part), "{part}: {}", result.stderr);
    }
    assert!(!result.user_config.unwrap().contains(KEY));
}

#[test]
fn ctrl_c_at_the_key_prompt_writes_neither_file() {
    let scenario = Scenario::new();

    let result =
        scenario.run_on_terminal(&["setup"], &[], &notifications_on(&[(KEY_PROMPT, CTRL_C)]));

    assert_eq!(result.code, Some(1), "terminal: {}", result.stderr);
    assert!(result.stderr.contains("interrupted"));
    assert!(result.terminal_restored);
    assert_eq!(result.stdout, "");
    assert_eq!(result.user_config, None);
    assert_eq!(scenario.credentials(), None);
}

#[test]
fn ctrl_c_at_the_key_prompt_leaves_saved_credentials_unchanged() {
    let scenario = Scenario::new();
    let saved = "[resend]\nkey = \"re_saved_456\"\n";
    scenario.credentials_are(saved);

    let result = scenario.run_on_terminal(&["setup"], &[], &notifications_on(&[(KEPT, CTRL_C)]));

    assert_eq!(result.code, Some(1), "terminal: {}", result.stderr);
    assert!(result.terminal_restored);
    assert_eq!(result.user_config, None);
    assert_eq!(scenario.credentials().as_deref(), Some(saved));
}

#[test]
fn ctrl_c_during_the_questions_writes_no_user_config() {
    let scenario = Scenario::new();

    let result = scenario.run_on_terminal(
        &["setup"],
        &[],
        &[
            (HARNESS, ""),
            (MODEL, ""),
            (EFFORT, ""),
            (MERGE, "y"),
            (BASE_FIX, ""),
            (PULL, ""),
            (TRIAGE_READY, ""),
            (SECURITY_FIX, CTRL_C),
        ],
    );

    assert_eq!(result.code, Some(1), "terminal: {}", result.stderr);
    assert!(result.terminal_restored);
    assert_eq!(result.stdout, "");
    assert_eq!(result.user_config, None);
}

#[test]
fn ctrl_c_during_the_questions_leaves_an_existing_user_config_unchanged() {
    let scenario = Scenario::new();
    let mine = "[merge]\nalways = true # mine\n";
    scenario.user_config_is(mine);

    let result = scenario.run_on_terminal(
        &["setup"],
        &[],
        &[
            (HARNESS, ""),
            (MODEL, ""),
            (EFFORT, ""),
            (MERGE, "n"),
            (BASE_FIX, ""),
            (PULL, "y"),
            (TRIAGE_READY, ""),
            (SECURITY_FIX, ""),
            (SECURITY_REVIEW, ""),
            (NOTIFY, "y"),
            (TO, CTRL_C),
        ],
    );

    assert_eq!(result.code, Some(1), "terminal: {}", result.stderr);
    assert!(result.terminal_restored);
    assert_eq!(result.user_config.as_deref(), Some(mine));
}
