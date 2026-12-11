//! Pure-Rust 5-field Cron parser and `jiff` timezone-aware schedule evaluator (ADR 0020).
//!
//! Zero I/O and zero `chrono` dependency (`cargo xtask ledger` enforced).
//!
//! Supported 5-field format:
//! `<minute> <hour> <day_of_month> <month> <day_of_week>`
//! - `minute`: `0..=59`
//! - `hour`: `0..=23`
//! - `day_of_month`: `1..=31`
//! - `month`: `1..=12` (or `JAN`..`DEC`)
//! - `day_of_week`: `0..=6` where `0` = Sunday, `1` = Monday, …, `6` = Saturday (`7` aliases `0`,
//!   or `SUN`..`SAT`).
//!
//! Each field accepts `*`, `*/step`, `a-b`, `a-b/step`, single numbers `n` (or `n/step`), and
//! comma-separated lists (`1,3,5`). When both `day_of_month` and `day_of_week` are restricted
//! (neither field is `*`), standard Vixie Cron OR semantics apply; otherwise AND semantics apply.

use jiff::Timestamp;
use jiff::civil::{Date, Weekday};
use jiff::tz::{AmbiguousOffset, TimeZone};

use crate::CoreError;

/// Maximum forward search horizon in days (~8 years, spanning non-leap century boundaries).
const MAX_SEARCH_DAYS: usize = 3_000;

/// Parsed 5-field Cron schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSchedule {
    /// Bitmask for minutes `0..=59`.
    minutes: u64,
    /// Bitmask for hours `0..=23`.
    hours: u32,
    /// Bitmask for days of month `1..=31`.
    days_of_month: u32,
    /// Bitmask for months `1..=12`.
    months: u16,
    /// Bitmask for days of week `0..=6` (`0` = Sunday).
    days_of_week: u8,
    /// Whether the raw hour field started with `*` (`*` or `*/step`), enabling continuous
    /// hourly/sub-hourly firing across both halves of a DST fall-back fold.
    hour_wildcard: bool,
    /// Whether `day_of_month` was unrestricted (`*`).
    month_day_wildcard: bool,
    /// Whether `day_of_week` was unrestricted (`*`).
    weekday_wildcard: bool,
}

impl CronSchedule {
    /// Parses a standard 5-field Cron expression.
    ///
    /// # Errors
    /// Returns [`CoreError::InvalidArgument`] if the expression does not contain 5 fields, uses
    /// out-of-range values, invalid steps, inverted ranges, or an impossible static month/day pair
    /// (such as February 31 with unrestricted `day_of_week`).
    pub fn parse(expr: &str) -> Result<Self, CoreError> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(CoreError::InvalidArgument(format!(
                "cron expression `{expr}` must have 5 fields (minute hour day_of_month month day_of_week), got {}",
                fields.len()
            )));
        }

        let minutes = parse_field_u64(fields[0], "minute", 0, 59, 59, FieldAlias::None)?;
        let hours_u64 = parse_field_u64(fields[1], "hour", 0, 23, 23, FieldAlias::None)?;
        let month_day_u64 =
            parse_field_u64(fields[2], "day_of_month", 1, 31, 31, FieldAlias::None)?;
        let months_u64 = parse_field_u64(fields[3], "month", 1, 12, 12, FieldAlias::Month)?;
        let weekday_raw = parse_field_u64(fields[4], "day_of_week", 0, 6, 7, FieldAlias::Weekday)?;

        // Map bit 7 (Sunday alias) onto bit 0.
        let weekday_folded = (weekday_raw & 0b0111_1111) | ((weekday_raw >> 7) & 1);

        let hours = u32::try_from(hours_u64).unwrap_or(0);
        let days_of_month = u32::try_from(month_day_u64).unwrap_or(0);
        let months = u16::try_from(months_u64).unwrap_or(0);
        let days_of_week = u8::try_from(weekday_folded).unwrap_or(0);

        let hour_wildcard = fields[1].starts_with('*');
        let month_day_wildcard = fields[2] == "*";
        let weekday_wildcard = fields[4] == "*";

        // Reject statically impossible calendar dates (e.g. `0 0 31 2 *`) when DOW cannot satisfy
        // the day via OR semantics.
        if weekday_wildcard && !has_any_valid_month_day(months, days_of_month) {
            return Err(CoreError::InvalidArgument(format!(
                "cron expression `{expr}` selects no valid calendar day in any selected month"
            )));
        }

        Ok(Self {
            minutes,
            hours,
            days_of_month,
            months,
            days_of_week,
            hour_wildcard,
            month_day_wildcard,
            weekday_wildcard,
        })
    }

    /// Computes the earliest scheduled execution timestamp strictly greater than `after_unix_ms`
    /// in the IANA timezone `tz_name` (evaluated via `jiff`).
    ///
    /// - **DST spring-forward gaps** (non-existent wall-clock times, e.g. `02:30` jumping to
    ///   `03:00`): coalesce cleanly to the spring-forward transition instant (`03:00`) so daily
    ///   jobs are never silently dropped while avoiding phantom late runs after the transition.
    /// - **DST fall-back folds** (repeated wall-clock hour): pinned-hour schedules run once on the
    ///   first occurrence (`earlier`), while wildcard-hour schedules (`*` / `*/step`) run across
    ///   both occurrences so hourly/sub-hourly cadences remain continuous.
    ///
    /// # Errors
    /// Returns [`CoreError::InvalidArgument`] if `tz_name` is not a valid IANA timezone,
    /// `after_unix_ms` is out of `jiff::Timestamp` bounds, or no matching occurrence exists within
    /// the 8-year search horizon.
    pub fn next_after(&self, after_unix_ms: i64, tz_name: &str) -> Result<i64, CoreError> {
        let tz = TimeZone::get(tz_name).map_err(|e| {
            CoreError::InvalidArgument(format!("invalid timezone `{tz_name}`: {e}"))
        })?;
        let after_ts = Timestamp::from_millisecond(after_unix_ms).map_err(|e| {
            CoreError::InvalidArgument(format!("invalid timestamp `{after_unix_ms}`: {e}"))
        })?;

        let local_date = after_ts.to_zoned_datetime(tz.clone()).date();
        // Start one civil day back so even a midnight backward timezone offset transition cannot
        // hide an instant strictly greater than `after_unix_ms`.
        let mut date = local_date.yesterday().unwrap_or(local_date);

        let mut days_checked = 0usize;
        while days_checked < MAX_SEARCH_DAYS {
            let month_bit = 1u16 << u32::from(date.month().unsigned_abs());
            if (self.months & month_bit) == 0 {
                date = first_day_of_next_month(date)?;
                days_checked = days_checked.saturating_add(1);
                continue;
            }

            if self.matches_day(date)
                && let Some(best_ms) = self.earliest_on_date(date, &tz, after_unix_ms)?
            {
                return Ok(best_ms);
            }

            date = date.tomorrow().map_err(|e| {
                CoreError::InvalidArgument(format!("cron date overflow after `{date}`: {e}"))
            })?;
            days_checked = days_checked.saturating_add(1);
        }

        Err(CoreError::InvalidArgument(
            "no matching cron execution time within 8-year horizon".to_owned(),
        ))
    }

    /// Evaluates standard Cron day matching (OR when both DOM and DOW are restricted, else AND).
    #[must_use]
    fn matches_day(&self, date: Date) -> bool {
        let month_day_bit = 1u32 << u32::from(date.day().unsigned_abs());
        let month_day_matches = (self.days_of_month & month_day_bit) != 0;
        let weekday_bit = 1u8 << weekday_sunday_zero(date.weekday());
        let weekday_matches = (self.days_of_week & weekday_bit) != 0;

        match (self.month_day_wildcard, self.weekday_wildcard) {
            (false, false) => month_day_matches || weekday_matches,
            _ => month_day_matches && weekday_matches,
        }
    }

    /// Finds the minimum scheduled instant on `date` strictly greater than `after_unix_ms`.
    fn earliest_on_date(
        &self,
        date: Date,
        tz: &TimeZone,
        after_unix_ms: i64,
    ) -> Result<Option<i64>, CoreError> {
        let mut best: Option<i64> = None;
        let mut consider = |candidate_ms: i64| {
            if candidate_ms > after_unix_ms {
                best = Some(best.map_or(candidate_ms, |prev| prev.min(candidate_ms)));
            }
        };

        for hour in 0i8..=23 {
            if (self.hours & (1u32 << u32::from(hour.unsigned_abs()))) == 0 {
                continue;
            }
            for minute in 0i8..=59 {
                if (self.minutes & (1u64 << u32::from(minute.unsigned_abs()))) == 0 {
                    continue;
                }
                let dt = date.at(hour, minute, 0, 0);
                let amb = tz.to_ambiguous_timestamp(dt);
                match amb.offset() {
                    AmbiguousOffset::Unambiguous { .. } => {
                        let ts = amb.unambiguous().map_err(|e| {
                            CoreError::InvalidArgument(format!("timestamp resolution failed: {e}"))
                        })?;
                        consider(ts.as_millisecond());
                    }
                    AmbiguousOffset::Fold { .. } => {
                        let first = amb.earlier().map_err(|e| {
                            CoreError::InvalidArgument(format!(
                                "fold earlier timestamp failed: {e}"
                            ))
                        })?;
                        consider(first.as_millisecond());
                        if self.hour_wildcard {
                            let second = amb.later().map_err(|e| {
                                CoreError::InvalidArgument(format!(
                                    "fold later timestamp failed: {e}"
                                ))
                            })?;
                            consider(second.as_millisecond());
                        }
                    }
                    AmbiguousOffset::Gap { .. } => {
                        let pre_gap = amb.earlier().map_err(|e| {
                            CoreError::InvalidArgument(format!("gap boundary lookup failed: {e}"))
                        })?;
                        let resolved = if let Some(transition) = tz.following(pre_gap).next() {
                            transition.timestamp()
                        } else {
                            amb.compatible().map_err(|e| {
                                CoreError::InvalidArgument(format!("gap resolution failed: {e}"))
                            })?
                        };
                        consider(resolved.as_millisecond());
                    }
                }
            }
        }

        Ok(best)
    }
}

#[derive(Clone, Copy)]
enum FieldAlias {
    None,
    Month,
    Weekday,
}

fn parse_field_u64(
    raw: &str,
    field_name: &'static str,
    min: u8,
    wildcard_max: u8,
    literal_max: u8,
    alias: FieldAlias,
) -> Result<u64, CoreError> {
    if raw.is_empty() {
        return Err(CoreError::InvalidArgument(format!(
            "cron {field_name} field cannot be empty"
        )));
    }

    let mut mask = 0u64;
    for part in raw.split(',') {
        if part.is_empty() {
            return Err(CoreError::InvalidArgument(format!(
                "cron {field_name} field `{raw}` contains an empty list item"
            )));
        }
        let (range_part, step) = if let Some((lhs, rhs)) = part.split_once('/') {
            if rhs.is_empty() || rhs.contains('/') {
                return Err(CoreError::InvalidArgument(format!(
                    "invalid step in cron {field_name} segment `{part}`"
                )));
            }
            let parsed_step: u8 = rhs.parse().map_err(|_| {
                CoreError::InvalidArgument(format!(
                    "invalid step `{rhs}` in cron {field_name} segment `{part}`"
                ))
            })?;
            if parsed_step == 0 {
                return Err(CoreError::InvalidArgument(format!(
                    "cron {field_name} step cannot be zero in `{part}`"
                )));
            }
            (lhs, parsed_step)
        } else {
            (part, 1u8)
        };

        let (start, end) = if range_part == "*" {
            (min, wildcard_max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let start = parse_atom(a, field_name, min, literal_max, alias)?;
            let end = parse_atom(b, field_name, min, literal_max, alias)?;
            if start > end {
                return Err(CoreError::InvalidArgument(format!(
                    "inverted range `{range_part}` in cron {field_name}"
                )));
            }
            (start, end)
        } else {
            let val = parse_atom(range_part, field_name, min, literal_max, alias)?;
            if part.contains('/') {
                (val, wildcard_max.max(val))
            } else {
                (val, val)
            }
        };

        let mut cur = start;
        loop {
            mask |= 1u64 << u32::from(cur);
            match cur.checked_add(step) {
                Some(next) if next <= end => cur = next,
                _ => break,
            }
        }
    }

    if mask == 0 {
        return Err(CoreError::InvalidArgument(format!(
            "cron {field_name} field `{raw}` produced an empty schedule"
        )));
    }
    Ok(mask)
}

fn parse_atom(
    token: &str,
    field_name: &'static str,
    min: u8,
    max: u8,
    alias: FieldAlias,
) -> Result<u8, CoreError> {
    if token.is_empty() {
        return Err(CoreError::InvalidArgument(format!(
            "empty value in cron {field_name}"
        )));
    }
    let val = if let Some(named) = parse_named_alias(token, alias) {
        named
    } else {
        token.parse::<u8>().map_err(|_| {
            CoreError::InvalidArgument(format!("invalid value `{token}` in cron {field_name}"))
        })?
    };
    if val < min || val > max {
        return Err(CoreError::InvalidArgument(format!(
            "value `{val}` out of range `{min}..={max}` in cron {field_name}"
        )));
    }
    Ok(val)
}

fn parse_named_alias(token: &str, alias: FieldAlias) -> Option<u8> {
    let upper = token.to_ascii_uppercase();
    match alias {
        FieldAlias::None => None,
        FieldAlias::Month => match upper.as_str() {
            "JAN" => Some(1),
            "FEB" => Some(2),
            "MAR" => Some(3),
            "APR" => Some(4),
            "MAY" => Some(5),
            "JUN" => Some(6),
            "JUL" => Some(7),
            "AUG" => Some(8),
            "SEP" => Some(9),
            "OCT" => Some(10),
            "NOV" => Some(11),
            "DEC" => Some(12),
            _ => None,
        },
        FieldAlias::Weekday => match upper.as_str() {
            "SUN" => Some(0),
            "MON" => Some(1),
            "TUE" => Some(2),
            "WED" => Some(3),
            "THU" => Some(4),
            "FRI" => Some(5),
            "SAT" => Some(6),
            _ => None,
        },
    }
}

const fn weekday_sunday_zero(weekday: Weekday) -> u8 {
    match weekday {
        Weekday::Sunday => 0,
        Weekday::Monday => 1,
        Weekday::Tuesday => 2,
        Weekday::Wednesday => 3,
        Weekday::Thursday => 4,
        Weekday::Friday => 5,
        Weekday::Saturday => 6,
    }
}

const fn max_days_in_month(month: u8) -> u8 {
    match month {
        2 => 29,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn has_any_valid_month_day(months: u16, days_of_month: u32) -> bool {
    for month in 1u8..=12 {
        if (months & (1u16 << u32::from(month))) == 0 {
            continue;
        }
        let max_day = max_days_in_month(month);
        for day in 1u8..=max_day {
            if (days_of_month & (1u32 << u32::from(day))) != 0 {
                return true;
            }
        }
    }
    false
}

fn first_day_of_next_month(date: Date) -> Result<Date, CoreError> {
    let (year, month) = if date.month() == 12 {
        (
            date.year().checked_add(1).ok_or_else(|| {
                CoreError::InvalidArgument("cron year overflow while advancing month".to_owned())
            })?,
            1i8,
        )
    } else {
        (date.year(), date.month() + 1)
    };
    Date::new(year, month, 1)
        .map_err(|e| CoreError::InvalidArgument(format!("cron month boundary overflow: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts_ms(rfc3339: &str) -> i64 {
        rfc3339.parse::<Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn parses_wildcards_steps_ranges_lists_and_sunday_alias() {
        let sched = CronSchedule::parse("*/15 9-17/2 1,15 * 1-5,7").unwrap();
        // 2026-12-10 is Thursday. At 09:00 UTC, next is 09:15 UTC.
        let next = sched
            .next_after(ts_ms("2026-12-10T09:00:00Z"), "UTC")
            .unwrap();
        assert_eq!(next, ts_ms("2026-12-10T09:15:00Z"));

        // Sunday alias `7` matches Sunday 2026-12-13 even though DOM is 1,15 (OR semantics).
        let sun = sched
            .next_after(ts_ms("2026-12-12T20:00:00Z"), "UTC")
            .unwrap();
        assert_eq!(sun, ts_ms("2026-12-13T09:00:00Z"));
    }

    #[test]
    fn weekday_morning_schedule_skips_weekend() {
        // Weekdays 09:00 in Asia/Shanghai (UTC+8).
        let sched = CronSchedule::parse("0 9 * * 1-5").unwrap();
        // Friday 2026-12-11 09:00+08:00 == 01:00Z -> strictly after should jump to Monday Dec 14!
        let after_fri = ts_ms("2026-12-11T01:00:00Z");
        let next = sched.next_after(after_fri, "Asia/Shanghai").unwrap();
        assert_eq!(next, ts_ms("2026-12-14T01:00:00Z"));
    }

    #[test]
    fn dom_and_dow_use_or_semantics_when_both_restricted() {
        // 15th of month OR Wednesday (3).
        let sched = CronSchedule::parse("0 12 15 * 3").unwrap();
        // Tuesday 2026-12-08 -> Wednesday 2026-12-09 matches via DOW.
        let wed = sched
            .next_after(ts_ms("2026-12-08T12:00:00Z"), "UTC")
            .unwrap();
        assert_eq!(wed, ts_ms("2026-12-09T12:00:00Z"));
        // Monday 2026-12-14 -> Tuesday 2026-12-15 matches via DOM (15th).
        let nth = sched
            .next_after(ts_ms("2026-12-14T12:00:00Z"), "UTC")
            .unwrap();
        assert_eq!(nth, ts_ms("2026-12-15T12:00:00Z"));
    }

    #[test]
    fn handles_month_boundaries_and_leap_years() {
        // 31st of any month: skips Feb, Apr, Jun, Sep, Nov.
        let day31 = CronSchedule::parse("0 0 31 * *").unwrap();
        let after_jan = day31
            .next_after(ts_ms("2026-01-31T00:00:00Z"), "UTC")
            .unwrap();
        assert_eq!(after_jan, ts_ms("2026-03-31T00:00:00Z"));
        let after_apr = day31
            .next_after(ts_ms("2026-04-01T00:00:00Z"), "UTC")
            .unwrap();
        assert_eq!(after_apr, ts_ms("2026-05-31T00:00:00Z"));

        // Feb 29 leap year: from 2026 jumps cleanly to 2028-02-29!
        let leap = CronSchedule::parse("30 6 29 2 *").unwrap();
        let next_leap = leap
            .next_after(ts_ms("2026-03-01T00:00:00Z"), "UTC")
            .unwrap();
        assert_eq!(next_leap, ts_ms("2028-02-29T06:30:00Z"));
    }

    #[test]
    fn handles_dst_spring_forward_gap_cleanly() {
        // America/Los_Angeles springs forward on 2026-03-08 at 02:00 PST (-08) -> 03:00 PDT (-07)
        // (10:00:00Z). A daily 02:30 job coalesces to the 03:00 PDT (10:00:00Z) transition
        // boundary instead of being dropped, and does not double-fire after 10:00:00Z.
        let daily_gap = CronSchedule::parse("30 2 * * *").unwrap();
        let before_gap = ts_ms("2026-03-08T09:00:00Z"); // 01:00 PST
        let resolved = daily_gap
            .next_after(before_gap, "America/Los_Angeles")
            .unwrap();
        assert_eq!(resolved, ts_ms("2026-03-08T10:00:00Z")); // 03:00 PDT

        // Once past 10:00Z (e.g. 03:05 PDT = 10:05Z), next run is tomorrow 2026-03-09 02:30 PDT (09:30Z).
        let after_gap = daily_gap
            .next_after(ts_ms("2026-03-08T10:05:00Z"), "America/Los_Angeles")
            .unwrap();
        assert_eq!(after_gap, ts_ms("2026-03-09T09:30:00Z"));
    }

    #[test]
    fn handles_dst_fall_back_fold_for_daily_and_hourly_schedules() {
        // America/Los_Angeles falls back on 2026-11-01:
        // 01:30 PDT (-07) == 08:30Z; 01:30 PST (-08) == 09:30Z.
        let daily_fold = CronSchedule::parse("30 1 * * *").unwrap();
        let first = daily_fold
            .next_after(ts_ms("2026-11-01T07:00:00Z"), "America/Los_Angeles")
            .unwrap();
        assert_eq!(first, ts_ms("2026-11-01T08:30:00Z"));
        // Pinned-hour daily job must NOT double-fire 1 hour later at 09:30Z; next is Nov 2 01:30 PST (09:30Z).
        let next_day = daily_fold.next_after(first, "America/Los_Angeles").unwrap();
        assert_eq!(next_day, ts_ms("2026-11-02T09:30:00Z"));

        // Wildcard-hour schedule (`0 * * * *`) fires every real hour across the fold:
        // 01:00 PDT (08:00Z) -> 01:00 PST (09:00Z) -> 02:00 PST (10:00Z).
        let hourly = CronSchedule::parse("0 * * * *").unwrap();
        let h1 = hourly
            .next_after(ts_ms("2026-11-01T07:30:00Z"), "America/Los_Angeles")
            .unwrap();
        assert_eq!(h1, ts_ms("2026-11-01T08:00:00Z"));
        let h2 = hourly.next_after(h1, "America/Los_Angeles").unwrap();
        assert_eq!(h2, ts_ms("2026-11-01T09:00:00Z"));
        let h3 = hourly.next_after(h2, "America/Los_Angeles").unwrap();
        assert_eq!(h3, ts_ms("2026-11-01T10:00:00Z"));
    }

    #[test]
    fn rejects_invalid_syntax_ranges_steps_timezones_and_impossible_dates() {
        assert!(CronSchedule::parse("* * * *").is_err());
        assert!(CronSchedule::parse("* * * * * *").is_err());
        assert!(CronSchedule::parse("60 * * * *").is_err());
        assert!(CronSchedule::parse("* 24 * * *").is_err());
        assert!(CronSchedule::parse("* * 0 * *").is_err());
        assert!(CronSchedule::parse("* * * 13 *").is_err());
        assert!(CronSchedule::parse("* * * * 8").is_err());
        assert!(CronSchedule::parse("*/0 * * * *").is_err());
        assert!(CronSchedule::parse("10-5 * * * *").is_err());
        assert!(CronSchedule::parse("0 0 31 2 *").is_err());
        assert!(CronSchedule::parse("0 0 31 4,6,9,11 *").is_err());

        let valid = CronSchedule::parse("0 9 * * *").unwrap();
        assert!(valid.next_after(0, "Mars/Olympus_Mons").is_err());
    }
}
