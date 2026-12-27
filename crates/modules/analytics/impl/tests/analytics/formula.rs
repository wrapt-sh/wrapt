//! The formula parser of ad hoc trends (plan DT4 A7, D12): `+ - * /`, parentheses, unary minus,
//! numbers and series ids; evaluated in Rust, never in SQL. Pure.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_analytics::compile::formula::Formula;

fn eval(text: &str, a: Option<f64>, b: Option<f64>) -> Option<f64> {
    let f = Formula::parse(text, &["A", "B"]).unwrap();
    f.eval(|id| match id {
        "A" => a,
        "B" => b,
        _ => None,
    })
}

fn num(text: &str) -> Option<f64> {
    eval(text, Some(0.0), Some(0.0))
}

#[test]
fn multiplication_binds_tighter_than_addition() {
    assert_eq!(num("1 + 2 * 3"), Some(7.0));
    assert_eq!(num("2 * 3 + 1"), Some(7.0));
    assert_eq!(num("10 - 4 - 3"), Some(3.0));
    assert_eq!(num("8 / 4 / 2"), Some(1.0));
    assert_eq!(num("2 + 6 / 3 * 2"), Some(6.0));
}

#[test]
fn parentheses_and_unary_minus() {
    assert_eq!(num("(1 + 2) * 3"), Some(9.0));
    assert_eq!(num("-(1 + 2)"), Some(-3.0));
    assert_eq!(num("-2 * -3"), Some(6.0));
    assert_eq!(num("2 - -3"), Some(5.0));
    assert_eq!(num("--4"), Some(4.0));
    assert_eq!(num("1.5 * 2"), Some(3.0));
    assert_eq!(num("((((7))))"), Some(7.0));
}

#[test]
fn series_ids_read_the_values_and_null_propagates() {
    assert_eq!(eval("A / B * 100", Some(1.0), Some(4.0)), Some(25.0));
    assert_eq!(eval("(A + B) / 2", Some(3.0), Some(5.0)), Some(4.0));
    assert_eq!(eval("A + B", None, Some(5.0)), None);
    assert_eq!(eval("A * 0 + 1", None, Some(5.0)), None);
    assert_eq!(eval("B", None, Some(5.0)), Some(5.0));
}

#[test]
fn division_by_zero_is_null_wherever_it_happens() {
    assert_eq!(eval("A / B", Some(1.0), Some(0.0)), None);
    assert_eq!(num("1 / 0"), None);
    assert_eq!(num("1 + 1 / (2 - 2)"), None);
    assert_eq!(num("0 / 0"), None);
    assert_eq!(num("1 / (1 / 0)"), None);
}

#[test]
fn the_ids_a_formula_uses_are_listed() {
    let f = Formula::parse("(B + A) / B - 3", &["A", "B", "C"]).unwrap();
    assert_eq!(f.ids(), ["A", "B"]);
}

#[test]
fn syntax_errors_and_unknown_series_are_422_at_formula() {
    for (text, code) in [
        ("", "invalid_formula"),
        ("1 +", "invalid_formula"),
        ("(1 + 2", "invalid_formula"),
        ("1 + 2)", "invalid_formula"),
        ("1 2", "invalid_formula"),
        ("* 3", "invalid_formula"),
        ("1 ** 2", "invalid_formula"),
        ("A $ B", "invalid_formula"),
        ("1e3", "invalid_formula"),
        ("1..2", "invalid_formula"),
        ("sum(A)", "invalid_formula"),
        ("a + B", "invalid_formula"),
        ("A; DROP TABLE x", "invalid_formula"),
        ("C + 1", "unknown_series"),
        ("AB", "invalid_formula"),
    ] {
        let err = Formula::parse(text, &["A", "B"]).unwrap_err();
        assert_eq!(err.pointer, "/formula", "{text}");
        assert_eq!(err.code, code, "{text}");
    }
}

#[test]
fn a_formula_is_bounded() {
    let long = format!("{}1{}", "(".repeat(200), ")".repeat(200));
    assert!(Formula::parse(&long, &["A"]).is_err());
    let huge = "1+".repeat(400) + "1";
    assert!(Formula::parse(&huge, &["A"]).is_err());
}
