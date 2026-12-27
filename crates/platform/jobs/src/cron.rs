//! Cron occurrences with time zones and the DST rule (ADR-0007, plan D12). Pure: no clock, no
//! database.
//!
//! A schedule's occurrences are defined on the **local wall-clock timeline**, not on instants:
//!
//! * *Matching.* The wall-clock times (minute resolution) that match the 5-field pattern are
//!   enumerated by `croner` over a zone-free civil timeline, so every wall-clock time appears
//!   exactly once whatever the zone does. `croner`'s zone-aware iteration is not used: it skips a
//!   missing time for interval patterns and yields both instants of a repeated one.
//! * *Firing instant.* An occurrence `C` fires at [`CronSchedule::instant`]: the single instant
//!   when `C` exists once; the earlier instant when `C` occurs twice (fall-back); the transition
//!   instant, the first valid instant after the gap, when `C` does not exist (spring-forward).
//!   `instant` is non-decreasing in `C`; occurrences in one gap share the transition instant.
//! * *Searches.* Because `instant` is non-decreasing, the occurrences whose instant is at or
//!   before `t` are a prefix `P(t)` of the civil timeline: `{ C <= civil(t) }` normally, and
//!   `{ C < fold_end }` when `t` lies in the second pass of a fold (every wall-clock time of the
//!   fold already happened in the first pass, and `fold_end` itself is still in the future).
//!   [`latest_at_or_before`](CronSchedule::latest_at_or_before) is the last occurrence in `P(t)`;
//!   [`next_after`](CronSchedule::next_after) is the first one not in it.

use croner::Cron;
use croner::errors::CronError as CronerError;
use croner::parser::{CronParser, Seconds, Year};
use jiff::civil::DateTime;
use jiff::tz::{AmbiguousOffset, TimeZone};
use wrapt_core::time::Timestamp;

/// A cron pattern and zone that cannot be used, or a search that failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CronError {
    /// The pattern is not a standard 5-field cron pattern.
    #[error("cron pattern `{pattern}` is not valid: {reason}")]
    Pattern {
        /// The pattern as given.
        pattern: String,
        /// What is wrong.
        reason: String,
    },
    /// The zone is not a known IANA zone name.
    #[error("time zone `{0}` is not a known IANA zone")]
    UnknownZone(String),
    /// A date or time calculation left the supported range.
    #[error("time calculation failed: {0}")]
    Range(String),
}

/// The stored form of a wall-clock time: `YYYY-MM-DDTHH:MM:SS` (`jobs.schedule.next_fire_local`).
#[must_use]
pub fn format_local(c: DateTime) -> String {
    c.strftime("%Y-%m-%dT%H:%M:%S").to_string()
}

/// Reads a wall-clock time written by [`format_local`].
///
/// # Errors
/// [`CronError::Range`] when the text is not in that form.
pub fn parse_local(s: &str) -> Result<DateTime, CronError> {
    DateTime::strptime("%Y-%m-%dT%H:%M:%S", s).map_err(range)
}

/// A parsed 5-field cron pattern in an IANA time zone.
#[derive(Debug, Clone)]
pub struct CronSchedule {
    cron: Cron,
    tz: TimeZone,
}

/// The instant the local wall-clock time `local` happens at in `tz`: its single instant, the
/// earlier of two when the time repeats (fall-back), or the transition instant when it falls in
/// a gap (spring-forward). This is the rule [`CronSchedule::instant`] uses.
///
/// # Errors
/// [`CronError::Range`] outside the supported dates.
pub fn local_instant(tz: &TimeZone, local: DateTime) -> Result<Timestamp, CronError> {
    let c = local;
    let ambiguous = tz.to_ambiguous_timestamp(c);
    match ambiguous.offset() {
        AmbiguousOffset::Unambiguous { offset } => offset
            .to_timestamp(c)
            .map(Timestamp::from_jiff)
            .map_err(range),
        AmbiguousOffset::Fold { before, .. } => {
            // `before` is the earlier instant's offset (the clocks have not gone back yet).
            before
                .to_timestamp(c)
                .map(Timestamp::from_jiff)
                .map_err(range)
        }
        AmbiguousOffset::Gap { after, .. } => {
            // `c` read with the later offset is before the transition; the first transition
            // after it is the end of the gap.
            let before_transition = after.to_timestamp(c).map_err(range)?;
            tz.following(before_transition)
                .next()
                .map(|t| Timestamp::from_jiff(t.timestamp()))
                .ok_or_else(|| CronError::Range("no transition after a gap".to_owned()))
        }
    }
}

fn range(e: impl std::fmt::Display) -> CronError {
    CronError::Range(e.to_string())
}

impl CronSchedule {
    /// Parses a standard 5-field pattern (minute, hour, day of month, month, day of week) and a
    /// zone name. A seconds or a year field is refused, which keeps the resolution at one minute.
    ///
    /// # Errors
    /// [`CronError::Pattern`] or [`CronError::UnknownZone`].
    pub fn parse(cron: &str, zone: &str) -> Result<Self, CronError> {
        let fields = cron.split_whitespace().count();
        if fields != 5 {
            return Err(CronError::Pattern {
                pattern: cron.to_owned(),
                reason: format!("it has {fields} fields; exactly 5 are required"),
            });
        }
        let parser = CronParser::builder()
            .seconds(Seconds::Disallowed)
            .year(Year::Disallowed)
            .build();
        let parsed = parser.parse(cron).map_err(|e| CronError::Pattern {
            pattern: cron.to_owned(),
            reason: e.to_string(),
        })?;
        let tz = TimeZone::get(zone).map_err(|_| CronError::UnknownZone(zone.to_owned()))?;
        Ok(Self { cron: parsed, tz })
    }

    /// The instant occurrence `c` fires at: its single instant, the earlier of two when the
    /// wall-clock time repeats, or the transition instant when it falls in a gap.
    ///
    /// # Errors
    /// [`CronError::Range`] outside the supported dates.
    pub fn instant(&self, c: DateTime) -> Result<Timestamp, CronError> {
        local_instant(&self.tz, c)
    }

    /// The first occurrence strictly after the wall-clock time `c`.
    ///
    /// # Errors
    /// [`CronError::Range`] when no occurrence exists in the supported range.
    pub fn first_after(&self, c: DateTime) -> Result<DateTime, CronError> {
        self.cron.find_next_occurrence(&c, false).map_err(range)
    }

    /// The last occurrence whose firing instant is at or before `t`, or `None` when there is none
    /// in the searched range. Constant work however long ago the previous occurrence was.
    ///
    /// # Errors
    /// [`CronError::Range`] outside the supported dates.
    pub fn latest_at_or_before(&self, t: Timestamp) -> Result<Option<DateTime>, CronError> {
        let (civil, fold_end) = self.civil_of(t)?;
        let found = match fold_end {
            Some(end) => self.cron.find_previous_occurrence(&end, false),
            None => self.cron.find_previous_occurrence(&civil, true),
        };
        match found {
            Ok(c) => Ok(Some(c)),
            Err(CronerError::TimeSearchLimitExceeded) => Ok(None),
            Err(e) => Err(range(e)),
        }
    }

    /// The first occurrence whose firing instant is after `t` (not in the prefix `P(t)`).
    ///
    /// # Errors
    /// [`CronError::Range`] when no occurrence exists in the supported range.
    pub fn next_after(&self, t: Timestamp) -> Result<DateTime, CronError> {
        let (civil, fold_end) = self.civil_of(t)?;
        match fold_end {
            Some(end) => self.cron.find_next_occurrence(&end, true),
            None => self.cron.find_next_occurrence(&civil, false),
        }
        .map_err(range)
    }

    /// The wall-clock time of `t`, and, when `t` is in the second pass of a fold, the wall-clock
    /// time at which the fold ends.
    fn civil_of(&self, t: Timestamp) -> Result<(DateTime, Option<DateTime>), CronError> {
        let ts = t.as_jiff();
        let offset = self.tz.to_offset(ts);
        let civil = offset.to_datetime(ts);
        let probe = ts
            .checked_add(jiff::SignedDuration::from_nanos(1))
            .unwrap_or(ts);
        let Some(transition) = self.tz.preceding(probe).next() else {
            return Ok((civil, None));
        };
        let at = transition.timestamp();
        let Ok(just_before) = at.checked_sub(jiff::SignedDuration::from_nanos(1)) else {
            return Ok((civil, None));
        };
        let before = self.tz.to_offset(just_before);
        let after = transition.offset();
        if after.seconds() >= before.seconds() {
            return Ok((civil, None));
        }
        // Clocks went back by `before - after` at `at`; `t` is in the second pass when it is
        // less than that long after the transition.
        let fold_len =
            jiff::SignedDuration::from_secs(i64::from(before.seconds() - after.seconds()));
        if ts < at.checked_add(fold_len).map_err(range)? {
            Ok((civil, Some(before.to_datetime(at))))
        } else {
            Ok((civil, None))
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use jiff::civil::date;

    fn berlin(cron: &str) -> CronSchedule {
        CronSchedule::parse(cron, "Europe/Berlin").unwrap()
    }

    fn dt(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> DateTime {
        date(y, mo, d).at(h, mi, 0, 0)
    }

    fn utc(s: &str) -> Timestamp {
        Timestamp::from_jiff(s.parse().unwrap())
    }

    /// The distinct firing instants, in order, with the latest civil occurrence for each (the
    /// scheduler's key).
    fn fired(s: &CronSchedule, from: DateTime, to: DateTime) -> Vec<(DateTime, Timestamp)> {
        let mut out: Vec<(DateTime, Timestamp)> = Vec::new();
        let mut c = s.first_after(from).unwrap();
        while c <= to {
            let i = s.instant(c).unwrap();
            match out.last_mut() {
                Some(last) if last.1 == i => last.0 = c,
                _ => out.push((c, i)),
            }
            c = s.first_after(c).unwrap();
        }
        out
    }

    fn local(zone: &str, c: DateTime) -> Timestamp {
        local_instant(&TimeZone::get(zone).unwrap(), c).unwrap()
    }

    #[test]
    fn local_instant_follows_the_dst_rule() {
        assert_eq!(
            local("Europe/Berlin", dt(2026, 7, 1, 12, 0)),
            utc("2026-07-01T10:00:00Z")
        );
        // Spring-forward gap: the transition instant (03:00 CEST), not 01:30Z.
        assert_eq!(
            local("Europe/Berlin", dt(2026, 3, 29, 2, 30)),
            utc("2026-03-29T01:00:00Z")
        );
        // Fall-back fold: the first (CEST) occurrence.
        assert_eq!(
            local("Europe/Berlin", dt(2026, 10, 25, 2, 30)),
            utc("2026-10-25T00:30:00Z")
        );
        assert_eq!(
            local("America/New_York", dt(2026, 3, 8, 2, 30)),
            utc("2026-03-08T07:00:00Z")
        );
        // Lord Howe shifts by 30 minutes: 02:00 -> 02:30 on 2026-10-04 (+10:30 -> +11).
        assert_eq!(
            local("Australia/Lord_Howe", dt(2026, 10, 4, 2, 15)),
            utc("2026-10-03T15:30:00Z")
        );
    }

    #[test]
    fn local_times_round_trip_through_their_stored_form() {
        let c = dt(2026, 10, 25, 2, 30);
        assert_eq!(format_local(c), "2026-10-25T02:30:00");
        assert_eq!(parse_local("2026-10-25T02:30:00").unwrap(), c);
        assert!(parse_local("2026-10-25 02:30").is_err());
    }

    #[test]
    fn six_fields_and_bad_input_are_errors() {
        assert!(matches!(
            CronSchedule::parse("0 30 2 * * *", "UTC"),
            Err(CronError::Pattern { .. })
        ));
        assert!(matches!(
            CronSchedule::parse("not a cron", "UTC"),
            Err(CronError::Pattern { .. })
        ));
        assert!(matches!(
            CronSchedule::parse("* * * *", "UTC"),
            Err(CronError::Pattern { .. })
        ));
        assert!(matches!(
            CronSchedule::parse("@daily", "UTC"),
            Err(CronError::Pattern { .. })
        ));
        assert!(matches!(
            CronSchedule::parse("* * * * *", "Mars/Olympus"),
            Err(CronError::UnknownZone(_))
        ));
        assert!(CronSchedule::parse("*/5 * * * *", "UTC").is_ok());
    }

    #[test]
    fn a_daily_time_in_the_gap_fires_once_at_the_transition() {
        let s = berlin("30 2 * * *");
        let got = fired(&s, dt(2026, 3, 27, 12, 0), dt(2026, 3, 31, 0, 0));
        let instants: Vec<String> = got.iter().map(|(_, i)| i.to_string()).collect();
        assert_eq!(
            instants,
            [
                "2026-03-28T01:30:00Z", // 28 March 02:30 CET
                "2026-03-29T01:00:00Z", // 29 March: 02:30 does not exist; 03:00 CEST
                "2026-03-30T00:30:00Z", // 30 March 02:30 CEST
            ]
        );
    }

    #[test]
    fn a_daily_time_in_the_fold_fires_once_at_the_first_occurrence() {
        let s = berlin("30 2 * * *");
        let got = fired(&s, dt(2026, 10, 24, 12, 0), dt(2026, 10, 26, 12, 0));
        let instants: Vec<String> = got.iter().map(|(_, i)| i.to_string()).collect();
        assert_eq!(
            instants,
            [
                "2026-10-25T00:30:00Z", // 02:30 CEST, the first occurrence
                "2026-10-26T01:30:00Z", // 26 October 02:30 CET
            ]
        );
    }

    #[test]
    fn a_quarter_hour_pattern_never_repeats_a_wall_clock_time_in_the_fold() {
        let s = berlin("*/15 * * * *");
        let got = fired(&s, dt(2026, 10, 25, 1, 50), dt(2026, 10, 25, 3, 15));
        let local: Vec<String> = got
            .iter()
            .map(|(c, _)| c.strftime("%H:%M").to_string())
            .collect();
        assert_eq!(
            local,
            ["02:00", "02:15", "02:30", "02:45", "03:00", "03:15"]
        );
        let instants: Vec<String> = got.iter().map(|(_, i)| i.to_string()).collect();
        assert_eq!(
            instants,
            [
                "2026-10-25T00:00:00Z", // 02:00 CEST
                "2026-10-25T00:15:00Z",
                "2026-10-25T00:30:00Z",
                "2026-10-25T00:45:00Z", // 02:45 CEST
                "2026-10-25T02:00:00Z", // 03:00 CET
                "2026-10-25T02:15:00Z",
            ]
        );
    }

    #[test]
    fn a_quarter_hour_pattern_across_spring_forward_fires_the_gap_once() {
        let s = berlin("*/15 * * * *");
        let got = fired(&s, dt(2026, 3, 29, 1, 30), dt(2026, 3, 29, 3, 30));
        let instants: Vec<String> = got.iter().map(|(_, i)| i.to_string()).collect();
        assert_eq!(
            instants,
            [
                "2026-03-29T00:45:00Z", // 01:45 CET
                "2026-03-29T01:00:00Z", // 03:00 CEST, shared by 02:00..02:45 and 03:00
                "2026-03-29T01:15:00Z",
                "2026-03-29T01:30:00Z",
            ]
        );
        // The first of the gap's occurrences is keyed by the latest: 03:00 itself.
        assert_eq!(got[1].0, dt(2026, 3, 29, 3, 0));
        let gap: Vec<DateTime> = (0..4).map(|k| dt(2026, 3, 29, 2, 15 * k)).collect();
        for c in gap {
            assert_eq!(s.instant(c).unwrap(), utc("2026-03-29T01:00:00Z"), "{c}");
        }
    }

    #[test]
    fn mondays_at_eight_stay_at_eight_local() {
        let s = berlin("0 8 * * 1");
        let got = fired(&s, dt(2026, 3, 20, 0, 0), dt(2026, 3, 31, 0, 0));
        let instants: Vec<String> = got.iter().map(|(_, i)| i.to_string()).collect();
        assert_eq!(
            instants,
            [
                "2026-03-23T07:00:00Z", // CET
                "2026-03-30T06:00:00Z", // CEST
            ]
        );
        let got = fired(&s, dt(2026, 10, 20, 0, 0), dt(2026, 11, 3, 0, 0));
        let instants: Vec<String> = got.iter().map(|(_, i)| i.to_string()).collect();
        assert_eq!(
            instants,
            [
                "2026-10-26T07:00:00Z", // 26 October is CET
                "2026-11-02T07:00:00Z",
            ]
        );
    }

    #[test]
    fn utc_is_unaffected() {
        let s = CronSchedule::parse("0 * * * *", "UTC").unwrap();
        let got = fired(&s, dt(2026, 3, 29, 0, 30), dt(2026, 3, 29, 3, 30));
        let local: Vec<String> = got.iter().map(|(_, i)| i.to_string()).collect();
        assert_eq!(
            local,
            [
                "2026-03-29T01:00:00Z",
                "2026-03-29T02:00:00Z",
                "2026-03-29T03:00:00Z"
            ]
        );
    }

    #[test]
    fn interval_patterns_fire_the_missing_time_at_the_first_valid_instant() {
        // 30 * * * *: 01:30 CET, then 03:00 CEST (for the missing 02:30), then 03:30 CEST.
        let s = berlin("30 * * * *");
        let got = fired(&s, dt(2026, 3, 29, 1, 0), dt(2026, 3, 29, 3, 40));
        let instants: Vec<String> = got.iter().map(|(_, i)| i.to_string()).collect();
        assert_eq!(
            instants,
            [
                "2026-03-29T00:30:00Z",
                "2026-03-29T01:00:00Z",
                "2026-03-29T01:30:00Z"
            ]
        );
        assert_eq!(got[1].0, dt(2026, 3, 29, 2, 30));
        // 30 */2 * * *: 00:30 CET, 03:00 CEST (for 02:30), 04:30 CEST.
        let s = berlin("30 */2 * * *");
        let got = fired(&s, dt(2026, 3, 29, 0, 0), dt(2026, 3, 29, 5, 0));
        let instants: Vec<String> = got.iter().map(|(_, i)| i.to_string()).collect();
        assert_eq!(
            instants,
            [
                "2026-03-28T23:30:00Z",
                "2026-03-29T01:00:00Z",
                "2026-03-29T02:30:00Z"
            ]
        );
        // 0 2 * * *: 03:00 CEST once.
        let s = berlin("0 2 * * *");
        let got = fired(&s, dt(2026, 3, 29, 0, 0), dt(2026, 3, 29, 23, 59));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, utc("2026-03-29T01:00:00Z"));
        // The shared transition instant: the latest occurrence at or before 03:00 CEST is 03:00.
        let s = berlin("*/15 * * * *");
        assert_eq!(
            s.latest_at_or_before(utc("2026-03-29T01:00:00Z")).unwrap(),
            Some(dt(2026, 3, 29, 3, 0))
        );
    }

    #[test]
    fn searches_in_the_second_pass_of_the_fold_use_the_same_occurrence_set() {
        let s = berlin("*/15 * * * *");
        // 02:05 CET = 01:05Z on 25 October: the second pass. 02:45 CEST already fired.
        let t = utc("2026-10-25T01:05:00Z");
        assert_eq!(
            s.latest_at_or_before(t).unwrap(),
            Some(dt(2026, 10, 25, 2, 45))
        );
        assert_eq!(s.next_after(t).unwrap(), dt(2026, 10, 25, 3, 0));
        // 02:59 CET = 01:59Z: still 02:45; 03:00 CET = 02:00Z: 03:00.
        let t = utc("2026-10-25T01:59:00Z");
        assert_eq!(
            s.latest_at_or_before(t).unwrap(),
            Some(dt(2026, 10, 25, 2, 45))
        );
        assert_eq!(s.next_after(t).unwrap(), dt(2026, 10, 25, 3, 0));
        let t = utc("2026-10-25T02:00:00Z");
        assert_eq!(
            s.latest_at_or_before(t).unwrap(),
            Some(dt(2026, 10, 25, 3, 0))
        );
        assert_eq!(s.next_after(t).unwrap(), dt(2026, 10, 25, 3, 15));
        // 02:50 CEST = 00:50Z, first pass.
        let t = utc("2026-10-25T00:50:00Z");
        assert_eq!(
            s.latest_at_or_before(t).unwrap(),
            Some(dt(2026, 10, 25, 2, 45))
        );
        assert_eq!(s.next_after(t).unwrap(), dt(2026, 10, 25, 3, 0));
        // The first pass at 02:05 CEST = 00:05Z: next is 02:15 CEST.
        let t = utc("2026-10-25T00:05:00Z");
        assert_eq!(
            s.latest_at_or_before(t).unwrap(),
            Some(dt(2026, 10, 25, 2, 0))
        );
        assert_eq!(s.next_after(t).unwrap(), dt(2026, 10, 25, 2, 15));
        // The very first instant of the second pass, 01:00Z = 02:00 CET.
        let t = utc("2026-10-25T01:00:00Z");
        assert_eq!(
            s.latest_at_or_before(t).unwrap(),
            Some(dt(2026, 10, 25, 2, 45))
        );
    }

    #[test]
    fn an_hourly_pattern_in_the_second_pass_of_the_fold() {
        let s = berlin("0 * * * *");
        // 02:30 CET = 01:30Z.
        let t = utc("2026-10-25T01:30:00Z");
        assert_eq!(
            s.latest_at_or_before(t).unwrap(),
            Some(dt(2026, 10, 25, 2, 0))
        );
        assert_eq!(s.next_after(t).unwrap(), dt(2026, 10, 25, 3, 0));
    }

    #[test]
    fn a_search_after_a_long_gap_returns_at_once() {
        let s = berlin("* * * * *");
        let t = utc("2026-06-30T12:00:30Z");
        let started = std::time::Instant::now();
        assert_eq!(
            s.latest_at_or_before(t).unwrap(),
            Some(dt(2026, 6, 30, 14, 0))
        );
        assert!(started.elapsed() < std::time::Duration::from_millis(100));
        let s = berlin("0 * * * *");
        let started = std::time::Instant::now();
        assert!(s.latest_at_or_before(t).unwrap().is_some());
        assert!(started.elapsed() < std::time::Duration::from_millis(100));
    }

    #[test]
    fn a_normal_search_is_closed_at_the_wall_clock_time() {
        let s = berlin("*/15 * * * *");
        // 02:30 CEST on 20 October (no transition near): at-or-before includes 02:30.
        let t = utc("2026-10-20T00:30:00Z");
        assert_eq!(
            s.latest_at_or_before(t).unwrap(),
            Some(dt(2026, 10, 20, 2, 30))
        );
        assert_eq!(s.next_after(t).unwrap(), dt(2026, 10, 20, 2, 45));
    }

    mod props {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn instant_is_non_decreasing_over_occurrences(
                pattern in prop::sample::select(vec![
                    "* * * * *", "*/15 * * * *", "30 * * * *", "30 */2 * * *", "0 2 * * *",
                    "30 2 * * *", "0 8 * * 1", "*/7 1-4 * * *", "5,35 2,3 * * *", "0 * * * *",
                ]),
                zone in prop::sample::select(vec!["Europe/Berlin", "America/New_York", "UTC", "Australia/Lord_Howe"]),
                start_minutes in 0_i64..(60 * 24 * 40),
                from_transition in prop::sample::select(vec![
                    date(2026, 3, 14).at(0, 0, 0, 0), date(2026, 10, 10).at(0, 0, 0, 0),
                    date(2026, 3, 1).at(0, 0, 0, 0), date(2026, 10, 25).at(0, 0, 0, 0),
                ]),
            ) {
                let s = CronSchedule::parse(pattern, zone).unwrap();
                let start = from_transition
                    .checked_add(jiff::SignedDuration::from_mins(start_minutes))
                    .unwrap();
                let mut c = s.first_after(start).unwrap();
                let mut last = s.instant(c).unwrap();
                for _ in 0..60 {
                    c = s.first_after(c).unwrap();
                    let i = s.instant(c).unwrap();
                    prop_assert!(i >= last, "{c} fires at {i}, before {last}");
                    last = i;
                }
            }

            #[test]
            fn the_searches_split_the_occurrences_exactly_at_the_instant(
                pattern in prop::sample::select(vec![
                    "* * * * *", "*/15 * * * *", "30 * * * *", "30 */2 * * *", "0 2 * * *",
                    "0 * * * *", "*/7 1-4 * * *",
                ]),
                zone in prop::sample::select(vec!["Europe/Berlin", "America/New_York", "UTC"]),
                base in prop::sample::select(vec![
                    "2026-03-28T20:00:00Z", "2026-10-24T20:00:00Z", "2026-03-08T04:00:00Z",
                    "2026-11-01T03:00:00Z",
                ]),
                offset_minutes in 0_i64..(60 * 12),
            ) {
                let s = CronSchedule::parse(pattern, zone).unwrap();
                let t = Timestamp::from_jiff(
                    base.parse::<jiff::Timestamp>().unwrap()
                        .checked_add(jiff::SignedDuration::from_mins(offset_minutes)).unwrap(),
                );
                let latest = s.latest_at_or_before(t).unwrap().unwrap();
                let next = s.next_after(t).unwrap();
                prop_assert!(s.instant(latest).unwrap() <= t, "latest {latest} fires after {t}");
                prop_assert!(s.instant(next).unwrap() > t, "next {next} fires at or before {t}");
                // Nothing between them: the next occurrence after the latest is `next`.
                prop_assert_eq!(s.first_after(latest).unwrap(), next);
            }
        }
    }
}
