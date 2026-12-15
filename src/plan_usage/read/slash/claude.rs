//! Claude Code's JSON envelope carries the Plan windows as display text.

use anyhow::{Context, Result, ensure};
use chrono::format::{Parsed, StrftimeItems, parse};
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::Value;

use super::Window;
use crate::harness::interpretation::limits::operator_token;

const INTRO: &str = "You are currently using your subscription to power your Claude Code usage";
const BREAKDOWN: &str = "What's contributing to your usage?";

pub(super) fn windows(answer: &Value, now: DateTime<Utc>) -> Result<Vec<Window>> {
    ensure!(
        answer["type"] == "result" && answer["subtype"] == "success" && answer["is_error"] != true,
        "unrecognized claude /usage response"
    );
    let text = answer["result"]
        .as_str()
        .context("claude /usage returned no result text")?;
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .peekable();
    if lines.peek() == Some(&INTRO) {
        lines.next();
    }
    let mut windows = Vec::<Window>::new();
    for line in lines.take_while(|line| *line != BREAKDOWN) {
        let window = window(line, now).context("unrecognized claude /usage window text")?;
        ensure!(
            !windows.iter().any(|kept| kept.name == window.name),
            "claude /usage returned a duplicate window"
        );
        windows.push(window);
    }
    ensure!(
        !windows.is_empty(),
        "claude /usage returned no Plan windows"
    );
    Ok(windows)
}

fn window(line: &str, now: DateTime<Utc>) -> Option<Window> {
    let (heading, usage) = line.split_once(": ")?;
    let (name, group, duration) = match heading {
        "Current session" => ("five_hour".into(), None, 5 * 60),
        "Current week (all models)" => ("seven_day".into(), None, 7 * 24 * 60),
        _ => {
            let family = heading.strip_prefix("Current week (")?.strip_suffix(')')?;
            let family = operator_token(family.strip_suffix(" only").unwrap_or(family))?;
            (
                format!("seven_day_{}", family.to_ascii_lowercase()),
                Some(family.to_owned()),
                7 * 24 * 60,
            )
        }
    };
    let (percent, suffix) = usage.split_once("% used")?;
    if percent.is_empty() || !percent.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let percent = percent
        .parse::<u8>()
        .ok()
        .filter(|percent| *percent <= 100)?;
    let mut window = Window::named(&name)?;
    window.model_group = group;
    window.used_percent = Some(f64::from(percent));
    window.duration_minutes = Some(duration);
    if !suffix.is_empty() {
        let mut segments = suffix.strip_prefix(" · ")?.split(" · ");
        let segment = segments
            .by_ref()
            .take_while(|segment| !segment.trim().is_empty())
            .find(|segment| *segment == "resets" || segment.starts_with("resets "))?;
        if segments.next().is_some() {
            return None;
        }
        window.resets_at = Some(reset(segment.strip_prefix("resets ")?, now)?);
    }
    Some(window)
}

fn reset(text: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let (clock, zone) = text.strip_suffix(')')?.rsplit_once(" (")?;
    let zone = zone.parse::<Tz>().ok()?;
    let now = now.with_timezone(&zone).naive_local();
    let (date, clock) = clock
        .split_once(", ")
        .or_else(|| clock.split_once(" at "))
        .map_or((None, clock), |(date, clock)| (Some(date), clock));
    let time = NaiveTime::parse_from_str(clock, "%I:%M%P")
        .or_else(|_| {
            let mut parsed = Parsed::new();
            parse(&mut parsed, clock, StrftimeItems::new("%I%P"))?;
            parsed.set_minute(0)?;
            parsed.to_naive_time()
        })
        .ok()?;
    // The CLI omits the year and sometimes the date. Pick the closest wall
    // time, including across midnight or New Year, before applying its zone.
    let dates = match date {
        Some(date) => [now.year() - 1, now.year(), now.year() + 1]
            .map(|year| NaiveDate::parse_from_str(&format!("{year} {date}"), "%Y %b %d").ok()),
        None => [
            now.date().pred_opt(),
            Some(now.date()),
            now.date().succ_opt(),
        ],
    };
    let local = dates
        .into_iter()
        .flatten()
        .map(|date| date.and_time(time))
        .min_by_key(|date| (*date - now).abs())?;
    // During a clock change, an ambiguous or nonexistent local time does
    // not establish a unique reset instant.
    zone.from_local_datetime(&local)
        .single()
        .map(|reset| reset.to_utc())
}
