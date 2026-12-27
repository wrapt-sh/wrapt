//! D13: the result budget. `budget::fit` is the backstop that keeps every result within
//! 24,000 characters; the seeded-data test of `links.list` belongs to the platform tools.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::{Value, json};
use wrapt_mcp::budget::{MAX_RESULT_CHARS, TooLarge, compact_chars, fit};

fn long(c: char, n: usize) -> String {
    std::iter::repeat_n(c, n).collect()
}

#[test]
fn the_limit_is_24000() {
    assert_eq!(MAX_RESULT_CHARS, 24_000);
}

#[test]
fn a_value_that_fits_is_returned_unchanged() {
    let v = json!({"items": [{"title": "a"}, {"title": "b"}], "n": 2});
    assert_eq!(fit(v.clone(), 24_000).unwrap(), v);
    // exactly at the limit
    let n = compact_chars(&v);
    assert_eq!(fit(v.clone(), n).unwrap(), v);
    assert_ne!(fit(v.clone(), n - 1).ok(), Some(v));
}

#[test]
fn the_longest_string_is_cut_and_the_result_is_marked() {
    let v = json!({"title": "short", "body": long('a', 30_000)});
    let out = fit(v, 24_000).unwrap();
    assert!(compact_chars(&out) <= 24_000);
    assert_eq!(out["truncated"], true);
    assert_eq!(out["title"], "short");
    let body = out["body"].as_str().unwrap();
    assert!(body.ends_with('…'));
    assert!(body.starts_with("aaaa"));
}

#[test]
fn longest_strings_go_first() {
    let v = json!({"a": long('a', 10_000), "b": long('b', 100), "c": long('c', 9_000)});
    let out = fit(v, 12_000).unwrap();
    assert!(compact_chars(&out) <= 12_000);
    assert_eq!(
        out["b"].as_str().unwrap(),
        long('b', 100),
        "the short string is untouched"
    );
    assert!(out["a"].as_str().unwrap().ends_with('…'));
    assert_eq!(out["truncated"], true);
}

#[test]
fn nested_strings_are_reached() {
    let v = json!({"items": [{"title": long('t', 20_000), "ref": "WG-1"}, {"title": "x", "ref": "WG-2"}]});
    let out = fit(v, 5_000).unwrap();
    assert!(compact_chars(&out) <= 5_000);
    assert_eq!(out["items"][0]["ref"], "WG-1");
    assert_eq!(out["items"][1]["title"], "x");
    assert!(out["items"][0]["title"].as_str().unwrap().ends_with('…'));
}

#[test]
fn characters_are_counted_not_bytes() {
    let v = json!({"text": long('é', 30_000)});
    let out = fit(v, 24_000).unwrap();
    assert!(compact_chars(&out) <= 24_000);
    assert!(out["text"].as_str().unwrap().chars().count() > 23_000);
}

#[test]
fn escapes_count_in_the_compact_form() {
    let v = json!({"text": long('"', 30_000)});
    let out = fit(v, 24_000).unwrap();
    assert!(compact_chars(&out) <= 24_000, "{}", compact_chars(&out));
    assert_eq!(out["truncated"], true);
}

#[test]
fn a_result_that_cannot_shrink_is_an_error() {
    let v = json!({"items": (0..30_000).collect::<Vec<u32>>()});
    assert_eq!(fit(v, 24_000), Err(TooLarge));
}

#[test]
fn a_root_that_is_not_an_object_is_wrapped_when_cut() {
    let out = fit(Value::String(long('x', 500)), 100).unwrap();
    assert_eq!(out["truncated"], true);
    assert!(compact_chars(&out) <= 100);
    assert!(out["value"].as_str().unwrap().ends_with('…'));
}

#[test]
fn many_strings_are_levelled() {
    let items: Vec<Value> = (0..50)
        .map(|i| json!({"title": long('z', 1_000 + i)}))
        .collect();
    let v = json!({"items": items});
    let out = fit(v, 24_000).unwrap();
    assert!(compact_chars(&out) <= 24_000);
    assert_eq!(out["truncated"], true);
}

#[test]
fn an_existing_truncated_flag_is_kept() {
    let v = json!({"truncated": true, "body": long('a', 100)});
    let out = fit(v.clone(), 24_000).unwrap();
    assert_eq!(out, v);
}

// ---- links.list on seeded data (D5) ----

use support::world::{World, ok_content};

#[tokio::test]
async fn links_list_stays_within_the_budget_and_pages_without_loss() {
    let w = World::new().await;
    let hub = w.widget("Fictional hub", World::org()).await;
    let titles: Vec<String> = (0..120)
        .map(|n| format!("{n:03} {}", long('x', 396)))
        .collect();
    assert!(titles.iter().all(|t| t.chars().count() == 400));
    let ends = w.gadgets(&titles, World::org()).await;
    let pairs: Vec<_> = ends.iter().map(|e| (&hub, e)).collect();
    w.links(&pairs, "fx_blocks").await;
    let pat = w.pat(None).await;

    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let mut args = json!({"ref": hub.key, "limit": 100});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let (status, body) = w.pat_call(&pat, "links_list", args).await;
        assert_eq!(status, 200);
        let page = ok_content(&body);
        // the text item is the compact JSON of the structured result
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.chars().count() <= MAX_RESULT_CHARS,
            "{}",
            text.chars().count()
        );
        assert_eq!(&serde_json::from_str::<Value>(text).unwrap(), page);
        pages += 1;
        let items = page["items"].as_array().unwrap();
        assert!(!items.is_empty());
        seen.extend(
            items
                .iter()
                .map(|i| i["other"]["ref"].as_str().unwrap().to_owned()),
        );
        if pages == 1 {
            assert_eq!(
                page["truncated"], true,
                "100 items of 400-character titles do not fit"
            );
            assert!(items.len() < 100);
        }
        match page.get("next_cursor") {
            Some(c) => cursor = Some(c.as_str().unwrap().to_owned()),
            None => {
                assert_eq!(page["truncated"], false);
                break;
            }
        }
        assert!(pages < 20);
    }
    assert!(pages >= 3);
    assert_eq!(seen.len(), 120);
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 120, "every link exactly once");
    let mut want: Vec<String> = ends.iter().map(|e| e.key.clone()).collect();
    want.sort();
    assert_eq!(unique, want);
}
