use super::*;

#[test]
fn console_changes_do_not_wait_for_theme_fallback_log_lock() {
    let home = tempfile::tempdir().unwrap();
    let (config, _) = select_eta(home.path());
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home.path());
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let response = client
        .get(format!("{}/events", console.address))
        .send()
        .unwrap();
    let mut stream = BufReader::new(response);
    // Drain the first notice and the initial live-work watcher refresh.
    assert!(sse_event(&mut stream).contains("event: commands"));
    assert!(sse_event(&mut stream).contains("event: commands"));

    let log = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(home.path().join(".thirdshift/console.log"))
        .unwrap();
    log.lock().unwrap();
    let text = fs::read_to_string(&config).unwrap();
    let next = config.with_extension("next");
    fs::write(&next, text.replace("\"eta\"", "\"does-not-exist\"")).unwrap();
    fs::rename(next, config).unwrap();

    assert!(sse_event(&mut stream).contains("event: commands"));
    drop(log);
}

fn cli(home: &Path, arguments: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_thirdshift"))
        .args(arguments)
        .env("HOME", home)
        .output()
        .unwrap()
}

const ETA: &str = r##"{"name":"eta","base":"press-dark","tokens":{"bg":"#123456"}}"##;
const INVALID_ETA: &str = r#"{"name":"eta","tokens":{"body-size":"huge"}}"#;
const MISSING_REASON: &str = "No such file or directory";
const INVALID_REASON: &str = "invalid Theme token body-size";

#[test]
fn unavailable_selected_theme_warns_when_inspecting_user_config() {
    let home = tempfile::tempdir().unwrap();
    let (_, theme) = select_eta(home.path());
    fs::remove_file(theme).unwrap();

    let output = cli(home.path(), &["config", "console.theme"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("console.theme = \"eta\""));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Console Theme \"eta\"") && stderr.contains(MISSING_REASON));
    assert_eq!(stderr.lines().count(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn unavailable_selected_theme_does_not_require_writable_stderr() {
    let home = tempfile::tempdir().unwrap();
    let (_, theme) = select_eta(home.path());
    fs::remove_file(theme).unwrap();
    let full = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_thirdshift"))
        .args(["console", "sections", "--json"])
        .env("HOME", home.path())
        .stderr(Stdio::from(full))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", output.status);
    let settings: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(settings["theme"], "focus-auto");
}

#[test]
fn unavailable_selected_theme_is_logged_when_console_log_recovers() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".thirdshift");
    let log = root.join("console.log");
    fs::create_dir_all(&log).unwrap();
    fs::write(
        root.join("config.toml"),
        "[console]\nport = 0\ntheme = \"eta\"\n",
    )
    .unwrap();
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home.path());
    fs::remove_dir(log).unwrap();

    let look: Value = console.get("/api/v1/look").json().unwrap();
    assert_eq!(look["theme"], "focus-auto");
    let events: Vec<Value> = console.get("/api/v1/console-log").json().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["event"], "theme-fallback");
    let message = events[0]["message"].as_str().unwrap();
    assert!(message.contains("Console Theme \"eta\"") && message.contains(MISSING_REASON));
}

fn select_eta(home: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let config = home.join(".thirdshift/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[console]\nport = 0\n").unwrap();
    let source = home.join("eta.json");
    fs::write(&source, ETA).unwrap();
    for args in [
        &["console", "theme", "import", source.to_str().unwrap()][..],
        &["console", "theme", "eta"],
    ] {
        let output = cli(home, args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    (config, home.join(".thirdshift/console/themes/eta.json"))
}

#[test]
fn unavailable_selected_theme_does_not_block_cli_or_recovery() {
    for (document, reason) in [(None, MISSING_REASON), (Some(INVALID_ETA), INVALID_REASON)] {
        let home = tempfile::tempdir().unwrap();
        let (config, theme) = select_eta(home.path());
        let original = fs::read_to_string(&config).unwrap();
        if let Some(document) = document {
            fs::write(&theme, document).unwrap();
        } else {
            fs::remove_file(&theme).unwrap();
        }
        for args in [&["status"][..], &["console", "sections", "--json"]] {
            let output = cli(home.path(), args);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{args:?}: {stderr}");
            let warnings: Vec<_> = stderr.lines().filter(|line| line.contains("eta")).collect();
            assert_eq!(warnings.len(), 1, "{stderr}");
            assert!(warnings[0].contains(reason), "{stderr}");
            if args[0] == "console" {
                let settings: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(settings["theme"], "focus-auto");
            }
        }
        for name in ["eta", "does-not-exist"] {
            let output = cli(home.path(), &["console", "theme", name]);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success());
            assert!(
                stderr.contains(&format!("unknown or invalid Console Theme {name}:")),
                "{stderr}"
            );
        }
        assert_eq!(fs::read_to_string(&config).unwrap(), original);
        let output = cli(home.path(), &["console", "theme", "focus-auto"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            fs::read_to_string(&config).unwrap(),
            original.replace("eta", "focus-auto")
        );
    }
}

#[test]
fn unavailable_selected_theme_falls_back_on_a_running_console() {
    let home = tempfile::tempdir().unwrap();
    let (config, theme) = select_eta(home.path());
    let original = fs::read_to_string(&config).unwrap();
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home.path());
    let assert_theme = |expected| {
        let response = console.get("/");
        assert_eq!(response.status(), 200);
        assert!(
            response
                .text()
                .unwrap()
                .contains(&format!("data-theme=\"{expected}\""))
        );
        for path in ["/look", "/api/v1/look"] {
            let response = console.get(path);
            assert_eq!(response.status(), 200, "{path}");
            let look: Value = response.json().unwrap();
            assert_eq!(look["theme"], expected, "{path}");
        }
        let css = console.get("/assets/user-themes.css");
        assert_eq!(css.status(), 200);
        assert_eq!(
            css.text().unwrap().contains("data-theme=\"eta\""),
            expected == "eta"
        );
    };
    assert_theme("eta");
    for (document, reason, expected_warnings) in [
        (None, MISSING_REASON, 1),
        (Some(INVALID_ETA), INVALID_REASON, 2),
    ] {
        if let Some(document) = document {
            fs::write(&theme, document).unwrap();
        } else {
            fs::remove_file(&theme).unwrap();
        }
        for _ in 0..3 {
            assert_theme("focus-auto");
        }
        let look: Value = console.get("/look").json().unwrap();
        let client = reqwest::blocking::Client::new();
        for path in ["/theme", "/api/v1/theme"] {
            for name in ["eta", "does-not-exist"] {
                let response = client
                    .post(format!("{}{path}", console.address))
                    .header("x-csrf-token", look["csrf"].as_str().unwrap())
                    .form(&[("theme", name)])
                    .send()
                    .unwrap();
                assert!(response.status().is_client_error(), "{path}");
                let body = response.text().unwrap();
                assert!(
                    body.contains(&format!("unknown or invalid Console Theme {name}:")),
                    "{path}: {body}"
                );
            }
        }
        let events: Vec<Value> = console.get("/api/v1/console-log").json().unwrap();
        let fallbacks: Vec<_> = events
            .iter()
            .filter(|event| event["event"] == "theme-fallback")
            .collect();
        assert_eq!(fallbacks.len(), expected_warnings);
        let message = fallbacks.last().unwrap()["message"].as_str().unwrap();
        assert!(
            message.contains("eta") && message.contains(reason),
            "{message}"
        );
        assert_eq!(fs::read_to_string(&config).unwrap(), original);
        fs::write(&theme, ETA).unwrap();
        assert_theme("eta");
    }
}

#[test]
fn custom_theme_cli_round_trip_defaults_validation_and_log() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let source = home.path().join("theme.json");
    fs::write(&source, r##"{"name":"my-night","base":"press-dark","tokens":{"bg":"#123456","font-body":"my-font.woff2, sans-serif"}}"##).unwrap();
    let imported = cli(
        home.path(),
        &["console", "theme", "import", source.to_str().unwrap()],
    );
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );
    let exported = cli(home.path(), &["console", "theme", "export", "my-night"]);
    assert!(
        exported.status.success(),
        "{}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let theme: Value = serde_json::from_slice(&exported.stdout).unwrap();
    assert_eq!(theme["tokens"]["bg"], "#123456");
    assert_eq!(theme["tokens"]["body-size"], "13px");
    assert_eq!(theme["tokens"]["font-body"], "my-font.woff2, sans-serif");
    assert_eq!(theme["tokens"]["tag-ci-green-bg"], "var(--tag-ready-bg)");
    assert_eq!(
        theme["tokens"]["tag-ci-green-text"],
        "var(--tag-ready-text)"
    );
    assert_eq!(
        serde_json::from_slice::<Value>(
            &fs::read(home.path().join(".thirdshift/console/themes/my-night.json")).unwrap()
        )
        .unwrap(),
        theme
    );
    fs::write(&source, &exported.stdout).unwrap();
    assert!(
        cli(
            home.path(),
            &["console", "theme", "import", source.to_str().unwrap()]
        )
        .status
        .success()
    );
    assert_eq!(
        cli(home.path(), &["console", "theme", "export", "my-night"]).stdout,
        exported.stdout
    );
    assert!(
        cli(home.path(), &["console", "theme", "my-night"])
            .status
            .success()
    );
    let listed = cli(home.path(), &["console", "theme", "list", "--json"]);
    assert!(
        serde_json::from_slice::<Value>(&listed.stdout)
            .unwrap()
            .as_array()
            .unwrap()
            .contains(&json!("my-night"))
    );
    for (key, value) in [
        ("unknown", "red"),
        ("bg", "url(https://example.test)"),
        ("body-size", "huge"),
        ("activity-motion", "spin 1s infinite"),
    ] {
        fs::write(
            &source,
            serde_json::to_vec(&json!({"name":"bad", "tokens":{key:value}})).unwrap(),
        )
        .unwrap();
        let result = cli(
            home.path(),
            &["console", "theme", "import", source.to_str().unwrap()],
        );
        assert!(!result.status.success(), "accepted {key}={value}");
        assert!(String::from_utf8_lossy(&result.stderr).contains(key));
    }
    let events: Value =
        serde_json::from_slice(&cli(home.path(), &["console", "log", "--json"]).stdout).unwrap();
    assert!(
        events
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event"] == "theme-saved")
    );
}

#[test]
fn custom_theme_http_round_trip_and_fonts_are_confined() {
    use std::os::unix::fs::symlink;
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home.path());
    let settings: Value = console.get("/look").json().unwrap();
    let csrf = settings["csrf"].as_str().unwrap();
    let client = reqwest::blocking::Client::new();
    let post = |text: String, token: &str| {
        client
            .post(format!("{}/themes", console.address))
            .header("x-csrf-token", token)
            .header("content-type", "application/json")
            .body(text)
            .send()
            .unwrap()
    };
    let theme = json!({"name":"http-theme","base":"garden-light","tokens":{"font-body":"custom.woff2, serif", "font-head":"Unknown Family, system-ui"}});
    assert_eq!(post(theme.to_string(), "wrong").status(), 403);
    let saved = post(theme.to_string(), csrf);
    assert_eq!(saved.status(), 200);
    let saved: Value = saved.json().unwrap();
    assert_eq!(
        post(saved.to_string(), csrf).json::<Value>().unwrap(),
        saved
    );
    assert_eq!(
        console.get("/themes/http-theme").json::<Value>().unwrap(),
        saved
    );
    assert_eq!(
        serde_json::from_slice::<Value>(
            &cli(home.path(), &["console", "theme", "export", "http-theme"]).stdout
        )
        .unwrap(),
        saved
    );
    let themes = home.path().join(".thirdshift/console/themes");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(themes.join("http-theme.json")).unwrap())
            .unwrap(),
        saved
    );
    assert!(
        console.get("/look").json::<Value>().unwrap()["themes"]
            .as_array()
            .unwrap()
            .contains(&json!("http-theme"))
    );
    for invalid in [
        json!({"name":"../escape"}),
        json!({"name":"invalid", "tokens":{"bg":"red;display:none"}}),
        json!({"name":"invalid", "tokens":{"font-body":"url(evil)"}}),
        json!({"name":"invalid", "unknown":true}),
    ] {
        assert_eq!(post(invalid.to_string(), csrf).status(), 400);
    }
    fs::create_dir_all(themes.join("fonts")).unwrap();
    for (name, kind) in [
        ("custom.woff2", "font/woff2"),
        ("other.woff", "font/woff"),
        ("other.ttf", "font/ttf"),
        ("other.otf", "font/otf"),
    ] {
        fs::write(themes.join("fonts").join(name), b"font fixture").unwrap();
        let response = console.get(&format!("/assets/user-fonts/{name}"));
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], kind);
        assert_eq!(response.bytes().unwrap(), b"font fixture"[..]);
    }
    fs::write(themes.join("fonts/not-font.txt"), "secret").unwrap();
    let outside = home.path().join("outside.woff2");
    fs::write(&outside, "secret").unwrap();
    symlink(&outside, themes.join("fonts/escape.woff2")).unwrap();
    fs::create_dir(themes.join("fonts/directory.woff2")).unwrap();
    for path in [
        "not-font.txt",
        "escape.woff2",
        "directory.woff2",
        "%2e%2e%2foutside.woff2",
        "nested/other.woff",
    ] {
        assert_eq!(
            console.get(&format!("/assets/user-fonts/{path}")).status(),
            404,
            "{path}"
        );
    }
    let css = console.get("/assets/user-themes.css").text().unwrap();
    assert!(css.contains("url(\"/assets/user-fonts/custom.woff2\")"));
    assert!(css.contains("--font-head: system-ui, sans-serif;"));
    assert!(!css.contains("Unknown Family"));
    assert!(css.contains("color-scheme: light;"));
    fs::rename(themes.join("fonts"), home.path().join("moved-fonts")).unwrap();
    symlink(home.path().join("moved-fonts"), themes.join("fonts")).unwrap();
    assert_eq!(console.get("/assets/user-fonts/custom.woff2").status(), 404);
    let events: Value =
        serde_json::from_slice(&cli(home.path(), &["console", "log", "--json"]).stdout).unwrap();
    assert!(
        events
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event"] == "theme-saved"
                && event["email"] == "localhost (no sign-in)")
    );
}

#[test]
fn built_in_theme_exports_can_be_imported_without_replacing_built_ins() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let source = home.path().join("builtin.json");
    for name in ["focus-auto", "garden-light", "factory-dark"] {
        let exported = cli(home.path(), &["console", "theme", "export", name]);
        assert!(exported.status.success());
        fs::write(&source, &exported.stdout).unwrap();
        let imported = cli(
            home.path(),
            &["console", "theme", "import", source.to_str().unwrap()],
        );
        assert!(
            imported.status.success(),
            "{}",
            String::from_utf8_lossy(&imported.stderr)
        );
        assert_eq!(imported.stdout, exported.stdout);
        let mut changed: Value = serde_json::from_slice(&exported.stdout).unwrap();
        changed["tokens"]["bg"] = json!("#123456");
        fs::write(&source, changed.to_string()).unwrap();
        assert!(
            !cli(
                home.path(),
                &["console", "theme", "import", source.to_str().unwrap()]
            )
            .status
            .success()
        );
    }
    let listed: Value =
        serde_json::from_slice(&cli(home.path(), &["console", "theme", "list", "--json"]).stdout)
            .unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 18);
}

#[test]
fn look_cli_preserves_other_settings_and_comments() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let path = home.path().join(".thirdshift/config.toml");
    let original = "# my machine\n[console] # reader\nport = 0 # local\nallowed_emails = [\"owner@example.test\"] # access\ntheme = \"focus-auto\" # look\n\n[merge]\nalways = true # keep\n";
    fs::write(&path, original).unwrap();
    let output = cli(home.path(), &["console", "theme", "garden-dark"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        original.replace("focus-auto", "garden-dark")
    );
    let output = cli(
        home.path(),
        &[
            "console", "sections", "--hide", "done", "--hide", "resolved",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = cli(
        home.path(),
        &["console", "sections", "--show", "done", "--json"],
    );
    assert!(output.status.success());
    let settings: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(settings["hidden_sections"], json!(["resolved"]));
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("allowed_emails = [\"owner@example.test\"] # access"));
    assert!(text.contains("always = true # keep"));
    let output = cli(home.path(), &["console", "log", "--json"]);
    assert!(output.status.success());
    let events: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(events.as_array().unwrap().len(), 3);
    assert!(
        events
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["email"].as_str().unwrap().starts_with("CLI:"))
    );
    let output = cli(home.path(), &["console", "theme", "list", "--json"]);
    let themes: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(themes.as_array().unwrap().len(), 18);
}

#[test]
fn page_can_only_write_look_keys_with_csrf() {
    let home = tempfile::tempdir().unwrap();
    configure(home.path());
    let console = Console::start(Path::new(env!("CARGO_BIN_EXE_thirdshift")), home.path());
    let response = console.get("/look");
    assert_eq!(response.status(), 200);
    let look: Value = response.json().unwrap();
    let client = reqwest::blocking::Client::new();
    let post = |path: &str, body: &str, csrf: &str| {
        client
            .post(format!("{}{path}", console.address))
            .header("x-csrf-token", csrf)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body.to_owned())
            .send()
            .unwrap()
    };
    assert_eq!(post("/theme", "theme=press-dark", "wrong").status(), 403);
    let csrf = look["csrf"].as_str().unwrap();
    let before = fs::read_to_string(home.path().join(".thirdshift/config.toml")).unwrap();
    for (path, body) in [
        (
            "/theme",
            "theme=press-dark&allowed_emails=attacker%40example.test",
        ),
        ("/sections", "hide=done&port=9000"),
        ("/theme", "theme=unknown-dark"),
        ("/sections", "hide=unknown"),
    ] {
        assert!(
            post(path, body, csrf).status().is_client_error(),
            "{path}: {body}"
        );
        assert_eq!(
            fs::read_to_string(home.path().join(".thirdshift/config.toml")).unwrap(),
            before
        );
    }
    assert_eq!(post("/theme", "theme=press-dark", csrf).status(), 200);
    assert_eq!(post("/sections", "hide=done,resolved", csrf).status(), 200);
    let look: Value = console.get("/look").json().unwrap();
    assert_eq!(look["theme"], "press-dark");
    assert_eq!(look["hidden_sections"], json!(["done", "resolved"]));
    let output = cli(home.path(), &["console", "log", "--json"]);
    let events: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(events.as_array().unwrap().len(), 2);
    assert!(
        events
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["email"] == "localhost (no sign-in)")
    );
}
