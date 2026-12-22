//! Local `/usage` commands must report zero model activity before any
//! allowance in their result can affect routing.

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::process::Command;

use super::{
    ExecutableStamp, Harness, State, Window, executable, output_within, seconds, text, token,
};

mod claude;

pub(in crate::plan_usage) enum Reading {
    Windows(Vec<Window>, DateTime<Utc>),
    Failed(anyhow::Error),
    ModelTurn(ExecutableStamp),
}

pub(super) fn read(harness: Harness) -> Reading {
    probe(harness).unwrap_or_else(Reading::Failed)
}

fn probe(harness: Harness) -> Result<Reading> {
    let (program, stamp) = executable(harness)?;
    // A view may be opened from any repository. Load the command from an
    // empty directory, away from project-local skills and settings.
    let directory = tempfile::tempdir()?;
    let output = output_within(
        harness.name(),
        Command::new(program)
            .envs(harness.adapter().environment().iter().copied())
            .current_dir(directory.path())
            .args(usage_args(harness)),
    )?;
    let answer: Value =
        serde_json::from_slice(&output.stdout).context("/usage did not return JSON")?;
    if answer["num_turns"]
        .as_f64()
        .is_some_and(|turns| turns > 0.0)
        || answer["total_cost_usd"]
            .as_f64()
            .is_some_and(|cost| cost > 0.0)
        || has_model_activity(&answer["usage"])
        || has_model_activity(&answer["modelUsage"])
    {
        return Ok(Reading::ModelTurn(stamp));
    }
    ensure!(
        output.status.success(),
        "{} /usage exited unsuccessfully",
        harness.name()
    );
    ensure!(
        answer["num_turns"].as_u64() == Some(0),
        "/usage did not report zero model turns"
    );
    let now = Utc::now();
    let windows = match harness {
        Harness::Claude => claude::windows(&answer, now),
        Harness::Agy => agy_windows(&answer),
        Harness::Codex | Harness::Grok | Harness::Muse | Harness::OpenCode | Harness::Kimi => {
            unreachable!("only Claude and Antigravity read with /usage")
        }
    }?;
    Ok(Reading::Windows(windows, now))
}

/// The read must grant no agency if a CLI version treats `/usage` as an
/// ordinary prompt: no tools or MCP servers for Claude, and Antigravity
/// sandboxed with paid credits off, as in a release summary. The
/// zero-turn check runs after the CLI answers, so only these flags bound
/// what that first answer may do.
fn usage_args(harness: Harness) -> Vec<&'static str> {
    let mut args = vec!["-p", "/usage", "--output-format", "json"];
    match harness {
        Harness::Claude => args.extend(["--tools", "", "--strict-mcp-config"]),
        Harness::Agy => args.extend(["--sandbox", "--settings", crate::harness::agy::NO_CREDITS]),
        Harness::Codex | Harness::Grok | Harness::Muse | Harness::OpenCode | Harness::Kimi => {
            unreachable!("only Claude and Antigravity read with /usage")
        }
    }
    args
}

fn has_model_activity(usage: &Value) -> bool {
    match usage {
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            ((key.ends_with("_tokens") || key.ends_with("Tokens") || key == "costUSD")
                && value.as_f64().is_some_and(|amount| amount > 0.0))
                || has_model_activity(value)
        }),
        Value::Array(values) => values.iter().any(has_model_activity),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

impl Reading {
    pub(super) fn apply(self, state: &mut State, source: &str) {
        state.blocked_read_executable = None;
        state.read_error = match self {
            Self::Windows(windows, observed) => {
                if state.observed_at.is_none_or(|saved| observed >= saved) {
                    state.windows = windows;
                    state.observed_at = Some(observed);
                    state.source = Some(source.into());
                }
                None
            }
            Self::Failed(error) => {
                Some(super::super::store::one_line_read_error(&error.to_string()))
            }
            Self::ModelTurn(stamp) => {
                state.blocked_read_executable = Some(stamp);
                Some(
                    "/usage ran a model turn or spent tokens; read disabled until the CLI changes"
                        .into(),
                )
            }
        };
    }
}

fn agy_windows(answer: &Value) -> Result<Vec<Window>> {
    ensure!(
        answer["status"] == "SUCCESS" && answer["command"]["name"] == "usage",
        "unrecognized agy /usage response"
    );
    let groups = answer["command"]["data"]["groups"]
        .as_array()
        .filter(|groups| !groups.is_empty())
        .context("agy /usage returned no model groups")?;
    let mut windows = Vec::<Window>::new();
    for group in groups {
        let name = text(&group["name"])
            .filter(|_| group["name"].is_string())
            .context("agy /usage returned an invalid model group")?;
        let buckets = group["buckets"]
            .as_array()
            .filter(|buckets| !buckets.is_empty())
            .context("agy /usage returned a model group without windows")?;
        for bucket in buckets {
            let mut window = token(&bucket["window"])
                .and_then(|name| Window::named(&name))
                .context("agy /usage returned an invalid window name")?;
            let remaining = bucket["remaining_fraction"]
                .as_f64()
                .filter(|remaining| (0.0..=1.0).contains(remaining))
                .context("agy /usage returned invalid remaining utilization")?;
            // A missing or null reset time and the Unix epoch all mean no reset yet.
            let reset_time = &bucket["reset_time"];
            if !reset_time.is_null() {
                let reset =
                    seconds(reset_time).context("agy /usage returned an invalid reset time")?;
                window.resets_at = (reset != DateTime::UNIX_EPOCH).then_some(reset);
            }
            let used = 100.0 - remaining * 100.0;
            let whole = used.round();
            // Undo floating point error at the integer ceilings the User config accepts.
            window.used_percent = Some(if (used - whole).abs() <= 100.0 * f64::EPSILON {
                whole
            } else {
                used
            });
            window.model_group = Some(name.clone());
            if windows
                .iter()
                .any(|kept| kept.name == window.name && kept.model_group == window.model_group)
            {
                bail!("agy /usage returned a duplicate window in a model group");
            }
            windows.push(window);
        }
    }
    Ok(windows)
}
