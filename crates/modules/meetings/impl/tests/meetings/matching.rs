//! Reprocessing matching (plan D13): time first, then token Jaccard on the same owner side.

use wrapt_meetings::matching::{
    Basis, Item, OwnerSide, Span, jaccard, match_items, span_overlap_ratio,
};

fn span(a: i64, b: i64) -> Span {
    Span {
        start_ms: a,
        end_ms: b,
    }
}

fn item(spans: Vec<Span>, text: &str, side: OwnerSide) -> Item {
    Item {
        spans,
        text: text.into(),
        side,
    }
}

fn m(existing: usize, candidate: usize, basis: Basis) -> (usize, usize, Basis) {
    (existing, candidate, basis)
}

fn pairs(x: Vec<wrapt_meetings::matching::Match>) -> Vec<(usize, usize, Basis)> {
    x.into_iter()
        .map(|m| (m.existing, m.candidate, m.basis))
        .collect()
}

use OwnerSide::{External, Internal};

#[test]
fn overlap_is_measured_against_the_shorter_span() {
    // 60 s span and a 30 s span fully inside it: 100% of the shorter.
    assert!((span_overlap_ratio(span(0, 60_000), span(10_000, 40_000)) - 1.0).abs() < 1e-9);
    // 20 s spans overlapping by 10 s: 50%.
    assert!((span_overlap_ratio(span(0, 20_000), span(10_000, 30_000)) - 0.5).abs() < 1e-9);
    // Disjoint.
    assert!(span_overlap_ratio(span(0, 20_000), span(30_000, 50_000)).abs() < 1e-9);
}

#[test]
fn spans_under_ten_seconds_are_widened_by_ten_seconds_each_side() {
    // 3 s spans, 12 s apart: widened to 23 s each, overlapping by 11 s of 23 s (below 50%)...
    let near = span_overlap_ratio(span(100_000, 103_000), span(106_000, 109_000));
    assert!(near >= 0.5, "{near}");
    let far = span_overlap_ratio(span(100_000, 103_000), span(140_000, 143_000));
    assert!(far < 0.5, "{far}");
    // A re-timed 4 s item shifted by 8 s still matches.
    assert!(span_overlap_ratio(span(60_000, 64_000), span(68_000, 72_000)) >= 0.5);
}

#[test]
fn items_match_by_time_before_text() {
    let existing = vec![
        item(
            vec![span(100_000, 130_000)],
            "Send the pricing deck",
            Internal,
        ),
        item(vec![span(300_000, 330_000)], "Book the offsite", Internal),
    ];
    let candidates = vec![
        item(
            vec![span(305_000, 335_000)],
            "Reserve a venue for the team offsite",
            Internal,
        ),
        item(
            vec![span(98_000, 128_000)],
            "Share the deck on pricing",
            Internal,
        ),
    ];
    let r = pairs(match_items(&existing, &candidates));
    assert_eq!(r.len(), 2);
    assert!(r.contains(&m(0, 1, Basis::Time)));
    assert!(r.contains(&m(1, 0, Basis::Time)));
}

#[test]
fn time_matches_do_not_need_the_same_side_but_text_matches_do() {
    let e = vec![item(vec![span(0, 30_000)], "Call the customer", External)];
    let c = vec![item(vec![span(5_000, 35_000)], "Ring them back", Internal)];
    assert_eq!(pairs(match_items(&e, &c)), vec![m(0, 0, Basis::Time)]);

    // Far apart in time: only text can match, and the sides differ.
    let e = vec![item(
        vec![span(0, 30_000)],
        "send the revised pricing proposal today",
        External,
    )];
    let c = vec![item(
        vec![span(900_000, 930_000)],
        "send the revised pricing proposal today",
        Internal,
    )];
    assert!(match_items(&e, &c).is_empty(), "never across sides");
    let c = vec![item(
        vec![span(900_000, 930_000)],
        "send the revised pricing proposal today",
        External,
    )];
    assert_eq!(pairs(match_items(&e, &c)), vec![m(0, 0, Basis::Text)]);
}

#[test]
fn text_needs_a_jaccard_of_at_least_point_six() {
    assert!((jaccard("send the pricing deck", "Send the pricing deck!") - 1.0).abs() < 1e-9);
    // 3 shared of 5 distinct tokens = 0.6.
    assert!((jaccard("a b c d", "a b c e") - 0.6).abs() < 1e-9);
    assert!(jaccard("a b c d", "a b e f") < 0.6);
    assert!(jaccard("", "").abs() < 1e-9, "no tokens, no match");
    let e = vec![item(
        vec![span(0, 5_000)],
        "update the onboarding checklist for partners",
        Internal,
    )];
    let just_enough = vec![item(
        vec![span(500_000, 505_000)],
        "update the onboarding checklist for vendors",
        Internal,
    )];
    assert_eq!(pairs(match_items(&e, &just_enough)).len(), 1);
    let too_far = vec![item(
        vec![span(500_000, 505_000)],
        "update the budget forecast",
        Internal,
    )];
    assert!(match_items(&e, &too_far).is_empty());
}

#[test]
fn assignment_is_one_to_one_best_first() {
    // Two candidates overlap the one existing item; the better overlap wins, the other stays free.
    let e = vec![item(vec![span(0, 40_000)], "first", Internal)];
    let c = vec![
        item(vec![span(10_000, 50_000)], "other words entirely", Internal),
        item(vec![span(0, 40_000)], "unrelated", Internal),
    ];
    assert_eq!(pairs(match_items(&e, &c)), vec![m(0, 1, Basis::Time)]);
    // Two existing items, one candidate.
    let e = vec![
        item(vec![span(0, 40_000)], "x", Internal),
        item(vec![span(20_000, 60_000)], "y", Internal),
    ];
    let c = vec![item(vec![span(20_000, 60_000)], "z", Internal)];
    assert_eq!(pairs(match_items(&e, &c)), vec![m(1, 0, Basis::Time)]);
}

#[test]
fn an_item_with_several_spans_matches_on_its_best_pair() {
    let e = vec![item(
        vec![span(0, 20_000), span(400_000, 420_000)],
        "alpha",
        Internal,
    )];
    let c = vec![item(vec![span(405_000, 425_000)], "beta", Internal)];
    assert_eq!(pairs(match_items(&e, &c)), vec![m(0, 0, Basis::Time)]);
}

#[test]
fn nothing_matches_nothing() {
    assert!(match_items(&[], &[]).is_empty());
    let c = vec![item(vec![span(0, 1_000)], "a b c", Internal)];
    assert!(match_items(&[], &c).is_empty());
}
