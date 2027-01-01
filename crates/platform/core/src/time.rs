//! Time newtypes and the injectable clock (ADR-0003, ADR-0001).
//!
//! All instants are UTC. `Timestamp` and `Date` wrap `jiff` types so storage
//! and wire formats (RFC 3339 with `Z`, `YYYY-MM-DD`) are fixed in one place.

use std::fmt;
use std::str::FromStr;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// A time value that could not be parsed or is out of range.
#[derive(Debug, Clone, thiserror::Error)]
#[error("invalid time value: {0}")]
pub struct TimeParseError(Repr);

#[derive(Debug, Clone, thiserror::Error)]
enum Repr {
    #[error(transparent)]
    Jiff(jiff::Error),
    #[error("expected YYYY-MM-DD")]
    Shape,
    #[error("year outside 0000 to 9999")]
    Range,
}

impl From<jiff::Error> for TimeParseError {
    fn from(e: jiff::Error) -> Self {
        Self(Repr::Jiff(e))
    }
}

impl crate::error::HasErrorCode for TimeParseError {
    fn error_code(&self) -> crate::error::ErrorCode {
        crate::error::ErrorCode::MalformedRequest
    }
}

/// An instant in UTC with microsecond precision (matches `timestamptz`).
///
/// Serialises as RFC 3339 UTC, e.g. `2026-10-20T13:06:11.402Z`; offsets are accepted on input
/// and normalised. Every value has whole microseconds: every constructor (`FromStr`,
/// `Deserialize`, [`Timestamp::from_jiff`], `From<jiff::Timestamp>`, [`SystemClock`] and
/// [`ManualClock::advance`]) rounds finer precision down to whole microseconds, so a value
/// survives a `timestamptz` round trip and equals its own serialised form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct Timestamp(jiff::Timestamp);

impl Timestamp {
    /// Wraps a `jiff` timestamp, rounding finer precision down to whole microseconds.
    #[must_use]
    pub fn from_jiff(ts: jiff::Timestamp) -> Self {
        Self(ts).truncate_to_micros()
    }

    /// The wrapped `jiff` timestamp.
    #[must_use]
    pub const fn as_jiff(self) -> jiff::Timestamp {
        self.0
    }

    /// Nanoseconds since the Unix epoch.
    #[must_use]
    pub fn as_nanosecond(self) -> i128 {
        self.0.as_nanosecond()
    }

    /// Microseconds since the Unix epoch (exact: every value is a whole number of microseconds).
    #[must_use]
    pub fn as_microsecond(self) -> i64 {
        self.0.as_microsecond()
    }

    /// Builds a timestamp from microseconds since the Unix epoch.
    ///
    /// # Errors
    /// Returns an error when the value is outside the supported range.
    pub fn from_microsecond(us: i64) -> Result<Self, TimeParseError> {
        micros_to_jiff(us).map(Self).map_err(TimeParseError::from)
    }

    /// Rounds down to whole microseconds.
    #[must_use]
    pub fn truncate_to_micros(self) -> Self {
        // Round down in nanoseconds: `as_microsecond` truncates toward zero, which before 1970
        // would move the instant later. The floor of an in-range value is in range, because
        // `jiff::Timestamp::MIN` is a whole number of microseconds.
        let ns = self.0.as_nanosecond();
        jiff::Timestamp::from_nanosecond(ns - ns.rem_euclid(1000)).map_or(self, Self)
    }
}

/// Whole microseconds since the epoch as a `jiff` timestamp.
///
/// Goes through nanoseconds: `jiff::Timestamp::from_microsecond` rejects the last 999999
/// microseconds below `jiff::Timestamp::MAX`, but those values are in range. The range is checked
/// here because `jiff-core` asserts on a nanosecond count far outside it.
fn micros_to_jiff(us: i64) -> Result<jiff::Timestamp, jiff::Error> {
    let ns = i128::from(us) * 1000;
    if (jiff::Timestamp::MIN.as_nanosecond()..=jiff::Timestamp::MAX.as_nanosecond()).contains(&ns) {
        jiff::Timestamp::from_nanosecond(ns)
    } else {
        // jiff rejects what the guard let through, with an error that names microseconds.
        jiff::Timestamp::from_microsecond(us)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl FromStr for Timestamp {
    type Err = TimeParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.parse::<jiff::Timestamp>()
            .map(|ts| Self(ts).truncate_to_micros())
            .map_err(TimeParseError::from)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

impl From<jiff::Timestamp> for Timestamp {
    fn from(ts: jiff::Timestamp) -> Self {
        Self::from_jiff(ts)
    }
}

/// A calendar date without a zone (a due date, a report day). Serialises as `YYYY-MM-DD`.
///
/// Grammar accepted by `FromStr` and `Deserialize`: exactly `YYYY-MM-DD` (four, two and two ASCII
/// digits separated by `-`) naming a real calendar date. Times, zone annotations, signed years and
/// compact forms such as `20261020` are rejected.
///
/// The supported range is [`Date::MIN`] (`0000-01-01`) to [`Date::MAX`] (`9999-12-31`), exactly
/// what that grammar can write, so every `Date` round-trips through its string form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct Date(jiff::civil::Date);

impl Date {
    /// The earliest supported date, `0000-01-01`.
    pub const MIN: Self = Self(jiff::civil::Date::constant(0, 1, 1));

    /// The latest supported date, `9999-12-31`.
    pub const MAX: Self = Self(jiff::civil::Date::constant(9999, 12, 31));

    /// Wraps a `jiff` civil date.
    ///
    /// # Errors
    /// Returns an error when the year is outside 0000 to 9999.
    pub fn from_jiff(d: jiff::civil::Date) -> Result<Self, TimeParseError> {
        if (0..=9999).contains(&d.year()) {
            Ok(Self(d))
        } else {
            Err(TimeParseError(Repr::Range))
        }
    }

    /// The wrapped `jiff` date.
    #[must_use]
    pub const fn as_jiff(self) -> jiff::civil::Date {
        self.0
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl FromStr for Date {
    type Err = TimeParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let b = s.as_bytes();
        let shaped = b.len() == 10
            && b.iter().enumerate().all(|(i, c)| {
                if i == 4 || i == 7 {
                    *c == b'-'
                } else {
                    c.is_ascii_digit()
                }
            });
        if !shaped {
            return Err(TimeParseError(Repr::Shape));
        }
        jiff::civil::Date::strptime("%Y-%m-%d", s)
            .map(Self)
            .map_err(TimeParseError::from)
    }
}

impl<'de> Deserialize<'de> for Date {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

impl TryFrom<jiff::civil::Date> for Date {
    type Error = TimeParseError;

    fn try_from(d: jiff::civil::Date) -> Result<Self, Self::Error> {
        Self::from_jiff(d)
    }
}

/// Source of the current time. Take one from `Ctx`; never call `jiff::Timestamp::now()`.
pub trait Clock: Send + Sync + fmt::Debug {
    /// The current instant.
    fn now(&self) -> Timestamp;
}

/// The real wall clock. Rounds down to microseconds so a value survives a `timestamptz` round
/// trip.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    #[allow(clippy::disallowed_methods)] // the one allowed call site (ADR-0001, D7)
    fn now(&self) -> Timestamp {
        Timestamp(jiff::Timestamp::now()).truncate_to_micros()
    }
}

/// Who hears of every new time.
type Listeners = Vec<Box<dyn Fn(Timestamp) + Send>>;

/// A clock tests control by hand.
pub struct ManualClock {
    now: Mutex<Timestamp>,
    told: Mutex<Listeners>,
}

impl fmt::Debug for ManualClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManualClock")
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}

impl ManualClock {
    /// Creates a clock fixed at `start`.
    #[must_use]
    pub fn new(start: Timestamp) -> Self {
        Self {
            now: Mutex::new(start),
            told: Mutex::default(),
        }
    }

    /// Calls `tell` with the time now and with every new one, before `set` and `advance` return: a
    /// program started by a test follows the test's clock this way.
    pub fn tell(&self, tell: impl Fn(Timestamp) + Send + 'static) {
        let now = self.lock();
        tell(*now);
        self.told().push(Box::new(tell));
    }

    /// Sets the current time.
    pub fn set(&self, ts: Timestamp) {
        let mut guard = self.lock();
        *guard = ts;
        self.told().iter().for_each(|tell| tell(ts));
    }

    /// Moves the clock forward (or backward for a negative duration), rounding the result down to
    /// whole microseconds and saturating at the (rounded) range ends.
    pub fn advance(&self, by: jiff::SignedDuration) {
        let mut guard = self.lock();
        *guard = match guard.0.checked_add(by) {
            Ok(next) => Timestamp::from_jiff(next),
            Err(_) if by.is_negative() => Timestamp::from_jiff(jiff::Timestamp::MIN),
            Err(_) => Timestamp::from_jiff(jiff::Timestamp::MAX),
        };
        self.told().iter().for_each(|tell| tell(*guard));
    }

    fn told(&self) -> std::sync::MutexGuard<'_, Listeners> {
        self.told
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Timestamp> {
        self.now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Timestamp {
        *self.lock()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn system_clock_has_microsecond_precision() {
        let clock = SystemClock;
        for _ in 0..100 {
            let ts = clock.now();
            assert_eq!(ts.as_nanosecond() % 1000, 0);
        }
    }

    #[test]
    fn manual_clock_set_and_advance() {
        let start: Timestamp = "2026-10-20T13:06:11.402Z".parse().unwrap();
        let clock = ManualClock::new(start);
        assert_eq!(clock.now(), start);
        clock.advance(jiff::SignedDuration::from_secs(90));
        assert_eq!(clock.now().to_string(), "2026-10-20T13:07:41.402Z");
        let later: Timestamp = "2030-01-01T00:00:00Z".parse().unwrap();
        clock.set(later);
        assert_eq!(clock.now(), later);
    }

    #[test]
    fn manual_clock_advance_saturates_at_the_range_ends() {
        let clock = ManualClock::new("2026-10-20T13:06:11Z".parse().unwrap());
        let max = Timestamp::from_jiff(jiff::Timestamp::MAX);
        let min = Timestamp::from_jiff(jiff::Timestamp::MIN);
        clock.advance(jiff::SignedDuration::MAX);
        assert_eq!(clock.now(), max);
        clock.advance(jiff::SignedDuration::from_secs(1));
        assert_eq!(clock.now(), max);
        clock.advance(jiff::SignedDuration::MIN);
        assert_eq!(clock.now(), min);
        clock.advance(jiff::SignedDuration::from_secs(-1));
        assert_eq!(clock.now(), min);
        assert_eq!(min.as_nanosecond() % 1000, 0);
        assert_eq!(max.as_nanosecond() % 1000, 0);
    }

    #[test]
    fn from_microsecond_accepts_the_last_microseconds_below_the_range_end() {
        for t in [
            Timestamp::from_jiff(jiff::Timestamp::MAX),
            Timestamp::from_jiff(jiff::Timestamp::MIN),
        ] {
            assert_eq!(Timestamp::from_microsecond(t.as_microsecond()).unwrap(), t);
        }
    }

    #[test]
    fn an_out_of_range_microsecond_error_names_microseconds() {
        let err = Timestamp::from_microsecond(i64::MAX).unwrap_err();
        assert!(err.to_string().contains("microseconds"), "{err}");
    }

    #[test]
    fn instants_before_1970_round_down_to_whole_microseconds() {
        let ts: Timestamp = "1969-12-31T23:59:59.9999991Z".parse().unwrap();
        assert_eq!(ts.to_string(), "1969-12-31T23:59:59.999999Z");
        let fine = jiff::Timestamp::from_nanosecond(-1_000_000_001).unwrap();
        let floored = Timestamp::from_jiff(fine);
        assert_eq!(floored.as_nanosecond(), -1_000_001_000);
        assert_eq!(floored.as_microsecond(), -1_000_001);
        assert_eq!(Timestamp::from_microsecond(-1_000_001).unwrap(), floored);
    }

    #[test]
    fn clock_is_object_safe_send_sync() {
        fn assert_traits<T: Send + Sync + std::fmt::Debug + ?Sized>() {}
        assert_traits::<dyn Clock>();
        let c: Arc<dyn Clock> = Arc::new(SystemClock);
        let _ = c.now();
    }

    #[test]
    fn timestamp_serde_rfc3339_utc() {
        let ts: Timestamp = "2026-10-20T13:06:11.402Z".parse().unwrap();
        let json = serde_json::to_string(&ts).unwrap();
        assert_eq!(json, "\"2026-10-20T13:06:11.402Z\"");
        let back: Timestamp = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ts);
        // offsets are normalised to UTC
        let off: Timestamp = serde_json::from_str("\"2026-10-20T15:06:11.402+02:00\"").unwrap();
        assert_eq!(off, ts);
    }

    #[test]
    fn timestamp_rejects_garbage() {
        assert!(serde_json::from_str::<Timestamp>("\"yesterday\"").is_err());
        assert!("nope".parse::<Timestamp>().is_err());
    }

    #[test]
    fn date_serde_ymd() {
        let d: Date = "2026-10-20".parse().unwrap();
        assert_eq!(serde_json::to_string(&d).unwrap(), "\"2026-10-20\"");
        assert_eq!(serde_json::from_str::<Date>("\"2026-10-20\"").unwrap(), d);
        assert!(serde_json::from_str::<Date>("\"2026-13-20\"").is_err());
        assert_eq!(d.to_string(), "2026-10-20");
    }

    #[test]
    fn date_accepts_only_yyyy_mm_dd() {
        assert!("2026-10-20".parse::<Date>().is_ok());
        for bad in [
            "2026-10-20T13:06:11",
            "20261020",
            "2026-10-20[Europe/Berlin]",
            "2026-1-20",
            "+2026-10-20",
            " 2026-10-20",
            "2026-10-20 ",
        ] {
            assert!(bad.parse::<Date>().is_err(), "{bad:?} accepted");
            let json = format!("\"{bad}\"");
            assert!(
                serde_json::from_str::<Date>(&json).is_err(),
                "{bad:?} accepted by serde"
            );
        }
    }

    #[test]
    fn parsed_timestamps_are_truncated_to_microseconds() {
        let ts: Timestamp = "2026-10-20T13:06:11.123456789Z".parse().unwrap();
        assert_eq!(ts.to_string(), "2026-10-20T13:06:11.123456Z");
        let de: Timestamp = serde_json::from_str("\"2026-10-20T13:06:11.123456789Z\"").unwrap();
        assert_eq!(de, ts);
        assert_eq!(ts.as_nanosecond() % 1000, 0);
    }

    #[test]
    fn time_parse_failures_are_typed_and_map_to_malformed_request() {
        use crate::error::{ErrorCode, HasErrorCode};
        let ts_err: TimeParseError = "nope".parse::<Timestamp>().unwrap_err();
        assert_eq!(ts_err.error_code(), ErrorCode::MalformedRequest);
        assert!(ts_err.to_string().starts_with("invalid time value"));
        let date_err: TimeParseError = "2026-13-40".parse::<Date>().unwrap_err();
        assert_eq!(date_err.error_code(), ErrorCode::MalformedRequest);
        let range_err: TimeParseError = Timestamp::from_microsecond(i64::MAX).unwrap_err();
        assert_eq!(range_err.error_code(), ErrorCode::MalformedRequest);
        assert!(Timestamp::from_microsecond(0).is_ok());
    }

    #[test]
    fn ordering() {
        let a: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
        let b: Timestamp = "2026-01-01T00:00:00.000001Z".parse().unwrap();
        assert!(a < b);
        let d1: Date = "2026-01-01".parse().unwrap();
        let d2: Date = "2026-01-02".parse().unwrap();
        assert!(d1 < d2);
    }

    #[test]
    fn every_constructor_truncates_to_whole_microseconds() {
        let fine = jiff::Timestamp::from_nanosecond(1_760_965_571_123_456_789).unwrap();
        assert_eq!(Timestamp::from_jiff(fine).as_nanosecond() % 1000, 0);
        assert_eq!(Timestamp::from(fine).as_nanosecond() % 1000, 0);
        assert_eq!(
            Timestamp::from_jiff(fine).as_microsecond(),
            fine.as_microsecond()
        );
        let clock = ManualClock::new("2026-10-20T13:06:11Z".parse().unwrap());
        clock.advance(jiff::SignedDuration::from_nanos(1));
        assert_eq!(clock.now().as_nanosecond() % 1000, 0);
        clock.advance(jiff::SignedDuration::from_nanos(1_999));
        assert_eq!(clock.now().as_nanosecond() % 1000, 0);
        assert_eq!(clock.now().to_string(), "2026-10-20T13:06:11.000001Z");
    }

    #[test]
    fn a_nanosecond_value_serialises_and_deserialises_to_an_equal_value() {
        let fine: jiff::Timestamp = "2026-10-20T13:06:11.123456789Z".parse().unwrap();
        let ts = Timestamp::from_jiff(fine);
        let json = serde_json::to_string(&ts).unwrap();
        assert_eq!(json, "\"2026-10-20T13:06:11.123456Z\"");
        assert_eq!(serde_json::from_str::<Timestamp>(&json).unwrap(), ts);
    }

    proptest::proptest! {
        #[test]
        fn from_jiff_round_trips_through_display_and_serde(
            ns in jiff::Timestamp::MIN.as_nanosecond()..=jiff::Timestamp::MAX.as_nanosecond(),
        ) {
            let t = Timestamp::from_jiff(jiff::Timestamp::from_nanosecond(ns).unwrap());
            proptest::prop_assert_eq!(t.as_nanosecond() % 1000, 0);
            proptest::prop_assert_eq!(t.to_string().parse::<Timestamp>().unwrap(), t);
            let json = serde_json::to_string(&t).unwrap();
            proptest::prop_assert_eq!(serde_json::from_str::<Timestamp>(&json).unwrap(), t);
        }
    }

    #[test]
    fn date_range_is_year_0000_to_9999() {
        use jiff::civil::date;
        assert!(Date::from_jiff(date(-1, 12, 31)).is_err());
        assert!(Date::from_jiff(jiff::civil::Date::MIN).is_err());
        let err = Date::from_jiff(date(-1, 1, 1)).unwrap_err();
        assert!(err.to_string().contains("0000 to 9999"), "{err}");
        assert_eq!(Date::from_jiff(date(0, 1, 1)).unwrap(), Date::MIN);
        assert_eq!(Date::from_jiff(date(9999, 12, 31)).unwrap(), Date::MAX);
        assert_eq!(Date::try_from(jiff::civil::Date::MAX).unwrap(), Date::MAX);
        assert_eq!(Date::MIN.to_string(), "0000-01-01");
        assert_eq!(Date::MAX.to_string(), "9999-12-31");
        assert_eq!("0000-01-01".parse::<Date>().unwrap(), Date::MIN);
        assert!(Date::try_from(date(-1, 1, 1)).is_err());
    }

    proptest::proptest! {
        #[test]
        fn every_constructible_date_round_trips(
            days in -5_000_000i32..=4_000_000,
        ) {
            let j = jiff::civil::date(1970, 1, 1).checked_add(jiff::Span::new().days(days));
            proptest::prop_assume!(j.is_ok());
            let j = j.unwrap();
            if let Ok(d) = Date::from_jiff(j) {
                proptest::prop_assert_eq!(d.to_string().parse::<Date>().unwrap(), d);
                let json = serde_json::to_string(&d).unwrap();
                proptest::prop_assert_eq!(serde_json::from_str::<Date>(&json).unwrap(), d);
            } else {
                proptest::prop_assert!(j.year() < 0);
            }
        }
    }
}
