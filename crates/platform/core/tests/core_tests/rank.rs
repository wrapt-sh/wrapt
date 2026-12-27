#![allow(clippy::unwrap_used, clippy::expect_used)]

use proptest::prelude::*;
use serde::Deserialize;
use wrapt_core::rank::{after, before, between, is_valid, n_between};

#[derive(Deserialize)]
struct Vectors {
    between: Vec<(Option<String>, Option<String>, String)>,
    n_between: Vec<NBetweenVector>,
    errors: Vec<ErrorVector>,
}

#[derive(Deserialize)]
struct NBetweenVector(Option<String>, Option<String>, usize, Vec<String>);

#[derive(Deserialize)]
struct ErrorVector {
    r#fn: String,
    a: Option<String>,
    b: Option<String>,
    n: Option<usize>,
}

#[test]
fn npm_4_vectors_match_exactly() {
    let vectors: Vectors =
        serde_json::from_str(include_str!("../fixtures/rank_vectors.json")).unwrap();
    for (a, b, expected) in vectors.between {
        assert_eq!(between(a.as_deref(), b.as_deref()).unwrap(), expected);
        assert!(is_valid(&expected));
    }
    for NBetweenVector(a, b, n, expected) in vectors.n_between {
        assert_eq!(n_between(a.as_deref(), b.as_deref(), n).unwrap(), expected);
    }
    for row in vectors.errors {
        match row.r#fn.as_str() {
            "between" => assert!(between(row.a.as_deref(), row.b.as_deref()).is_err()),
            "n_between" => {
                assert!(n_between(row.a.as_deref(), row.b.as_deref(), row.n.unwrap()).is_err());
            }
            other => panic!("unrecognized vector function: {other}"),
        }
    }
}

fn valid_key() -> impl Strategy<Value = String> {
    (
        0u8..52,
        "[0-9A-Za-z]{26}",
        "([0-9A-Za-z]{0,40}[1-9A-Za-z])?",
    )
        .prop_map(|(head, digits, fraction)| {
            let (head, len) = if head < 26 {
                (b'A' + head, usize::from(26 - head))
            } else {
                (b'a' + head - 26, usize::from(head - 25))
            };
            format!("{}{}{fraction}", char::from(head), &digits[..len])
        })
        .prop_filter("the smallest integer is reserved", |key| {
            key != "A00000000000000000000000000"
        })
}

proptest! {
    #[test]
    fn between_is_valid_and_strictly_inside(a in valid_key(), b in valid_key()) {
        prop_assume!(a != b);
        let (a, b) = if a < b { (a, b) } else { (b, a) };
        let middle = between(Some(&a), Some(&b)).unwrap();
        prop_assert!(a < middle && middle < b);
        prop_assert!(is_valid(&middle));
        prop_assert_eq!(between(Some(&b), Some(&a)).unwrap(), middle);
    }

    #[test]
    fn before_and_after_straddle_key(key in valid_key()) {
        let left = before(&key).unwrap();
        let right = after(&key).unwrap();
        prop_assert!(left < key && key < right);
        prop_assert!(is_valid(&left) && is_valid(&right));
    }

    #[test]
    fn two_hundred_insertions_at_one_spot_stay_ordered(a in valid_key(), b in valid_key()) {
        prop_assume!(a != b);
        let (a, b) = if a < b { (a, b) } else { (b, a) };
        let mut upper = b;
        for _ in 0..200 {
            let middle = between(Some(&a), Some(&upper)).unwrap();
            prop_assert!(a < middle && middle < upper);
            prop_assert!(is_valid(&middle));
            upper = middle;
        }
    }

    #[test]
    fn n_keys_are_valid_ordered_and_bounded(
        a in proptest::option::of(valid_key()),
        b in proptest::option::of(valid_key()),
        n in 0usize..80,
    ) {
        prop_assume!(a.is_none() || b.is_none() || a != b);
        let (a, b) = match (a, b) {
            (Some(a), Some(b)) if a > b => (Some(b), Some(a)),
            bounds => bounds,
        };
        let keys = n_between(a.as_deref(), b.as_deref(), n).unwrap();
        prop_assert_eq!(keys.len(), n);
        prop_assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
        for key in keys {
            prop_assert!(is_valid(&key));
            prop_assert!(a.as_ref().is_none_or(|a| a < &key));
            prop_assert!(b.as_ref().is_none_or(|b| &key < b));
        }
    }

    #[test]
    fn arbitrary_client_keys_never_panic(a in ".{0,120}", b in ".{0,120}") {
        let _ = is_valid(&a);
        let _ = before(&a);
        let _ = after(&a);
        let _ = between(Some(&a), Some(&b));
        let _ = n_between(Some(&a), Some(&b), 5);
    }
}

#[test]
fn rejects_malformed_keys_and_equal_bounds() {
    for key in [
        "",
        "a",
        "b1",
        "a00",
        "a!",
        "a0/",
        "aé",
        "a0\0",
        "0x",
        "A00000000000000000000000000",
    ] {
        assert!(!is_valid(key), "accepted {key:?}");
        assert!(before(key).is_err());
        assert!(after(key).is_err());
        assert!(between(Some("a0"), Some(key)).is_err());
        assert!(n_between(Some(key), None, 2).is_err());
    }
    assert!(between(Some("a0"), Some("a0")).is_err());
    assert!(n_between(Some("a0"), Some("a0"), 2).is_err());
    // Like npm, a zero-length request does not inspect its bounds.
    assert!(n_between(Some("invalid"), None, 0).unwrap().is_empty());
}

#[test]
fn integer_extremes_and_long_fractions_do_not_exhaust_the_stack() {
    let minimum = "A00000000000000000000000000V";
    let maximum = "zzzzzzzzzzzzzzzzzzzzzzzzzzz";
    assert_eq!(before(minimum).unwrap(), "A00000000000000000000000000G");
    assert_eq!(after(maximum).unwrap(), format!("{maximum}V"));
    let low = format!("a0{}1", "0".repeat(100_000));
    let high = format!("a0{}2", "0".repeat(100_000));
    let key = between(Some(&low), Some(&high)).unwrap();
    assert!(low < key && key < high);
}
