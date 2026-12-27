//! Table-driven tests of the pure evaluator (ADR-0111, CP1 T1).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::{
    EvalError, Evaluation, PriceSnapshot, SnapshotTier, SnapshotTransform, evaluate, ladder,
    parse_decimal, weighted,
};

fn per_unit(amount: &str, interval: &str, count: i64) -> PriceSnapshot {
    PriceSnapshot {
        currency: "usd".into(),
        billing_scheme: "per_unit".into(),
        tiers_mode: None,
        unit_amount_decimal: Some(amount.into()),
        tiers: vec![],
        transform_quantity: None,
        interval: Some(interval.into()),
        interval_count: Some(count),
        price_type: "recurring".into(),
    }
}

fn tier(up_to: Option<i64>, unit: Option<&str>, flat: Option<&str>) -> SnapshotTier {
    SnapshotTier {
        up_to,
        unit_amount_decimal: unit.map(Into::into),
        flat_amount_decimal: flat.map(Into::into),
    }
}

fn tiered(mode: &str, tiers: Vec<SnapshotTier>) -> PriceSnapshot {
    PriceSnapshot {
        billing_scheme: "tiered".into(),
        tiers_mode: Some(mode.into()),
        unit_amount_decimal: None,
        tiers,
        ..per_unit("0", "month", 1)
    }
}

fn mrr(p: &PriceSnapshot, q: i64) -> i64 {
    evaluate(p, q, "usd").unwrap().mrr_cents.unwrap()
}

fn billed(p: &PriceSnapshot, q: i64) -> i64 {
    evaluate(p, q, "usd").unwrap().billed_cents
}

#[test]
fn per_unit_multiplies() {
    let p = per_unit("6000", "month", 1);
    assert_eq!(billed(&p, 85), 510_000);
    assert_eq!(mrr(&p, 85), 510_000);
    assert_eq!(mrr(&p, 0), 0);
}

#[test]
fn volume_bracket_edges() {
    let p = tiered(
        "volume",
        vec![
            tier(Some(99), Some("1000"), None),
            tier(Some(249), Some("800"), Some("500")),
            tier(None, Some("600"), Some("900")),
        ],
    );
    assert_eq!(billed(&p, 99), 99 * 1000);
    assert_eq!(billed(&p, 100), 100 * 800 + 500);
    assert_eq!(billed(&p, 249), 249 * 800 + 500);
    assert_eq!(billed(&p, 250), 250 * 600 + 900);
    assert_eq!(billed(&p, 1), 1000);
}

#[test]
fn graduated_two_and_three_tiers() {
    let two = tiered(
        "graduated",
        vec![
            tier(Some(10), Some("1000"), None),
            tier(None, Some("500"), None),
        ],
    );
    assert_eq!(billed(&two, 10), 10_000);
    assert_eq!(billed(&two, 15), 10_000 + 5 * 500);
    let three = tiered(
        "graduated",
        vec![
            tier(Some(10), Some("1000"), Some("200")),
            tier(Some(20), Some("500"), Some("300")),
            tier(None, Some("100"), Some("400")),
        ],
    );
    assert_eq!(billed(&three, 10), 10_000 + 200);
    assert_eq!(billed(&three, 11), 10_000 + 200 + 500 + 300);
    assert_eq!(billed(&three, 25), 10_000 + 200 + 5_000 + 300 + 500 + 400);
}

#[test]
fn zero_quantity_charges_first_tier_flat() {
    for mode in ["volume", "graduated"] {
        let with = tiered(
            mode,
            vec![
                tier(Some(10), Some("1000"), Some("700")),
                tier(None, Some("500"), None),
            ],
        );
        assert_eq!(billed(&with, 0), 700, "{mode}");
        let without = tiered(
            mode,
            vec![
                tier(Some(10), Some("1000"), None),
                tier(None, Some("500"), None),
            ],
        );
        assert_eq!(billed(&without, 0), 0, "{mode}");
    }
    assert_eq!(billed(&per_unit("6000", "month", 1), 0), 0);
}

#[test]
fn interval_normalisation() {
    assert_eq!(mrr(&per_unit("1000", "month", 1), 1), 1000);
    assert_eq!(mrr(&per_unit("30000", "month", 3), 1), 10_000);
    assert_eq!(mrr(&per_unit("120000", "year", 1), 1), 10_000);
    assert_eq!(mrr(&per_unit("120000", "year", 2), 1), 5_000);
    // $120 a week is $520 a month.
    assert_eq!(mrr(&per_unit("12000", "week", 1), 1), 52_000);
    // $10 a day is $304.17 a month.
    assert_eq!(mrr(&per_unit("1000", "day", 1), 1), 30_417);
    assert_eq!(mrr(&per_unit("1000", "day", 2), 1), 15_208);
    // billed total rounded first, then the MRR rounded half up
    assert_eq!(mrr(&per_unit("100", "month", 3), 1), 33);
    assert_eq!(mrr(&per_unit("150", "month", 3), 1), 50);
    assert_eq!(mrr(&per_unit("5", "month", 2), 1), 3);
}

#[test]
fn transform_quantity_up_and_down() {
    let mut p = per_unit("1000", "month", 1);
    p.transform_quantity = Some(SnapshotTransform {
        divide_by: 10,
        round: "up".into(),
    });
    assert_eq!(billed(&p, 25), 3000);
    assert_eq!(billed(&p, 30), 3000);
    assert_eq!(billed(&p, 0), 0);
    p.transform_quantity = Some(SnapshotTransform {
        divide_by: 10,
        round: "down".into(),
    });
    assert_eq!(billed(&p, 25), 2000);
    assert_eq!(billed(&p, 9), 0);
}

#[test]
fn one_time_has_no_mrr() {
    let mut p = per_unit("250000", "month", 1);
    p.price_type = "one_time".into();
    p.interval = None;
    p.interval_count = None;
    let e = evaluate(&p, 1, "usd").unwrap();
    assert_eq!(
        e,
        Evaluation {
            billed_cents: 250_000,
            mrr_cents: None,
            one_time_cents: Some(250_000)
        }
    );
}

#[test]
fn fractional_cents_round_half_up() {
    // 0.5 cent a unit: 3 units = 1.5 cents -> 2.
    assert_eq!(billed(&per_unit("0.5", "month", 1), 3), 2);
    assert_eq!(billed(&per_unit("0.5", "month", 1), 1), 1);
    assert_eq!(billed(&per_unit("0.49", "month", 1), 1), 0);
    assert_eq!(
        billed(&per_unit("12.345678901234", "month", 1), 1000),
        12_346
    );
}

#[test]
fn refusals() {
    let p = per_unit("6000", "month", 1);
    assert!(matches!(
        evaluate(&p, 1, "eur"),
        Err(EvalError::NoPriceInCurrency)
    ));
    assert!(matches!(
        evaluate(&p, -1, "usd"),
        Err(EvalError::Invalid(_))
    ));
    let big = per_unit("999999999999999", "month", 1);
    assert!(matches!(
        evaluate(&big, i64::MAX, "usd"),
        Err(EvalError::Overflow)
    ));
    let huge = per_unit("99999999999999999999999999", "month", 1);
    assert!(matches!(
        evaluate(&huge, 2, "usd"),
        Err(EvalError::Overflow)
    ));
    let mut bad = per_unit("100", "month", 0);
    assert!(evaluate(&bad, 1, "usd").is_err());
    bad = per_unit("100", "fortnight", 1);
    assert!(evaluate(&bad, 1, "usd").is_err());
    assert!(evaluate(&per_unit("abc", "month", 1), 1, "usd").is_err());
    // a finite last tier cannot price a larger quantity
    let capped = tiered("volume", vec![tier(Some(10), Some("100"), None)]);
    assert!(evaluate(&capped, 11, "usd").is_err());
    assert!(evaluate(&tiered("volume", vec![]), 1, "usd").is_err());
}

#[test]
fn decimal_parsing() {
    assert!(parse_decimal("6000").is_ok());
    assert!(parse_decimal("0.000000000001").is_ok());
    assert!(parse_decimal("1.0000000000000").is_ok());
    assert!(parse_decimal("0.0000000000001").is_err());
    assert!(parse_decimal("-1").is_err());
    assert!(parse_decimal("").is_err());
    assert!(parse_decimal("1.2.3").is_err());
}

#[test]
fn weighted_half_up_open_only() {
    assert_eq!(weighted(1001, 35, true), Some(350)); // 350.35
    assert_eq!(weighted(1000, 55, true), Some(550));
    assert_eq!(weighted(10, 25, true), Some(3)); // 2.5 -> 3
    assert_eq!(weighted(10, 24, true), Some(2));
    assert_eq!(weighted(1000, 80, false), None);
}

#[test]
fn ladder_shapes() {
    assert_eq!(ladder(0), Vec::<i32>::new());
    assert_eq!(ladder(1), vec![50]);
    assert_eq!(ladder(2), vec![10, 80]);
    assert_eq!(ladder(4), vec![10, 35, 55, 80]);
    assert_eq!(ladder(6), vec![10, 25, 40, 50, 65, 80]);
}
