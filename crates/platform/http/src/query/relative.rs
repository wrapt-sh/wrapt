//! Relative date values (ADR-0004 D14): `today`, `yesterday`, `tomorrow`, `start_of_week`
//! (ISO Monday), `end_of_week` (Sunday), `start_of_month` and `[+-]<n><d|w|m|y>`.
//!
//! A relative value is parsed when a query is validated and resolved when it is compiled, against
//! the clock of the request. For a `Date` field it resolves to a date; for an `Instant` field to
//! the first instant of that date in the supplied zone (UTC by default). A date skipped entirely
//! by a zone resolves to the start of the next existing date.

use jiff::ToSpan;
use jiff::tz::TimeZone;
use wrapt_core::query::QueryError;
use wrapt_core::time::{Date, Timestamp};

/// The largest `<n>` in an offset such as `+30d`.
pub const MAX_OFFSET: u32 = 99_999;

/// The unit of an offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// `d`: days.
    Day,
    /// `w`: weeks.
    Week,
    /// `m`: calendar months (the day clamps to the month's length).
    Month,
    /// `y`: calendar years.
    Year,
}

/// A parsed relative expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relative {
    /// `today`.
    Today,
    /// `yesterday`.
    Yesterday,
    /// `tomorrow`.
    Tomorrow,
    /// `start_of_week`: the Monday on or before today.
    StartOfWeek,
    /// `end_of_week`: the Sunday on or after today.
    EndOfWeek,
    /// `start_of_month`: the first of this month.
    StartOfMonth,
    /// `[+-]<n><d|w|m|y>`, counted from today.
    Offset {
        /// Whether the sign was `-`.
        negative: bool,
        /// The count.
        amount: u32,
        /// The unit.
        unit: Unit,
    },
}

fn bad(expression: &str) -> QueryError {
    QueryError::new(format!(
        "invalid relative value {expression:?}: expected today, yesterday, tomorrow, \
         start_of_week, end_of_week, start_of_month or an offset such as +7d, -2w, +1m, -1y"
    ))
}

impl Relative {
    /// Parses a relative expression.
    ///
    /// # Errors
    /// `invalid_query` when the text is not in the grammar.
    pub fn parse(s: &str) -> Result<Self, QueryError> {
        match s {
            "today" => return Ok(Self::Today),
            "yesterday" => return Ok(Self::Yesterday),
            "tomorrow" => return Ok(Self::Tomorrow),
            "start_of_week" => return Ok(Self::StartOfWeek),
            "end_of_week" => return Ok(Self::EndOfWeek),
            "start_of_month" => return Ok(Self::StartOfMonth),
            _ => {}
        }
        let negative = match s.as_bytes().first() {
            Some(b'+') => false,
            Some(b'-') => true,
            _ => return Err(bad(s)),
        };
        let rest = &s[1..];
        let unit = match rest.as_bytes().last() {
            Some(b'd') => Unit::Day,
            Some(b'w') => Unit::Week,
            Some(b'm') => Unit::Month,
            Some(b'y') => Unit::Year,
            _ => return Err(bad(s)),
        };
        let digits = &rest[..rest.len() - 1];
        if digits.is_empty() || digits.len() > 5 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad(s));
        }
        let amount: u32 = digits.parse().map_err(|_| bad(s))?;
        Ok(Self::Offset {
            negative,
            amount,
            unit,
        })
    }

    /// Whether `s` is in the grammar (a cheap check for the DSL).
    #[must_use]
    pub fn is_valid(s: &str) -> bool {
        Self::parse(s).is_ok()
    }

    /// Resolves to a date, counting from the UTC date of `now`.
    ///
    /// # Errors
    /// `invalid_query` when the result is outside the supported dates (years 0000 to 9999).
    pub fn resolve_date(self, now: Timestamp) -> Result<Date, QueryError> {
        self.resolve_date_in(now, &TimeZone::UTC)
    }

    /// Resolves to a date, counting from the civil date of `now` in `zone`.
    ///
    /// # Errors
    /// As [`Relative::resolve_date`].
    pub fn resolve_date_in(self, now: Timestamp, zone: &TimeZone) -> Result<Date, QueryError> {
        let out_of_range = || QueryError::new("the relative value is outside the supported dates");
        let today = now.as_jiff().to_zoned(zone.clone()).date();
        let date = match self {
            Self::Today => today,
            Self::Yesterday => today.checked_sub(1.day()).map_err(|_| out_of_range())?,
            Self::Tomorrow => today.checked_add(1.day()).map_err(|_| out_of_range())?,
            Self::StartOfWeek => {
                let back = i64::from(today.weekday().to_monday_zero_offset());
                today.checked_sub(back.days()).map_err(|_| out_of_range())?
            }
            Self::EndOfWeek => {
                let ahead = 6 - i64::from(today.weekday().to_monday_zero_offset());
                today
                    .checked_add(ahead.days())
                    .map_err(|_| out_of_range())?
            }
            Self::StartOfMonth => today.first_of_month(),
            Self::Offset {
                negative,
                amount,
                unit,
            } => {
                let n = i64::from(amount);
                let n = if negative { -n } else { n };
                let span = jiff::Span::new();
                let span = match unit {
                    Unit::Day => span.try_days(n),
                    Unit::Week => span.try_weeks(n),
                    Unit::Month => span.try_months(n),
                    Unit::Year => span.try_years(n),
                }
                .map_err(|_| out_of_range())?;
                today.checked_add(span).map_err(|_| out_of_range())?
            }
        };
        Date::from_jiff(date).map_err(|_| out_of_range())
    }

    /// Resolves to an instant: the start of the resolved date, UTC.
    ///
    /// # Errors
    /// As [`Relative::resolve_date`].
    pub fn resolve_instant(self, now: Timestamp) -> Result<Timestamp, QueryError> {
        self.resolve_instant_in(now, &TimeZone::UTC)
    }

    /// Resolves to the first instant of the resolved civil date in `zone`. A skipped midnight
    /// starts at the first valid instant; a skipped date advances to the next existing date.
    ///
    /// # Errors
    /// As [`Relative::resolve_date`], or when the instant is outside the supported range.
    pub fn resolve_instant_in(
        self,
        now: Timestamp,
        zone: &TimeZone,
    ) -> Result<Timestamp, QueryError> {
        let date = self.resolve_date_in(now, zone)?;
        let zoned = date
            .as_jiff()
            .to_zoned(zone.clone())
            .and_then(|zoned| zoned.start_of_day())
            .map_err(|_| QueryError::new("the relative value is outside the supported dates"))?;
        Ok(Timestamp::from_jiff(zoned.timestamp()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn now() -> Timestamp {
        // A Thursday.
        "2026-10-22T15:30:45.5Z".parse().unwrap()
    }

    fn date(s: &str) -> Date {
        s.parse().unwrap()
    }

    #[rstest]
    #[case("today", "2026-10-22")]
    #[case("yesterday", "2026-10-21")]
    #[case("tomorrow", "2026-10-23")]
    #[case("start_of_week", "2026-10-19")]
    #[case("start_of_month", "2026-10-01")]
    #[case("+7d", "2026-10-29")]
    #[case("-7d", "2026-10-15")]
    #[case("+0d", "2026-10-22")]
    #[case("-1w", "2026-10-15")]
    #[case("+2w", "2026-11-05")]
    #[case("+1m", "2026-11-22")]
    #[case("-1m", "2026-09-22")]
    #[case("+3m", "2027-01-22")]
    #[case("-1y", "2025-10-22")]
    #[case("+1y", "2027-10-22")]
    fn resolves_against_a_fixed_instant(#[case] expr: &str, #[case] expected: &str) {
        let r = Relative::parse(expr).unwrap();
        assert_eq!(r.resolve_date(now()).unwrap(), date(expected), "{expr}");
        let at = r.resolve_instant(now()).unwrap();
        assert_eq!(at.to_string(), format!("{expected}T00:00:00Z"), "{expr}");
    }

    #[test]
    fn start_of_week_is_monday_even_on_sunday_and_monday() {
        let r = Relative::StartOfWeek;
        let sunday: Timestamp = "2026-10-25T23:59:59Z".parse().unwrap();
        let monday: Timestamp = "2026-10-19T00:00:00Z".parse().unwrap();
        assert_eq!(r.resolve_date(sunday).unwrap(), date("2026-10-19"));
        assert_eq!(r.resolve_date(monday).unwrap(), date("2026-10-19"));
    }

    #[test]
    fn month_arithmetic_clamps_the_day() {
        let jan31: Timestamp = "2026-01-31T10:00:00Z".parse().unwrap();
        let r = Relative::parse("+1m").unwrap();
        assert_eq!(r.resolve_date(jan31).unwrap(), date("2026-02-28"));
        let leap: Timestamp = "2028-02-29T10:00:00Z".parse().unwrap();
        let r = Relative::parse("+1y").unwrap();
        assert_eq!(r.resolve_date(leap).unwrap(), date("2029-02-28"));
    }

    #[test]
    fn the_utc_date_decides_near_midnight() {
        let late: Timestamp = "2026-10-22T23:59:59.999999Z".parse().unwrap();
        assert_eq!(
            Relative::Today.resolve_date(late).unwrap(),
            date("2026-10-22")
        );
    }

    #[rstest]
    #[case("")]
    #[case("now")]
    #[case("Today")]
    #[case("7d")]
    #[case("+d")]
    #[case("+7")]
    #[case("+7x")]
    #[case("+-7d")]
    #[case("+7 d")]
    #[case("+1.5d")]
    #[case("+100000d")]
    #[case("++7d")]
    #[case("+７d")]
    fn bad_expressions_are_rejected(#[case] expr: &str) {
        let err = Relative::parse(expr).unwrap_err();
        assert!(err.message().contains("relative"), "{err}");
    }

    #[test]
    fn out_of_range_results_are_errors_not_panics() {
        let r = Relative::parse("+99999y").unwrap();
        assert!(r.resolve_date(now()).is_err());
        let r = Relative::parse("-99999y").unwrap();
        assert!(r.resolve_instant(now()).is_err());
    }

    const ZONES: [&str; 12] = [
        "UTC",
        "Europe/Berlin",
        "America/New_York",
        "America/St_Johns",
        "Asia/Kathmandu",
        "Australia/Lord_Howe",
        "America/Santiago",
        "America/Havana",
        "Pacific/Kiritimati",
        "Pacific/Pago_Pago",
        "Etc/GMT+12",
        "Pacific/Apia",
    ];

    fn assert_first_instant(at: Timestamp, expected: Date, zone: &TimeZone) {
        let instant = at.as_jiff();
        assert_eq!(instant.to_zoned(zone.clone()).date(), expected.as_jiff());
        // Check the second before, not the nanosecond before: zone transitions fall on whole
        // seconds, and jiff 0.2.38 picks the wrong offset for a timestamp with a fractional
        // second before 1970 (it uses the later whole second), so `instant - 1ns` reads as the
        // new offset's date at a spring-forward midnight such as Santiago 1969-11-23 04:00Z.
        let before = instant.checked_sub(1.seconds()).unwrap();
        assert!(before.to_zoned(zone.clone()).date() < expected.as_jiff());
    }

    #[test]
    fn end_of_week_parses_and_is_sunday_on_or_after_today() {
        assert_eq!(Relative::parse("end_of_week").unwrap(), Relative::EndOfWeek);
        assert!(Relative::is_valid("end_of_week"));
        assert!(
            Relative::parse("now")
                .unwrap_err()
                .message()
                .contains("end_of_week")
        );
        for (at, expected) in [
            ("2026-10-19T00:00:00Z", "2026-10-25"),
            ("2026-10-24T10:30:00Z", "2026-10-25"),
            ("2026-10-25T23:59:59Z", "2026-10-25"),
        ] {
            assert_eq!(
                Relative::EndOfWeek
                    .resolve_date(at.parse().unwrap())
                    .unwrap(),
                date(expected)
            );
        }
    }

    #[test]
    fn one_instant_has_different_dates_across_the_date_line() {
        let at = "2026-10-24T10:30:00Z".parse().unwrap();
        for (name, expected) in [
            ("Pacific/Kiritimati", "2026-10-25"),
            ("Pacific/Pago_Pago", "2026-10-23"),
        ] {
            let zone = TimeZone::get(name).unwrap();
            assert_eq!(
                Relative::Today.resolve_date_in(at, &zone).unwrap(),
                date(expected)
            );
            assert_first_instant(
                Relative::Today.resolve_instant_in(at, &zone).unwrap(),
                date(expected),
                &zone,
            );
        }
    }

    #[rstest]
    #[case("America/Santiago")]
    #[case("America/Havana")]
    fn midnight_spring_forward_starts_at_the_first_valid_instant(#[case] name: &str) {
        let zone = TimeZone::get(name).unwrap();
        // Discover the skipped midnight from this test's tz database, not a hard-coded date.
        let first = jiff::civil::date(2026, 1, 1);
        let (civil, noon) = (0..365)
            .find_map(|offset| {
                let civil = first.checked_add(offset.days()).unwrap();
                let noon = civil.at(12, 0, 0, 0).to_zoned(zone.clone()).unwrap();
                (noon.start_of_day().unwrap().hour() > 0).then_some((civil, noon))
            })
            .expect("a spring-forward transition at midnight in 2026");
        let at = Timestamp::from_jiff(noon.timestamp());
        let start = Relative::Today.resolve_instant_in(at, &zone).unwrap();
        assert_eq!(start.as_jiff(), noon.start_of_day().unwrap().timestamp());
        assert_first_instant(start, Date::from_jiff(civil).unwrap(), &zone);
    }

    #[test]
    fn santiago_1969_spring_forward_midnight_starts_at_the_transition() {
        // Chile skipped 1969-11-22T24:00 -04: the clock went from 23:59:59 (-04) to 01:00 (-03)
        // at 1969-11-23T04:00:00Z, so the first instant of 1969-11-23 is that transition.
        let zone = TimeZone::get("America/Santiago").unwrap();
        let at = Timestamp::from_jiff(jiff::Timestamp::new(209_361_600, 0).unwrap());
        let relative = Relative::parse("-2462d").unwrap();
        let resolved = relative.resolve_date_in(at, &zone).unwrap();
        assert_eq!(resolved, date("1969-11-23"));
        let start = relative.resolve_instant_in(at, &zone).unwrap();
        assert_eq!(start, "1969-11-23T04:00:00Z".parse().unwrap());
        assert_first_instant(start, resolved, &zone);
    }

    #[rstest]
    #[case("2026-03-29", "2026-03-28T23:00:00Z", 23)]
    #[case("2026-10-25", "2026-10-24T22:00:00Z", 25)]
    fn berlin_dst_days_have_the_expected_boundaries(
        #[case] civil: &str,
        #[case] start: &str,
        #[case] hours: i64,
    ) {
        let zone = TimeZone::get("Europe/Berlin").unwrap();
        let noon = date(civil)
            .as_jiff()
            .at(12, 0, 0, 0)
            .to_zoned(zone.clone())
            .unwrap();
        let at = Timestamp::from_jiff(noon.timestamp());
        let today = Relative::Today.resolve_instant_in(at, &zone).unwrap();
        let tomorrow = Relative::Tomorrow.resolve_instant_in(at, &zone).unwrap();
        assert_eq!(today, start.parse().unwrap());
        assert_eq!(
            tomorrow.as_jiff().as_second() - today.as_jiff().as_second(),
            hours * 3600
        );
        assert_first_instant(today, date(civil), &zone);
    }

    #[test]
    fn apia_skipped_date_resolves_to_the_end_of_the_gap() {
        let zone = TimeZone::get("Pacific/Apia").unwrap();
        let noon = jiff::civil::date(2011, 12, 31)
            .at(12, 0, 0, 0)
            .to_zoned(zone.clone())
            .unwrap();
        let at = Timestamp::from_jiff(noon.timestamp());
        assert_eq!(
            Relative::Yesterday.resolve_date_in(at, &zone).unwrap(),
            date("2011-12-30")
        );
        let skipped = Relative::Yesterday.resolve_instant_in(at, &zone).unwrap();
        assert_eq!(skipped, "2011-12-30T10:00:00Z".parse().unwrap());
        assert_first_instant(skipped, date("2011-12-31"), &zone);
        let two_days = Relative::parse("-2d").unwrap();
        assert_eq!(
            two_days.resolve_date_in(at, &zone).unwrap(),
            date("2011-12-29")
        );
        let existing = two_days.resolve_instant_in(at, &zone).unwrap();
        assert_eq!(existing, "2011-12-29T10:00:00Z".parse().unwrap());
        assert_first_instant(existing, date("2011-12-29"), &zone);
    }

    #[test]
    fn st_johns_1988_autumn_transition_day_contains_the_instant() {
        // Found by relative_zone_properties on CI (2026-11-26): seconds = 594178260, zone_index = 3.
        let zone = TimeZone::get(ZONES[3]).unwrap();
        assert_eq!(ZONES[3], "America/St_Johns");
        let at = Timestamp::from_jiff(jiff::Timestamp::new(594_178_260, 0).unwrap());
        let start = Relative::Today.resolve_instant_in(at, &zone).unwrap();
        let next = Relative::Tomorrow.resolve_instant_in(at, &zone).unwrap();
        // Local midnight 1988-10-30 comes first at 01:30Z, then the clock goes back at 00:01
        // (01:31Z) to 22:01 on the 29th, so the 29th resumes after `next`: `Tomorrow` stays the
        // first midnight, and the instant is on the 29th after it.
        assert_eq!(start, "1988-10-29T01:30:00Z".parse().unwrap());
        assert_eq!(next, "1988-10-30T01:30:00Z".parse().unwrap());
        assert!(start <= at && at >= next);
        assert_eq!(
            at.as_jiff().to_zoned(zone).date(),
            date("1988-10-29").as_jiff()
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(512))]

        #[test]
        fn relative_zone_properties(
            seconds in 0_i64..4_133_980_800,
            nanos in 0_i32..1_000_000_000,
            zone_index in 0_usize..ZONES.len(),
            offset in -3650_i64..=3650,
        ) {
            use proptest::prelude::*;
            let at = Timestamp::from_jiff(jiff::Timestamp::new(seconds, nanos).unwrap());
            let zone = TimeZone::get(ZONES[zone_index]).unwrap();
            let civil = at.as_jiff().to_zoned(zone.clone()).date();
            prop_assert_eq!(Relative::Today.resolve_date_in(at, &zone).unwrap().as_jiff(), civil);
            let start = Relative::Today.resolve_instant_in(at, &zone).unwrap();
            let next = Relative::Tomorrow.resolve_instant_in(at, &zone).unwrap();
            prop_assert!(start <= at);
            // When midnight falls in a backward transition (St. John's 1988-10-30 00:01 NDT, clocks
            // back two hours), the local date is not contiguous: 00:00 of tomorrow comes first,
            // then the clock returns to the evening of `civil` and the day resumes. `next` is the
            // first midnight, so an instant of that resumed evening lies at or after `next` while
            // still on `civil`. Its date is already asserted equal to `civil` above.
            let resumed_evening = at >= next
                && at.as_jiff().to_zoned(zone.clone()).date() == civil
                && zone
                    .following(next.as_jiff().checked_sub(1.seconds()).unwrap())
                    .next()
                    .is_some_and(|t| {
                        let t = t.timestamp();
                        t <= at.as_jiff()
                            && t.to_zoned(zone.clone()).date() == civil
                            && t.checked_sub(1.seconds()).unwrap().to_zoned(zone.clone()).date()
                                > civil
                    });
            prop_assert!(at < next || resumed_evening);
            assert_first_instant(start, Date::from_jiff(civil).unwrap(), &zone);
            let monday = Relative::StartOfWeek.resolve_date_in(at, &zone).unwrap().as_jiff();
            let sunday = Relative::EndOfWeek.resolve_date_in(at, &zone).unwrap().as_jiff();
            prop_assert_eq!(monday.weekday(), jiff::civil::Weekday::Monday);
            prop_assert_eq!(sunday.weekday(), jiff::civil::Weekday::Sunday);
            prop_assert!(civil.checked_sub(6.days()).unwrap() <= monday && monday <= civil);
            prop_assert!(civil <= sunday && sunday <= civil.checked_add(6.days()).unwrap());
            let relative = Relative::parse(&format!("{offset:+}d")).unwrap();
            prop_assert_eq!(relative.resolve_date_in(at, &zone).unwrap().as_jiff(), civil.checked_add(offset.days()).unwrap());
            prop_assert_eq!(Relative::StartOfMonth.resolve_date_in(at, &zone).unwrap().as_jiff(), civil.first_of_month());
            // Include offsets and every grammar word in the UTC compatibility check.
            for relative in [relative, Relative::Today, Relative::Yesterday, Relative::Tomorrow,
                Relative::StartOfWeek, Relative::EndOfWeek, Relative::StartOfMonth] {
                prop_assert_eq!(relative.resolve_date_in(at, &TimeZone::UTC).unwrap(), relative.resolve_date(at).unwrap());
                prop_assert_eq!(relative.resolve_instant_in(at, &TimeZone::UTC).unwrap(), relative.resolve_instant(at).unwrap());
                let resolved = relative.resolve_date_in(at, &zone).unwrap();
                // Dates skipped entirely have no start of their own; check all existing dates.
                let noon = resolved.as_jiff().at(12, 0, 0, 0).to_zoned(zone.clone()).unwrap();
                if noon.date() == resolved.as_jiff() {
                    assert_first_instant(relative.resolve_instant_in(at, &zone).unwrap(), resolved, &zone);
                }
            }
        }
    }
}
