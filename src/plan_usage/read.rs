//! Official non-billed reads of a Harness's Plan usage and account, run on
//! demand: `codex app-server`'s `account/rateLimits/read`, `muse serve`'s
//! `usage/refresh` and `account/read`, and the local `/usage` commands in
//! Claude Code and Antigravity. Claude also reports its account status.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::observation::{Exhausted, Window, from_percent, milliseconds, seconds, token};
use super::store::{Credits, ExecutableStamp, State};
use crate::harness::Harness;

mod slash;

/// How long one read may take before thirdshift gives up on it.
const TIMEOUT: Duration = Duration::from_secs(10);

/// The Harnesses with a non-billed read.
pub const READABLE: [Harness; 4] = [Harness::Claude, Harness::Codex, Harness::Muse, Harness::Agy];

/// The Harnesses whose read says how much of their Plan windows is used,
/// which routing refreshes before choosing a route.
pub const WINDOWED: [Harness; 4] = READABLE;

/// What one Harness's read answered, before it is taken into the saved
/// state under the snapshot's lock.
pub enum Reading {
    Codex(Result<Value>, Option<bool>),
    Muse(Result<BTreeMap<i64, Value>>),
    Claude(Option<Value>, Option<slash::Reading>),
    Agy(slash::Reading),
}

/// One scheduled read. Claude's account status can still be read when
/// its `/usage` command has been disabled.
#[derive(Clone, Copy)]
pub(super) struct Probe {
    pub harness: Harness,
    usage: bool,
}

impl Probe {
    pub(super) fn available(harness: Harness, state: Option<&State>) -> Option<Self> {
        if !READABLE.contains(&harness) {
            return None;
        }
        let usage = can_read_usage(harness, state);
        (usage || harness == Harness::Claude).then_some(Self { harness, usage })
    }

    pub(super) fn read(self) -> (Harness, Reading) {
        let harness = self.harness;
        let reading = match harness {
            Harness::Codex => match codex() {
                Ok(result) => Reading::Codex(Ok(result), None),
                Err(error) => Reading::Codex(Err(error), codex_signed_in()),
            },
            Harness::Muse => Reading::Muse(muse()),
            Harness::Claude => {
                Reading::Claude(claude().ok(), self.usage.then(|| slash::read(harness)))
            }
            Harness::Agy => Reading::Agy(slash::read(harness)),
            Harness::Grok | Harness::OpenCode | Harness::Kimi => {
                unreachable!("only readable Harnesses are scheduled")
            }
        };
        (harness, reading)
    }
}

impl Reading {
    /// Take the answer into `state`. A Harness whose read failed keeps what
    /// was saved, with whether it is signed in when the CLI can say.
    pub fn apply(self, state: &mut State, now: DateTime<Utc>) {
        state.read_at = Some(now);
        match self {
            Self::Codex(Ok(result), _) => take_codex(state, &result, now),
            Self::Codex(Err(_), signed) => signed_in(state, signed),
            Self::Muse(responses) => {
                state.read_error = responses
                    .and_then(|responses| take_muse(state, &responses, now))
                    .err()
                    .map(|error| super::store::one_line_read_error(&error.to_string()));
            }
            Self::Claude(status, windows) => {
                if let Some(status) = status {
                    take_claude(state, &status);
                }
                if let Some(windows) = windows {
                    windows.apply(state, "claude /usage");
                }
            }
            Self::Agy(windows) => windows.apply(state, "agy /usage"),
        }
    }
}

/// A CLI that ran a model turn may be probed again once it is replaced.
fn can_read_usage(harness: Harness, state: Option<&State>) -> bool {
    let Some(blocked) = state.and_then(|state| state.blocked_read_executable) else {
        return true;
    };
    executable(harness).is_ok_and(|(_, stamp)| stamp != blocked)
}

fn executable(harness: Harness) -> Result<(PathBuf, ExecutableStamp)> {
    let path = crate::process::find_executable(harness.name())
        .with_context(|| format!("{} is not on PATH", harness.name()))?;
    let path = std::path::absolute(path)?;
    let metadata = path.metadata()?;
    let stamp = ExecutableStamp {
        device: metadata.dev(),
        inode: metadata.ino(),
        modified_at: metadata.modified()?.into(),
    };
    Ok((path, stamp))
}

fn signed_in(state: &mut State, signed_in: Option<bool>) {
    if signed_in.is_some() {
        state.account.get_or_insert_default().signed_in = signed_in;
    }
}

/// Short display text from a read, without control characters.
fn text(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) => number.to_string(),
        Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => return None,
    };
    (!text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)).then_some(text)
}

fn codex() -> Result<Value> {
    let mut responses = rpc(
        "codex",
        &["app-server"],
        &[
            json!({"method": "initialize", "id": 0, "params": {"clientInfo": client()}}),
            json!({"method": "initialized"}),
            json!({"method": "account/rateLimits/read", "id": 1}),
        ],
        &[1],
    )?;
    let response = responses.remove(&1).context("no rate-limits answer")?;
    if !response["error"].is_null() {
        bail!("codex app-server refused the read");
    }
    Ok(response["result"].clone())
}

fn codex_signed_in() -> Option<bool> {
    let mut child = Command::new("codex")
        .args(["login", "status"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(status) = child.try_wait().ok()? {
            return Some(status.success());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn codex_windows(limits: &Value, prefix: &str) -> Vec<Window> {
    ["primary", "secondary"]
        .into_iter()
        .filter(|name| limits[*name].is_object())
        .filter_map(|name| {
            let reported = &limits[name];
            let mut window = Window::named(&format!("{prefix}{name}"))?;
            window.used_percent = from_percent(&reported["usedPercent"]);
            window.duration_minutes = reported["windowDurationMins"].as_u64();
            window.resets_at = seconds(&reported["resetsAt"]);
            Some(window)
        })
        .collect()
}

/// The first of `key` found on the answer or its `rateLimits`.
fn either<'a>(result: &'a Value, key: &str) -> &'a Value {
    if result[key].is_null() {
        &result["rateLimits"][key]
    } else {
        &result[key]
    }
}

fn take_codex(state: &mut State, result: &Value, now: DateTime<Utc>) {
    let limits = if result["rateLimits"].is_object() {
        &result["rateLimits"]
    } else {
        result
    };
    let mut windows = codex_windows(limits, "");
    for (id, limits) in result["rateLimitsByLimitId"]
        .as_object()
        .into_iter()
        .flatten()
    {
        let more = codex_windows(limits, &format!("{id}-"));
        let same = more.len() == windows.len()
            && more.iter().zip(&windows).all(|(more, window)| {
                (more.used_percent, more.resets_at) == (window.used_percent, window.resets_at)
            });
        if !same {
            windows.extend(more);
        }
    }
    state.windows = windows;
    state.observed_at = Some(now);
    state.source = Some("codex app-server".into());
    let account = state.account.get_or_insert_default();
    account.signed_in = Some(true);
    account.plan = token(either(result, "planType")).or(account.plan.take());
    account.id = text(&result["accountId"]).or(account.id.take());
    let credits = either(result, "credits");
    if credits.is_object() {
        state.credits = Some(Credits {
            has_credits: credits["hasCredits"].as_bool(),
            balance: text(&credits["balance"]),
        });
    }
    state.ordinary_usage_allowed = either(result, "ordinaryUsageAllowed").as_bool();
    state.spend_control_reached =
        either(result, "spendControlReached")
            .as_bool()
            .or(either(result, "individualLimit")["spendControlReached"].as_bool());
    let full = state
        .windows
        .iter()
        .find(|window| window.used_percent.is_some_and(|used| used >= 100.0))
        .cloned();
    // Codex asks clients not to infer recovery from percentages or reset
    // times: only its own word clears a recorded limit.
    let refused =
        state.ordinary_usage_allowed == Some(false) || state.spend_control_reached == Some(true);
    if refused || (state.ordinary_usage_allowed.is_none() && full.is_some()) {
        state.exhaust(
            &Exhausted {
                window: full.as_ref().map(|window| window.name.clone()),
                resets_at: full.and_then(|window| window.resets_at),
                overage: None,
            },
            now,
        );
    } else if state.ordinary_usage_allowed == Some(true) {
        state.cooldown = None;
    }
}

fn muse() -> Result<BTreeMap<i64, Value>> {
    // `muse schema generate-ts --out DIR --experimental` (1.4.24):
    // `usage/read` only returns this host's last observation. A fresh
    // serve host needs `usage/refresh` to fetch one without a model call.
    rpc(
        "muse",
        &["serve"],
        &[
            json!({"jsonrpc": "2.0", "method": "initialize", "id": 0, "params": {
                "clientInfo": client(), "capabilities": {"experimentalApi": true}
            }}),
            json!({"jsonrpc": "2.0", "method": "initialized"}),
            json!({"jsonrpc": "2.0", "method": "usage/refresh", "id": 1}),
            json!({"jsonrpc": "2.0", "method": "account/read", "id": 2}),
        ],
        &[1, 2],
    )
}

fn muse_usage(response: Option<&Value>) -> Result<(&Value, Vec<Window>)> {
    let response = response.context("muse serve gave no usage answer")?;
    if !response["error"].is_null() {
        bail!(
            "{}",
            text(&response["error"]["message"])
                .unwrap_or_else(|| "muse serve refused the usage read".into())
        );
    }
    let usage = &response["result"]["usage"];
    let mut windows = Vec::new();
    for name in ["window", "weekly"] {
        let reported = &usage[name];
        if !reported.is_object() {
            continue;
        }
        let mut window = Window::named(name).expect("a fixed window name");
        window.used_percent = from_percent(&reported["usedPercent"]);
        window.resets_at = milliseconds(&reported["resetsAtMs"]);
        window.duration_minutes = reported["windowDurationMins"].as_u64();
        windows.push(window);
    }
    if !windows.iter().any(|window| window.used_percent.is_some()) {
        bail!("muse serve returned no usage data");
    }
    Ok((usage, windows))
}

fn take_muse(
    state: &mut State,
    responses: &BTreeMap<i64, Value>,
    now: DateTime<Utc>,
) -> Result<()> {
    if let Some(response) = responses.get(&2) {
        let result = &response["result"];
        let account = if result["account"].is_object() {
            &result["account"]
        } else {
            result
        };
        if account.is_object() {
            let saved = state.account.get_or_insert_default();
            saved.label = text(&account["label"]).or(saved.label.take());
            saved.signed_in = match account["credentialRequired"].as_bool() {
                // Keyless gateways need no login even with a loggedOut lane.
                Some(false) => Some(true),
                required => muse_state_signed_in(&account["state"])
                    .or(required.map(|required| !required))
                    .or(saved.signed_in),
            };
        }
    }
    let (usage, windows) = muse_usage(responses.get(&1))?;
    let observed = milliseconds(&usage["observedAtMs"])
        .filter(|observed| *observed <= now)
        .unwrap_or(now);
    let newer = state.observed_at.is_none_or(|saved| observed >= saved);
    if newer {
        state.windows = windows;
        state.observed_at = Some(observed);
        state.source = Some("muse serve".into());
        let full = state
            .windows
            .iter()
            .filter(|window| {
                window.used_percent.is_some_and(|used| used >= 100.0) && !window.reset_by(now)
            })
            .max_by_key(|window| window.resets_at)
            .cloned();
        match full {
            Some(window) => state.exhaust(
                &Exhausted {
                    window: Some(window.name),
                    resets_at: window.resets_at,
                    overage: None,
                },
                now,
            ),
            None if state
                .cooldown
                .as_ref()
                .is_some_and(|cooldown| cooldown.since < observed) =>
            {
                state.cooldown = None
            }
            None => {}
        }
    }
    if let Some(tier) = token(&usage["tier"]) {
        state.account.get_or_insert_default().plan = Some(tier);
    }
    Ok(())
}

/// What Muse's account `state` says about signing in, when it says
/// anything: a signed-out or credential-wanting state is signed out.
fn muse_state_signed_in(state: &Value) -> Option<bool> {
    let state: String = token(state)?
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| character.to_ascii_lowercase())
        .collect();
    match state.as_str() {
        "signedout" | "loggedout" | "unauthenticated" | "credentialrequired" | "none" => {
            Some(false)
        }
        "signedin" | "loggedin" | "authenticated" | "ready" | "envkey" | "apikey"
        | "accountlogin" => Some(true),
        _ => None,
    }
}

fn claude() -> Result<Value> {
    let output = output_within(
        "claude",
        Command::new("claude").args(["auth", "status", "--json"]),
    )?;
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn take_claude(state: &mut State, status: &Value) {
    let Some(logged_in) = status["loggedIn"].as_bool() else {
        return;
    };
    let account = state.account.get_or_insert_default();
    account.signed_in = Some(logged_in);
    if logged_in {
        account.plan = token(&status["subscriptionType"]).or(account.plan.take());
        account.tier = token(&status["planTier"]).or(account.tier.take());
        account.label = text(&status["email"]).or(account.label.take());
        account.organization = text(&status["orgId"]).or(account.organization.take());
    }
}

fn client() -> Value {
    json!({"name": "thirdshift", "title": "thirdshift", "version": env!("CARGO_PKG_VERSION")})
}

/// Keep stdout and the exit status if `cli` ends within the timeout.
fn output_within(cli: &str, command: &mut Command) -> Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("could not run {cli}"))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = sender.send(stdout.read_to_end(&mut bytes).map(|_| bytes));
    });
    let deadline = Instant::now() + TIMEOUT;
    let output = (|| -> Result<Output> {
        let stdout = receiver.recv_timeout(TIMEOUT)??;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Output {
                    status,
                    stdout,
                    stderr: Vec::new(),
                });
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                bail!("{cli} did not exit in time");
            }
            std::thread::sleep(remaining.min(Duration::from_millis(20)));
        }
    })();
    if output.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    output.with_context(|| format!("{cli} did not produce a completed response"))
}

/// Send JSON-RPC `requests`, one per line with the caller's envelope, to
/// `cli args` on stdin, and collect the responses whose ids are in `wanted`
/// until they have all come, the server ends or the timeout passes.
fn rpc(
    cli: &str,
    args: &[&str],
    requests: &[Value],
    wanted: &[i64],
) -> Result<BTreeMap<i64, Value>> {
    let mut child = Command::new(cli)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("could not run {cli}"))?;
    let stdout = child.stdout.take().expect("piped stdout");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut stdin = child.stdin.take().expect("piped stdin");
    for request in requests {
        if writeln!(stdin, "{request}").is_err() {
            break;
        }
    }
    let _ = stdin.flush();
    let deadline = Instant::now() + TIMEOUT;
    let mut responses = BTreeMap::new();
    while wanted.iter().any(|id| !responses.contains_key(id)) {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(line) = receiver.recv_timeout(left) else {
            break;
        };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(id) = message["id"].as_i64().filter(|id| wanted.contains(id))
            && (message.get("result").is_some() || message.get("error").is_some())
        {
            responses.insert(id, message);
        }
    }
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    if responses.is_empty() {
        bail!("{cli} {} gave no answer", args.join(" "));
    }
    Ok(responses)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muse_route_stays_held_after_the_shorter_of_two_full_windows_resets() {
        use crate::plan_usage::route::{Route, Routing};

        let now = Utc::now();
        let short_reset = now + chrono::TimeDelta::minutes(20);
        let weekly_reset = now + chrono::TimeDelta::days(1);
        let responses = BTreeMap::from([(
            1,
            json!({"id": 1, "result": {"usage": {
                "tier": "pro", "observedAtMs": now.timestamp_millis(),
                "window": {"usedPercent": 103, "resetsAtMs": short_reset.timestamp_millis(), "windowDurationMins": 300},
                "weekly": {"usedPercent": 100, "resetsAtMs": weekly_reset.timestamp_millis()}
            }}}),
        )]);
        let mut state = State::default();
        take_muse(&mut state, &responses, now).unwrap();
        let availability = state.availability(
            &Route::named(Harness::Muse),
            &Routing::default(),
            true,
            short_reset + chrono::TimeDelta::seconds(1),
        );
        assert!(availability.limited(), "{availability:?}");
    }

    #[test]
    fn codex_refusal_records_a_limit_and_its_permission_clears_one() {
        let now = Utc::now();
        let mut state = State::default();
        take_codex(
            &mut state,
            &json!({
                "accountId": "acct-1", "planType": "pro", "ordinaryUsageAllowed": false,
                "rateLimits": {
                    "primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": 1_900_000_000},
                    "secondary": {"usedPercent": 40, "windowDurationMins": 10080}
                },
                "credits": {"hasCredits": true, "balance": "12.50"}
            }),
            now,
        );
        let cooldown = state.cooldown.clone().unwrap();
        assert_eq!(cooldown.window.as_deref(), Some("primary"));
        assert_eq!(cooldown.until.timestamp(), 1_900_000_000);
        assert_eq!(state.account.as_ref().unwrap().plan.as_deref(), Some("pro"));
        assert_eq!(
            state.credits.as_ref().unwrap().balance.as_deref(),
            Some("12.50")
        );
        take_codex(
            &mut state,
            &json!({"ordinaryUsageAllowed": true, "rateLimits": {"primary": {"usedPercent": 3}}}),
            now,
        );
        assert_eq!(state.cooldown, None);
    }

    #[test]
    fn muse_usage_and_account_are_taken_and_an_older_reading_never_replaces_a_newer() {
        let now = Utc::now();
        let mut state = State::default();
        let responses = BTreeMap::from([
            (
                1,
                json!({"id": 1, "result": {"usage": {
                    "tier": "pro", "observedAtMs": now.timestamp_millis() - 1000,
                    "window": {"usedPercent": 30, "resetsAtMs": now.timestamp_millis() + 60_000, "windowDurationMins": 300},
                    "weekly": {"usedPercent": 70}
                }}}),
            ),
            (
                2,
                json!({"id": 2, "result": {"state": "ready", "label": "me", "credentialRequired": false}}),
            ),
        ]);
        take_muse(&mut state, &responses, now).unwrap();
        assert_eq!(state.windows.len(), 2);
        assert_eq!(state.windows[0].used_percent, Some(30.0));
        let account = state.account.clone().unwrap();
        assert_eq!(
            (
                account.plan.as_deref(),
                account.label.as_deref(),
                account.signed_in
            ),
            (Some("pro"), Some("me"), Some(true))
        );
        state.observed_at = Some(now);
        state.windows.clear();
        take_muse(&mut state, &responses, now).unwrap();
        assert!(state.windows.is_empty());
    }

    #[test]
    fn claude_auth_status_says_who_is_signed_in_and_on_what_plan() {
        let mut state = State::default();
        take_claude(
            &mut state,
            &json!({"loggedIn": true, "subscriptionType": "max", "planTier": "default_claude_max_20x",
                "orgId": "org-1", "email": "me@example.com"}),
        );
        let account = state.account.clone().unwrap();
        assert_eq!(account.plan.as_deref(), Some("max"));
        assert_eq!(account.label.as_deref(), Some("me@example.com"));
        take_claude(&mut state, &json!({"loggedIn": false}));
        assert_eq!(state.account.unwrap().signed_in, Some(false));
    }

    #[test]
    fn muse_account_state_alone_says_signed_out() {
        let mut state = State::default();
        take_muse(
            &mut state,
            &BTreeMap::from([(
                2,
                json!({"id": 2, "result": {"state": "signed_out", "label": "me"}}),
            )]),
            Utc::now(),
        )
        .unwrap_err();
        assert_eq!(state.account.unwrap().signed_in, Some(false));
    }
}
