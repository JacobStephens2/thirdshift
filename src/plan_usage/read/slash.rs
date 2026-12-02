//! Local `/usage` commands must report zero model activity before any
//! allowance in their result can affect routing.

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::process::Command;

use super::{Harness, State, Window, executable, output_within, seconds, text, token};

mod claude;

pub(super) enum Reading {
    Windows(Vec<Window>),
    Failed(anyhow::Error),
    ModelTurn(DateTime<Utc>),
}

pub(super) fn read(harness: Harness) -> Reading {
    probe(harness).unwrap_or_else(Reading::Failed)
}

fn probe(harness: Harness) -> Result<Reading> {
    let (program, modified) = executable(harness)?;
    // A view may be opened from any repository. Load the command from an
    // empty directory, away from project-local skills and settings.
    let directory = tempfile::tempdir()?;
    let output = output_within(
        harness.name(),
        Command::new(program)
            .envs(harness.adapter().environment().iter().copied())
            .current_dir(directory.path())
            .args(["-p", "/usage", "--output-format", "json"]),
    )?;
    let answer: Value = serde_json::from_slice(&output).context("/usage did not return JSON")?;
    if answer["num_turns"]
        .as_f64()
        .is_some_and(|turns| turns > 0.0)
        || answer["total_cost_usd"]
            .as_f64()
            .is_some_and(|cost| cost > 0.0)
        || has_tokens(&answer["usage"])
    {
        return Ok(Reading::ModelTurn(modified));
    }
    ensure!(
        answer["num_turns"].as_u64() == Some(0),
        "/usage did not report zero model turns"
    );
    let windows = match harness {
        Harness::Claude => claude::windows(&answer, Utc::now()),
        Harness::Agy => agy_windows(&answer),
        _ => unreachable!("only Claude and Antigravity read with /usage"),
    }?;
    Ok(Reading::Windows(windows))
}

fn has_tokens(usage: &Value) -> bool {
    match usage {
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            (key.ends_with("_tokens") && value.as_f64().is_some_and(|tokens| tokens > 0.0))
                || has_tokens(value)
        }),
        Value::Array(values) => values.iter().any(has_tokens),
        _ => false,
    }
}

impl Reading {
    pub(super) fn apply(self, state: &mut State, source: &str, now: DateTime<Utc>) {
        state.blocked_read_executable = None;
        state.read_error = match self {
            Self::Windows(windows) => {
                state.windows = windows;
                state.observed_at = Some(now);
                state.source = Some(source.into());
                None
            }
            Self::Failed(error) => {
                Some(super::super::store::one_line_read_error(&error.to_string()))
            }
            Self::ModelTurn(modified) => {
                state.blocked_read_executable = Some(modified);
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
            let reset = seconds(&bucket["reset_time"])
                .context("agy /usage returned an invalid reset time")?;
            // A full, unused bucket reports the Unix epoch before it has a reset.
            window.resets_at = (reset != DateTime::UNIX_EPOCH).then_some(reset);
            window.used_percent = Some(100.0 - remaining * 100.0);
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
