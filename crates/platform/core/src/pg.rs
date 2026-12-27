//! Postgres (sqlx) support for the core types, behind the non-default `sqlx` feature (ADR-0003).
//!
//! | Rust type | Postgres type | Binary wire form |
//! |---|---|---|
//! | [`Timestamp`] | `TIMESTAMPTZ` | `i64` microseconds since 2000-01-01T00:00:00Z |
//! | [`Date`] | `DATE` | `i32` days since 2000-01-01 |
//! | [`Version`] | `INT8` | `i64`, decoding rejects values below 1 |
//! | `id!` types | `UUID` | the 16 bytes of the UUID |
//!
//! Postgres `infinity` and `-infinity` have no counterpart in the core types, so decoding them is
//! an error, as is any value outside the range `jiff` supports. The conversions are plain functions
//! so they are tested without a database; the `Type`, `Encode` and `Decode` impls only delegate to
//! them.

use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgArgumentBuffer, PgHasArrayType, PgTypeInfo, PgValueFormat, PgValueRef};
use sqlx::{Decode, Encode, Postgres, Type};

use crate::time::{Date, Timestamp};
use crate::version::{Version, VersionError};

// Built-in Postgres type OIDs (stable across servers): timestamptz 1184 / _timestamptz 1185,
// date 1082 / _date 1182. sqlx keeps its own constants for these private.

/// Microseconds from the Unix epoch to the Postgres epoch (2000-01-01T00:00:00Z).
const PG_EPOCH_UNIX_MICROS: i64 = 946_684_800_000_000;

/// A Postgres time value the core types cannot hold.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PgTimeError {
    /// Postgres `infinity` or `-infinity`.
    #[error("infinite date or timestamp values are not supported")]
    Infinite,
    /// A finite value outside the supported range.
    #[error("date or timestamp out of the supported range")]
    OutOfRange,
    /// Text that is not in the form Postgres prints.
    #[error("unrecognised date or timestamp text: {0}")]
    Text(String),
}

/// The `TIMESTAMPTZ` binary form of a timestamp: microseconds since 2000-01-01T00:00:00Z.
///
/// Finer precision is rounded down (a `Timestamp` never has any). The full `jiff` range fits in an
/// `i64`, so this cannot overflow.
#[must_use]
pub fn timestamp_to_pg_micros(ts: Timestamp) -> i64 {
    ts.as_microsecond() - PG_EPOCH_UNIX_MICROS
}

/// Reads the `TIMESTAMPTZ` binary form.
///
/// # Errors
/// [`PgTimeError::Infinite`] for `infinity` and `-infinity`, [`PgTimeError::OutOfRange`] for a
/// value `jiff` cannot represent.
pub fn timestamp_from_pg_micros(us: i64) -> Result<Timestamp, PgTimeError> {
    if us == i64::MAX || us == i64::MIN {
        return Err(PgTimeError::Infinite);
    }
    let unix = us
        .checked_add(PG_EPOCH_UNIX_MICROS)
        .ok_or(PgTimeError::OutOfRange)?;
    Timestamp::from_microsecond(unix).map_err(|_| PgTimeError::OutOfRange)
}

/// Reads the text form Postgres prints for `timestamptz`, such as `2026-10-20 13:06:11.402+00`.
///
/// # Errors
/// Fails for `infinity`, `-infinity`, `BC` dates and anything else that is not an ISO timestamp
/// with a UTC offset.
pub fn timestamp_from_pg_text(s: &str) -> Result<Timestamp, PgTimeError> {
    match s {
        "infinity" | "-infinity" => return Err(PgTimeError::Infinite),
        _ => {}
    }
    s.parse::<Timestamp>()
        .map_err(|_| PgTimeError::Text(s.to_owned()))
}

/// The `DATE` binary form of a date: days since 2000-01-01.
#[must_use]
pub fn date_to_pg_days(d: Date) -> i32 {
    let epoch = jiff::civil::date(2000, 1, 1);
    // jiff dates span about 20 000 years, so the day count fits in an `i32`.
    epoch.until(d.as_jiff()).map_or(0, |span| span.get_days())
}

/// Reads the `DATE` binary form.
///
/// # Errors
/// [`PgTimeError::Infinite`] for `infinity` and `-infinity`, [`PgTimeError::OutOfRange`] for a
/// day outside the supported range.
pub fn date_from_pg_days(days: i32) -> Result<Date, PgTimeError> {
    if days == i32::MAX || days == i32::MIN {
        return Err(PgTimeError::Infinite);
    }
    let epoch = jiff::civil::date(2000, 1, 1);
    let span = jiff::Span::new()
        .try_days(days)
        .map_err(|_| PgTimeError::OutOfRange)?;
    let day = epoch
        .checked_add(span)
        .map_err(|_| PgTimeError::OutOfRange)?;
    Date::from_jiff(day).map_err(|_| PgTimeError::OutOfRange)
}

/// Reads the text form Postgres prints for `date` (`YYYY-MM-DD`).
///
/// # Errors
/// Fails for `infinity`, `-infinity`, `BC` dates and anything else that is not `YYYY-MM-DD`.
pub fn date_from_pg_text(s: &str) -> Result<Date, PgTimeError> {
    match s {
        "infinity" | "-infinity" => return Err(PgTimeError::Infinite),
        _ => {}
    }
    s.parse::<Date>()
        .map_err(|_| PgTimeError::Text(s.to_owned()))
}

/// Checks a decoded `INT8` is a valid version.
///
/// # Errors
/// Fails for values below 1.
pub fn version_from_i64(n: i64) -> Result<Version, VersionError> {
    Version::try_from(n)
}

impl Type<Postgres> for Timestamp {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(Oid(1184))
    }
}

impl PgHasArrayType for Timestamp {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(Oid(1185))
    }
}

impl Encode<'_, Postgres> for Timestamp {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        buf.extend_from_slice(&timestamp_to_pg_micros(*self).to_be_bytes());
        Ok(IsNull::No)
    }
}

impl Decode<'_, Postgres> for Timestamp {
    fn decode(value: PgValueRef<'_>) -> Result<Self, BoxDynError> {
        match value.format() {
            PgValueFormat::Binary => {
                let bytes: [u8; 8] = value.as_bytes()?.try_into()?;
                Ok(timestamp_from_pg_micros(i64::from_be_bytes(bytes))?)
            }
            PgValueFormat::Text => Ok(timestamp_from_pg_text(value.as_str()?)?),
        }
    }
}

impl Type<Postgres> for Date {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(Oid(1082))
    }
}

impl PgHasArrayType for Date {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(Oid(1182))
    }
}

impl Encode<'_, Postgres> for Date {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        buf.extend_from_slice(&date_to_pg_days(*self).to_be_bytes());
        Ok(IsNull::No)
    }
}

impl Decode<'_, Postgres> for Date {
    fn decode(value: PgValueRef<'_>) -> Result<Self, BoxDynError> {
        match value.format() {
            PgValueFormat::Binary => {
                let bytes: [u8; 4] = value.as_bytes()?.try_into()?;
                Ok(date_from_pg_days(i32::from_be_bytes(bytes))?)
            }
            PgValueFormat::Text => Ok(date_from_pg_text(value.as_str()?)?),
        }
    }
}

impl Type<Postgres> for Version {
    fn type_info() -> PgTypeInfo {
        <i64 as Type<Postgres>>::type_info()
    }
}

impl PgHasArrayType for Version {
    fn array_type_info() -> PgTypeInfo {
        <i64 as PgHasArrayType>::array_type_info()
    }
}

impl Encode<'_, Postgres> for Version {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        buf.extend_from_slice(&self.get().to_be_bytes());
        Ok(IsNull::No)
    }
}

impl Decode<'_, Postgres> for Version {
    fn decode(value: PgValueRef<'_>) -> Result<Self, BoxDynError> {
        let n = <i64 as Decode<Postgres>>::decode(value)?;
        Ok(version_from_i64(n)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn date(s: &str) -> Date {
        s.parse().unwrap()
    }

    #[test]
    fn pg_epoch_is_zero_microseconds() {
        assert_eq!(timestamp_to_pg_micros(ts("2000-01-01T00:00:00Z")), 0);
        assert_eq!(
            timestamp_from_pg_micros(0).unwrap(),
            ts("2000-01-01T00:00:00Z")
        );
    }

    #[test]
    fn unix_epoch_is_before_the_pg_epoch() {
        let us = -946_684_800_000_000;
        assert_eq!(timestamp_to_pg_micros(ts("1970-01-01T00:00:00Z")), us);
        assert_eq!(
            timestamp_from_pg_micros(us).unwrap(),
            ts("1970-01-01T00:00:00Z")
        );
    }

    #[test]
    fn microseconds_round_trip() {
        let t = ts("2026-10-20T13:06:11.402123Z");
        let us = timestamp_to_pg_micros(t);
        assert_eq!(us % 1_000_000, 402_123);
        assert_eq!(timestamp_from_pg_micros(us).unwrap(), t);
    }

    #[test]
    fn infinities_and_out_of_range_are_errors() {
        assert!(matches!(
            timestamp_from_pg_micros(i64::MAX),
            Err(PgTimeError::Infinite)
        ));
        assert!(matches!(
            timestamp_from_pg_micros(i64::MIN),
            Err(PgTimeError::Infinite)
        ));
        assert!(matches!(
            timestamp_from_pg_micros(i64::MAX - 1),
            Err(PgTimeError::OutOfRange)
        ));
        assert!(matches!(
            timestamp_from_pg_micros(i64::MIN + 1),
            Err(PgTimeError::OutOfRange)
        ));
    }

    #[test]
    fn extreme_jiff_values_encode_without_overflow() {
        let max = Timestamp::from_jiff(jiff::Timestamp::MAX);
        let min = Timestamp::from_jiff(jiff::Timestamp::MIN);
        let _ = timestamp_to_pg_micros(max);
        let _ = timestamp_to_pg_micros(min);
    }

    #[test]
    fn extreme_jiff_values_round_trip_through_pg_micros() {
        for t in [
            Timestamp::from_jiff(jiff::Timestamp::MAX),
            Timestamp::from_jiff(jiff::Timestamp::MIN),
        ] {
            assert_eq!(
                timestamp_from_pg_micros(timestamp_to_pg_micros(t)).unwrap(),
                t
            );
        }
    }

    #[test]
    fn timestamp_text_as_postgres_prints_it() {
        assert_eq!(
            timestamp_from_pg_text("2026-10-20 13:06:11.402+00").unwrap(),
            ts("2026-10-20T13:06:11.402Z")
        );
        assert_eq!(
            timestamp_from_pg_text("2026-10-20 13:06:11+00").unwrap(),
            ts("2026-10-20T13:06:11Z")
        );
        assert_eq!(
            timestamp_from_pg_text("2026-10-20 15:06:11.5+02").unwrap(),
            ts("2026-10-20T13:06:11.5Z")
        );
        assert_eq!(
            timestamp_from_pg_text("2026-10-20 13:06:11.402123+00").unwrap(),
            ts("2026-10-20T13:06:11.402123Z")
        );
        assert_eq!(
            timestamp_from_pg_text("2026-10-20 18:36:11+05:30").unwrap(),
            ts("2026-10-20T13:06:11Z")
        );
    }

    #[test]
    fn timestamp_text_rejects_infinity_and_junk() {
        assert!(matches!(
            timestamp_from_pg_text("infinity"),
            Err(PgTimeError::Infinite)
        ));
        assert!(matches!(
            timestamp_from_pg_text("-infinity"),
            Err(PgTimeError::Infinite)
        ));
        assert!(timestamp_from_pg_text("0044-03-15 00:00:00+00 BC").is_err());
        assert!(timestamp_from_pg_text("yesterday").is_err());
    }

    #[test]
    fn pg_epoch_date_is_day_zero() {
        assert_eq!(date_to_pg_days(date("2000-01-01")), 0);
        assert_eq!(date_from_pg_days(0).unwrap(), date("2000-01-01"));
    }

    #[test]
    fn days_before_the_epoch_are_negative() {
        assert_eq!(date_to_pg_days(date("1999-12-31")), -1);
        assert_eq!(date_from_pg_days(-1).unwrap(), date("1999-12-31"));
        assert_eq!(date_to_pg_days(date("2026-10-20")), 9_789);
        assert_eq!(date_from_pg_days(9_789).unwrap(), date("2026-10-20"));
    }

    #[test]
    fn date_infinities_and_out_of_range_are_errors() {
        assert!(matches!(
            date_from_pg_days(i32::MAX),
            Err(PgTimeError::Infinite)
        ));
        assert!(matches!(
            date_from_pg_days(i32::MIN),
            Err(PgTimeError::Infinite)
        ));
        assert!(matches!(
            date_from_pg_days(i32::MAX - 1),
            Err(PgTimeError::OutOfRange)
        ));
    }

    #[test]
    fn dates_outside_year_0000_to_9999_are_out_of_range() {
        let first = date_to_pg_days(Date::MIN);
        let last = date_to_pg_days(Date::MAX);
        assert_eq!(date_from_pg_days(first).unwrap(), Date::MIN);
        assert_eq!(date_from_pg_days(last).unwrap(), Date::MAX);
        assert_eq!(date_from_pg_days(first - 1), Err(PgTimeError::OutOfRange));
        assert_eq!(date_from_pg_days(last + 1), Err(PgTimeError::OutOfRange));
    }

    #[test]
    fn date_text_as_postgres_prints_it() {
        assert_eq!(date_from_pg_text("2026-10-20").unwrap(), date("2026-10-20"));
        assert!(matches!(
            date_from_pg_text("infinity"),
            Err(PgTimeError::Infinite)
        ));
        assert!(matches!(
            date_from_pg_text("-infinity"),
            Err(PgTimeError::Infinite)
        ));
        assert!(date_from_pg_text("20/10/2026").is_err());
    }

    #[test]
    fn version_decode_rejects_below_one() {
        assert!(version_from_i64(0).is_err());
        assert!(version_from_i64(-5).is_err());
        assert_eq!(version_from_i64(9).unwrap().get(), 9);
    }
}
