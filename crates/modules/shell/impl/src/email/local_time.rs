//! Zones, quiet hours and the digest time (plan D7). Pure: no clock, no database.
//!
//! Every wall-clock time becomes an instant through `wrapt_jobs::cron::local_instant`, the rule
//! ADR-0007's scheduler uses (the earlier instant in a fold, the transition instant in a gap), so
//! membership and deadlines are computed on instants only and cannot disagree.

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use wrapt_core::time::Timestamp;
use wrapt_jobs::cron::local_instant;

use crate::prefs::{QuietHours, is_time_of_day};

/// The zone for a person: the preference when set and valid, else the identity's, else UTC. An
/// unparsable zone is logged (without its value) and skipped.
pub fn zone_of(preference: Option<&str>, identity: &str) -> TimeZone {
    zone_and_name_of(preference, identity).0
}

/// The same choice as `zone_of`, retaining the supplied IANA name for the module contract.
pub(crate) fn zone_and_name_of<'a>(
    preference: Option<&'a str>,
    identity: &'a str,
) -> (TimeZone, &'a str) {
    for (source, name) in [("preference", preference), ("identity", Some(identity))] {
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            continue;
        };
        match TimeZone::get(name) {
            Ok(zone) => {
                let name = if zone.iana_name() == Some("UTC") {
                    "UTC"
                } else {
                    name
                };
                return (zone, name);
            }
            Err(_) => tracing::warn!(source, "unparsable time zone; falling through"),
        }
    }
    (TimeZone::UTC, "UTC")
}

fn parse_time(text: &str) -> Option<Time> {
    if !is_time_of_day(text) {
        return None;
    }
    Time::new(text[..2].parse().ok()?, text[3..].parse().ok()?, 0, 0).ok()
}

fn today(now: Timestamp, zone: &TimeZone) -> Date {
    now.as_jiff().to_zoned(zone.clone()).date()
}

fn instant(zone: &TimeZone, date: Date, time: Time) -> Option<Timestamp> {
    local_instant(zone, date.to_datetime(time)).ok()
}

/// The end of the quiet-hours window that contains `now`, else `None`. The result is always
/// strictly after `now`. `start == end`, or an unparsable time, means no quiet hours.
pub fn quiet_until(now: Timestamp, zone: &TimeZone, quiet: &QuietHours) -> Option<Timestamp> {
    let start = parse_time(&quiet.start)?;
    let end = parse_time(&quiet.end)?;
    if start == end {
        return None;
    }
    let d = today(now, zone);
    for offset in [-1i8, 0, 1] {
        let Ok(x) = d.checked_add(jiff::Span::new().days(offset)) else {
            continue;
        };
        let x_end = if start < end {
            x
        } else {
            let Ok(next) = x.checked_add(jiff::Span::new().days(1)) else {
                continue;
            };
            next
        };
        let (Some(from), Some(until)) = (instant(zone, x, start), instant(zone, x_end, end)) else {
            continue;
        };
        if from <= now && now < until {
            return Some(until);
        }
    }
    None
}

/// Today's local date when it is a working day (ISO weekday, Monday = 1) and `now` is at or after
/// the digest time's instant on it.
pub fn digest_due(
    now: Timestamp,
    zone: &TimeZone,
    working_days: &[u8],
    digest_time: &str,
) -> Option<Date> {
    let time = parse_time(digest_time)?;
    let d = today(now, zone);
    let weekday = u8::try_from(d.weekday().to_monday_one_offset()).ok()?;
    if !working_days.contains(&weekday) {
        return None;
    }
    (now >= instant(zone, d, time)?).then_some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn q(start: &str, end: &str) -> QuietHours {
        QuietHours {
            start: start.to_owned(),
            end: end.to_owned(),
        }
    }

    fn zone(name: &str) -> TimeZone {
        TimeZone::get(name).unwrap()
    }

    fn offset_secs(z: &TimeZone) -> i32 {
        z.to_offset(jiff::Timestamp::UNIX_EPOCH).seconds()
    }

    #[test]
    fn zone_preference_wins_then_identity_then_utc() {
        let t = jiff::Timestamp::UNIX_EPOCH;
        let berlin = zone_of(Some("Europe/Berlin"), "America/New_York");
        assert_eq!(berlin.iana_name(), Some("Europe/Berlin"));
        assert_eq!(
            zone_of(None, "America/New_York").iana_name(),
            Some("America/New_York")
        );
        // Unparsable preference falls through to identity, then to UTC.
        assert_eq!(
            zone_of(Some("Not/AZone"), "Asia/Tokyo").iana_name(),
            Some("Asia/Tokyo")
        );
        assert_eq!(
            zone_of(Some("Not/AZone"), "Also/Bad")
                .to_offset(t)
                .seconds(),
            0
        );
        assert_eq!(offset_secs(&zone_of(None, "")), 0);
    }

    #[test]
    fn same_day_window() {
        let z = zone("UTC");
        let w = q("09:00", "17:00");
        assert_eq!(quiet_until(ts("2026-06-01T08:59:00Z"), &z, &w), None);
        assert_eq!(
            quiet_until(ts("2026-06-01T09:00:00Z"), &z, &w),
            Some(ts("2026-06-01T17:00:00Z"))
        );
        assert_eq!(quiet_until(ts("2026-06-01T17:00:00Z"), &z, &w), None);
    }

    #[test]
    fn wrapping_window() {
        let z = zone("UTC");
        let w = q("22:00", "07:00");
        assert_eq!(
            quiet_until(ts("2026-06-01T23:30:00Z"), &z, &w),
            Some(ts("2026-06-02T07:00:00Z"))
        );
        assert_eq!(
            quiet_until(ts("2026-06-02T06:59:00Z"), &z, &w),
            Some(ts("2026-06-02T07:00:00Z"))
        );
        assert_eq!(quiet_until(ts("2026-06-02T07:00:00Z"), &z, &w), None);
        assert_eq!(quiet_until(ts("2026-06-02T12:00:00Z"), &z, &w), None);
    }

    #[test]
    fn equal_or_unparsable_times_mean_no_quiet_hours() {
        let z = zone("UTC");
        let now = ts("2026-06-01T10:00:00Z");
        assert_eq!(quiet_until(now, &z, &q("10:00", "10:00")), None);
        assert_eq!(quiet_until(now, &z, &q("xx", "11:00")), None);
        assert_eq!(quiet_until(now, &z, &q("09:00", "25:00")), None);
    }

    #[test]
    fn spring_forward_window_ends_at_the_transition() {
        let z = zone("Europe/Berlin");
        let w = q("22:00", "02:30");
        assert_eq!(
            quiet_until(ts("2026-03-29T00:59:00Z"), &z, &w),
            Some(ts("2026-03-29T01:00:00Z"))
        );
        assert_eq!(quiet_until(ts("2026-03-29T01:00:00Z"), &z, &w), None);
    }

    #[test]
    fn fall_back_window_ends_at_the_first_occurrence() {
        let z = zone("Europe/Berlin");
        let w = q("22:00", "02:30");
        // First 02:15 (CEST) is 00:15Z; the first 02:30 is 00:30Z.
        assert_eq!(
            quiet_until(ts("2026-10-25T00:15:00Z"), &z, &w),
            Some(ts("2026-10-25T00:30:00Z"))
        );
        // Second 02:15 (CET) is 01:15Z: outside.
        assert_eq!(quiet_until(ts("2026-10-25T01:15:00Z"), &z, &w), None);
        // A window starting at 02:30 on that night starts at the first 02:30.
        let late = q("02:30", "04:00");
        assert_eq!(quiet_until(ts("2026-10-25T00:29:00Z"), &z, &late), None);
        assert!(quiet_until(ts("2026-10-25T00:30:00Z"), &z, &late).is_some());
    }

    #[test]
    fn quiet_hours_never_loop() {
        let step = jiff::SignedDuration::from_mins(5);
        let windows = [
            q("22:00", "07:00"),
            q("01:30", "02:30"),
            q("02:30", "03:30"),
            q("02:00", "02:00"),
        ];
        for name in ["Europe/Berlin", "America/New_York", "Australia/Lord_Howe"] {
            let z = zone(name);
            for w in &windows {
                let mut now = ts("2026-01-01T00:00:00Z").as_jiff();
                let end = ts("2027-01-01T00:00:00Z").as_jiff();
                while now < end {
                    let n = Timestamp::from_jiff(now);
                    if let Some(t) = quiet_until(n, &z, w) {
                        assert!(t > n, "{name} {w:?} {n}");
                        assert_ne!(quiet_until(t, &z, w), Some(t), "{name} {w:?} {n}");
                    }
                    now = now.checked_add(step).unwrap();
                }
            }
        }
    }

    const MON_FRI: [u8; 5] = [1, 2, 3, 4, 5];

    #[test]
    fn digest_due_by_time_of_day() {
        let z = zone("UTC");
        // 2026-06-01 is a Monday.
        assert_eq!(
            digest_due(ts("2026-06-01T08:29:00Z"), &z, &MON_FRI, "08:30"),
            None
        );
        let day = Date::constant(2026, 6, 1);
        assert_eq!(
            digest_due(ts("2026-06-01T08:30:00Z"), &z, &MON_FRI, "08:30"),
            Some(day)
        );
        assert_eq!(
            digest_due(ts("2026-06-01T23:59:00Z"), &z, &MON_FRI, "08:30"),
            Some(day)
        );
    }

    #[test]
    fn digest_due_by_weekday() {
        let z = zone("UTC");
        // Saturday 2026-06-06, Sunday 2026-06-07.
        assert_eq!(
            digest_due(ts("2026-06-06T12:00:00Z"), &z, &MON_FRI, "08:30"),
            None
        );
        assert_eq!(
            digest_due(ts("2026-06-07T12:00:00Z"), &z, &[1, 7], "08:30"),
            Some(Date::constant(2026, 6, 7))
        );
        assert_eq!(
            digest_due(ts("2026-06-07T12:00:00Z"), &z, &MON_FRI, "08:30"),
            None
        );
    }

    #[test]
    fn digest_due_depends_on_the_zone_and_returns_the_local_date() {
        let now = ts("2026-06-01T13:00:00Z");
        // Berlin 15:00 Monday: due. New York 09:00 Monday: due for 08:30; for 09:30 not yet.
        assert!(digest_due(now, &zone("Europe/Berlin"), &MON_FRI, "09:30").is_some());
        assert_eq!(
            digest_due(now, &zone("America/New_York"), &MON_FRI, "09:30"),
            None
        );
        // 23:30Z Sunday is already Monday 01:30 in Berlin: the local date.
        assert_eq!(
            digest_due(
                ts("2026-05-31T23:30:00Z"),
                &zone("Europe/Berlin"),
                &MON_FRI,
                "01:00"
            ),
            Some(Date::constant(2026, 6, 1))
        );
        // 02:00Z on the 2nd is still the 1st in New York: the local date, not the UTC one.
        assert_eq!(
            digest_due(
                ts("2026-06-02T02:00:00Z"),
                &zone("America/New_York"),
                &MON_FRI,
                "08:00"
            ),
            Some(Date::constant(2026, 6, 1))
        );
    }

    #[test]
    fn digest_due_in_a_gap_and_a_fold() {
        let z = zone("Europe/Berlin");
        let all = [1, 2, 3, 4, 5, 6, 7];
        assert_eq!(
            digest_due(ts("2026-03-29T00:59:00Z"), &z, &all, "02:30"),
            None
        );
        assert_eq!(
            digest_due(ts("2026-03-29T01:00:00Z"), &z, &all, "02:30"),
            Some(Date::constant(2026, 3, 29))
        );
        assert_eq!(
            digest_due(ts("2026-10-25T00:29:00Z"), &z, &all, "02:30"),
            None
        );
        assert_eq!(
            digest_due(ts("2026-10-25T00:30:00Z"), &z, &all, "02:30"),
            Some(Date::constant(2026, 10, 25))
        );
    }
}
