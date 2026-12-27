//! The viewer history ranges and bucket arithmetic.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{BUCKET_SECONDS, MAX_HISTORY_POINTS, ViewerRange};

#[test]
fn ranges_parse_and_round_trip() {
    for (text, range) in [
        ("day", ViewerRange::Day),
        ("week", ViewerRange::Week),
        ("month", ViewerRange::Month),
    ] {
        assert_eq!(ViewerRange::parse(text), Some(range));
        assert_eq!(range.as_str(), text);
    }
    assert_eq!(ViewerRange::parse("year"), None);
    assert_eq!(ViewerRange::parse(""), None);
}

#[test]
fn every_range_fits_ninety_six_points() {
    for range in [ViewerRange::Day, ViewerRange::Week, ViewerRange::Month] {
        let buckets = range.seconds() / BUCKET_SECONDS;
        let step = range.step_seconds();
        assert_eq!(step % BUCKET_SECONDS, 0, "{range:?} steps whole buckets");
        let points = range.seconds() / step;
        assert!(
            points <= i64::from(MAX_HISTORY_POINTS),
            "{range:?} gives {points}"
        );
        assert!(buckets >= points);
    }
    assert_eq!(ViewerRange::Day.step_seconds(), BUCKET_SECONDS * 3);
    assert_eq!(MAX_HISTORY_POINTS, 96);
}
