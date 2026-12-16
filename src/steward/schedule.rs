//! A crontab schedule, read as cron reads it, so Needs you can tell when
//! the steward's scheduled ticks fell: five fields (minute, hour, day of
//! month, month, day of week) with lists, ranges, steps and English names,
//! or one of the `@` names that stand for them. Times are cron's local time.

use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike};

/// When one crontab entry runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Schedule {
    minutes: u64,
    hours: u32,
    days: u32,
    months: u16,
    weekdays: u8,
    /// Whether the day-of-month or day-of-week field began with `*`. When
    /// neither did, cron runs on a day either one matches.
    any_day: bool,
}

impl Schedule {
    /// The schedule `text` names, or why cron's times can't be read from it.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let expanded = match text.to_ascii_lowercase().as_str() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            "@reboot" => return Err("it runs only when the machine starts".into()),
            name if name.starts_with('@') => return Err(format!("cron has no schedule {text}")),
            _ => text,
        };
        let fields: Vec<&str> = expanded.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields.as_slice() else {
            return Err(format!("it has {} fields, not cron's five", fields.len()));
        };
        let field = |text: &str, name: &str, low: u32, high: u32, names: &[&str]| {
            bits(text, low, high, names).map_err(|reason| format!("its {name} {text:?} {reason}"))
        };
        // Day of week 7 is Sunday, as 0 is.
        let weekdays = field(weekday, "day of week", 0, 7, &WEEKDAYS)?;
        Ok(Self {
            minutes: field(minute, "minute", 0, 59, &[])?,
            hours: field(hour, "hour", 0, 23, &[])? as u32,
            days: field(day, "day of month", 1, 31, &[])? as u32,
            months: field(month, "month", 1, 12, &MONTHS)? as u16,
            weekdays: ((weekdays | weekdays >> 7) & 0x7f) as u8,
            any_day: day.starts_with('*') || weekday.starts_with('*'),
        })
    }

    /// The first time after `after` that the entry runs, if one comes before
    /// `until`. Seconds are cron's: none, every run is on the minute.
    pub fn next_after(&self, after: NaiveDateTime, until: NaiveDateTime) -> Option<NaiveDateTime> {
        let mut at = after.with_second(0)?.with_nanosecond(0)? + TimeDelta::minutes(1);
        while at <= until {
            let date = at.date();
            if self.months & (1 << date.month()) == 0 {
                let (year, month) = match date.month() {
                    12 => (date.year() + 1, 1),
                    month => (date.year(), month + 1),
                };
                at = NaiveDate::from_ymd_opt(year, month, 1)?.and_time(NaiveTime::MIN);
            } else if !self.runs_on(date) {
                at = date.succ_opt()?.and_time(NaiveTime::MIN);
            } else if self.hours & (1 << at.hour()) == 0 {
                at = at.with_minute(0)? + TimeDelta::hours(1);
            } else if self.minutes & (1 << at.minute()) == 0 {
                at += TimeDelta::minutes(1);
            } else {
                return Some(at);
            }
        }
        None
    }

    fn runs_on(&self, date: NaiveDate) -> bool {
        let day = self.days & (1 << date.day()) != 0;
        let weekday = self.weekdays & (1 << date.weekday().num_days_from_sunday()) != 0;
        if self.any_day {
            day && weekday
        } else {
            day || weekday
        }
    }
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// One field's values as bits: `*`, numbers or names, ranges `a-b`, and
/// steps `/n` on `*`, a range or a start, in a comma-separated list.
fn bits(text: &str, low: u32, high: u32, names: &[&str]) -> Result<u64, String> {
    let value = |word: &str| -> Result<u32, String> {
        let lower = word.to_ascii_lowercase();
        let found = names
            .iter()
            .position(|name| *name == lower)
            // Month names count from 1, as months do; weekday names from 0.
            .map(|index| index as u32 + low);
        let number = match found {
            Some(number) => number,
            None => word
                .parse()
                .map_err(|_| format!("has {word:?}, which is not a value"))?,
        };
        if (low..=high).contains(&number) {
            Ok(number)
        } else {
            Err(format!("has {number}, outside {low}-{high}"))
        }
    };
    let mut bits = 0;
    for item in text.split(',') {
        let (range, step) = match item.split_once('/') {
            Some((range, step)) => {
                let step: u32 = step
                    .parse()
                    .ok()
                    .filter(|step| *step > 0)
                    .ok_or_else(|| format!("has the step {step:?}"))?;
                (range, Some(step))
            }
            None => (item, None),
        };
        let (first, last) = match range.split_once('-') {
            _ if range == "*" => (low, high),
            Some((first, last)) => (value(first)?, value(last)?),
            // `5/15` runs from 5 to the field's end.
            None if step.is_some() => (value(range)?, high),
            None => {
                let only = value(range)?;
                (only, only)
            }
        };
        if first > last {
            return Err(format!("has the range {range:?}, which runs backwards"));
        }
        for number in (first..=last).step_by(step.unwrap_or(1) as usize) {
            bits |= 1 << number;
        }
    }
    Ok(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
    }

    /// Every time `schedule` runs after `after`, up to `until`.
    fn runs(schedule: &str, after: &str, until: &str) -> Vec<String> {
        let schedule = Schedule::parse(schedule).unwrap();
        let mut found = Vec::new();
        let mut from = at(after);
        while let Some(next) = schedule.next_after(from, at(until)) {
            found.push(next.format("%Y-%m-%d %H:%M %a").to_string());
            from = next;
        }
        found
    }

    #[test]
    fn hourly_entries_run_on_the_hour() {
        let hourly = [
            "2026-12-15 11:00 Tue",
            "2026-12-15 12:00 Tue",
            "2026-12-15 13:00 Tue",
        ];
        assert_eq!(
            runs("0 * * * *", "2026-12-15 10:00", "2026-12-15 13:30"),
            hourly
        );
        assert_eq!(
            runs("@hourly", "2026-12-15 10:00", "2026-12-15 13:30"),
            hourly
        );
        assert_eq!(
            runs("17 */2 * * *", "2026-12-15 09:30", "2026-12-15 14:00"),
            ["2026-12-15 10:17 Tue", "2026-12-15 12:17 Tue"]
        );
    }

    #[test]
    fn a_run_at_the_start_is_not_after_it() {
        let schedule = Schedule::parse("0 * * * *").unwrap();
        let start =
            NaiveDateTime::parse_from_str("2026-12-15 10:00:00", "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!(
            schedule.next_after(start, at("2026-12-15 12:00")),
            Some(at("2026-12-15 11:00"))
        );
        assert_eq!(schedule.next_after(start, at("2026-12-15 10:59")), None);
    }

    #[test]
    fn lists_ranges_steps_and_names_read_as_cron_reads_them() {
        assert_eq!(
            runs(
                "0,30 9-10 * * mon-fri",
                "2026-12-18 09:00",
                "2026-12-21 09:30"
            ),
            [
                "2026-12-18 09:30 Fri",
                "2026-12-18 10:00 Fri",
                "2026-12-18 10:30 Fri",
                "2026-12-21 09:00 Mon",
                "2026-12-21 09:30 Mon",
            ]
        );
        assert_eq!(
            runs("50/5 23 * Dec 7", "2026-12-19 00:00", "2026-12-31 00:00"),
            [
                "2026-12-20 23:50 Sun",
                "2026-12-20 23:55 Sun",
                "2026-12-27 23:50 Sun",
                "2026-12-27 23:55 Sun"
            ]
        );
        assert_eq!(
            runs("@monthly", "2026-11-15 00:00", "2027-02-01 00:00"),
            [
                "2026-12-01 00:00 Tue",
                "2027-01-01 00:00 Fri",
                "2027-02-01 00:00 Mon"
            ]
        );
    }

    #[test]
    fn a_day_runs_when_either_restricted_day_field_matches() {
        // The 1st, and every Friday: cron's either-day rule.
        assert_eq!(
            runs("0 0 1 * 5", "2026-12-10 00:00", "2027-01-02 00:00"),
            [
                "2026-12-11 00:00 Fri",
                "2026-12-18 00:00 Fri",
                "2026-12-25 00:00 Fri",
                "2027-01-01 00:00 Fri",
            ]
        );
        // With either field `*`, both must match.
        assert_eq!(
            runs("0 0 */10 * 5", "2026-12-01 00:00", "2027-01-31 00:00"),
            ["2026-12-11 00:00 Fri", "2027-01-01 00:00 Fri"]
        );
    }

    #[test]
    fn a_schedule_that_never_comes_finds_nothing() {
        assert_eq!(
            runs("0 0 30 2 *", "2026-01-01 00:00", "2030-01-01 00:00"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn schedules_cron_cannot_run_say_why() {
        for (text, reason) in [
            ("@reboot", "it runs only when the machine starts"),
            ("@often", "cron has no schedule @often"),
            ("* * * *", "it has 4 fields, not cron's five"),
            ("60 * * * *", "its minute \"60\" has 60, outside 0-59"),
            (
                "0 * * smarch *",
                "its month \"smarch\" has \"smarch\", which is not a value",
            ),
            ("*/0 * * * *", "its minute \"*/0\" has the step \"0\""),
            (
                "0 5-2 * * *",
                "its hour \"5-2\" has the range \"5-2\", which runs backwards",
            ),
            (
                "$MINUTE * * * *",
                "its minute \"$MINUTE\" has \"$MINUTE\", which is not a value",
            ),
        ] {
            assert_eq!(Schedule::parse(text), Err(reason.into()), "{text}");
        }
    }
}
