//! Exact decimal filters and numeric keyset pagination, transported as text to PostgreSQL.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use proptest::{
    prelude::*,
    test_runner::{Config, RngSeed, TestRunner},
};
use serde_json::{Value, json};
use support::{
    graph::{QueryDb, Seed, user},
    query::{Rng, run},
};
use uuid::Uuid;
use wrapt_core::{ErrorCode, page::Page};
use wrapt_http::query::{Field, FieldRegistry, FieldType, QueryResult, RunOptions};

fn registry() -> FieldRegistry {
    FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .field(
            Field::new(
                "price",
                FieldType::Decimal,
                r"CASE WHEN w.note ~ '^-?[0-9]+(\.[0-9]+)?$' THEN w.note::numeric END",
            )
            .nullable()
            .sortable(),
        )
        .field(
            Field::new(
                "status",
                FieldType::Enum(&["todo", "doing", "done"]),
                "w.status",
            )
            .groupable(),
        )
        .build()
        .unwrap()
}

async fn page(db: &QueryDb, body: &Value) -> Page<Uuid> {
    let QueryResult::Page(page) = run(db, &registry(), body, user(1), RunOptions::default())
        .await
        .unwrap()
    else {
        panic!("page")
    };
    page
}

fn scaled_text(value: i64) -> String {
    let magnitude = value.unsigned_abs();
    format!(
        "{}{}.{:06}",
        if value < 0 { "-" } else { "" },
        magnitude / 1_000_000,
        magnitude % 1_000_000
    )
}

#[test]
fn decimal_filters_match_exact_scaled_integer_oracle_64_cases() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let db = rt.block_on(QueryDb::new());
    let mut rng = Rng::new(20_261_024);
    let values: Vec<Option<i64>> = (0..30)
        .map(|i| {
            (i % 7 != 0).then(|| i64::try_from(rng.below(2_000_000_001)).unwrap() - 1_000_000_000)
        })
        .collect();
    let seeds: Vec<_> = values
        .iter()
        .enumerate()
        .map(|(i, value)| {
            let seed = Seed::new(&format!("row {i}"));
            value.map_or(seed.clone(), |n| seed.note(&scaled_text(n)))
        })
        .collect();
    let ids = rt.block_on(db.bulk_widgets(&seeds));
    let mut runner = TestRunner::new(Config {
        cases: 64,
        rng_seed: RngSeed::Fixed(20_261_025),
        failure_persistence: None,
        ..Config::default()
    });
    runner.run(&any::<u64>(), |seed| {
        let mut rng = Rng::new(seed);
        // Half the boundaries are stored values, making equality and inclusive endpoints matter.
        let sample = values[usize::try_from(rng.below(30)).unwrap()];
        let low = sample.unwrap_or_else(|| i64::try_from(rng.below(2_000_000_001)).unwrap() - 1_000_000_000);
        let high = low + i64::try_from(rng.below(1_000_000_001)).unwrap();
        let number = |n| serde_json::from_str::<Value>(&scaled_text(n)).unwrap();
        for op in ["eq", "lt", "lte", "gt", "gte", "between", "is_null"] {
            let value = match op { "is_null" => Value::Null, "between" => json!([number(low), number(high)]), _ => number(low) };
            let body = json!({"filter": {"field": "price", "op": op, "value": value}, "limit": 200, "include_total": true});
            let page = rt.block_on(page(&db, &body));
            let expected: Vec<Uuid> = ids.iter().zip(&values).filter(|(_, value)| match (op, value) {
                ("is_null", n) => n.is_none(),
                (_, None) => false,
                ("eq", Some(n)) => *n == low,
                ("lt", Some(n)) => *n < low,
                ("lte", Some(n)) => *n <= low,
                ("gt", Some(n)) => *n > low,
                ("gte", Some(n)) => *n >= low,
                ("between", Some(n)) => *n >= low && *n <= high,
                _ => unreachable!(),
            }).map(|(id, _)| *id).collect();
            prop_assert_eq!(page.total, Some(expected.len() as u64));
            prop_assert_eq!(page.items, expected, "operator {}, bounds {}..{}", op, low, high);
        }
        Ok(())
    }).unwrap();
}

#[tokio::test]
async fn decimal_comparison_distinguishes_float_sum_from_point_three_and_zero_sign() {
    let db = QueryDb::new().await;
    let ids = db
        .bulk_widgets(&[
            Seed::new("sum").note("0.30000000000000004"),
            Seed::new("decimal").note("0.3"),
            Seed::new("negative zero").note("-0.0"),
            Seed::new("zero").note("0"),
            Seed::new("invalid").note("not numeric"),
        ])
        .await;
    for (number, expected) in [
        (json!(0.3), vec![ids[1]]),
        (json!(0.1 + 0.2), vec![ids[0]]),
        (json!(-0.0), vec![ids[2], ids[3]]),
    ] {
        let result = page(
            &db,
            &json!({"filter": {"field": "price", "op": "eq", "value": number}}),
        )
        .await;
        assert_eq!(result.items, expected);
    }
    assert_eq!(
        page(&db, &json!({"filter": {"field": "price", "op": "is_null"}}))
            .await
            .items,
        [ids[4]]
    );
}

#[tokio::test]
async fn decimal_sort_nulls_and_cursor_paging_are_numeric_in_lists_and_groups() {
    let db = QueryDb::new().await;
    let values = [
        (Some(-1_000_000_000_000_000_000_i128), Some("-10")),
        (Some(-250_000_000_000_000_000), Some("-2.5")),
        (Some(0), Some("-0.0")),
        (Some(0), Some("0")),
        (Some(30_000_000_000_000_000), Some("0.3")),
        (Some(30_000_000_000_000_004), Some("0.30000000000000004")),
        (Some(100_000_000_000_000_000), Some("1")),
        (Some(200_000_000_000_000_000), Some("2")),
        (Some(1_000_000_000_000_000_000), Some("10")),
        (None, None),
        (None, Some("garbage")),
    ];
    let seeds: Vec<_> = values
        .iter()
        .enumerate()
        .map(|(i, (_, text))| {
            let seed = Seed::new(&format!("row {i}"));
            text.map_or(seed.clone(), |t| seed.note(t))
        })
        .collect();
    let ids = db.bulk_widgets(&seeds).await;
    for dir in ["asc", "desc"] {
        let mut expected: Vec<_> = ids
            .iter()
            .copied()
            .zip(values.iter().map(|(n, _)| *n))
            .collect();
        expected.sort_by(|(a_id, a), (b_id, b)| {
            let ascending = match (a, b) {
                (Some(a), Some(b)) => a.cmp(b),
                (None, None) => std::cmp::Ordering::Equal,
                (None, _) => std::cmp::Ordering::Greater,
                (_, None) => std::cmp::Ordering::Less,
            };
            (if dir == "asc" {
                ascending
            } else {
                ascending.reverse()
            })
            .then_with(|| a_id.cmp(b_id))
        });
        let expected: Vec<_> = expected.into_iter().map(|(id, _)| id).collect();
        for size in 1..=3 {
            for grouped in [false, true] {
                let mut body = json!({"sort": [{"field": "price", "dir": dir}], "limit": size});
                if grouped {
                    body["group_by"] = json!({"field": "status", "per_group_limit": size});
                }
                let mut all = Vec::new();
                loop {
                    let result = run(&db, &registry(), &body, user(1), RunOptions::default())
                        .await
                        .unwrap();
                    let (items, cursor) = match result {
                        QueryResult::Page(p) => (p.items, p.next_cursor),
                        QueryResult::Grouped(mut p) => {
                            assert_eq!(p.groups.len(), 1);
                            let group = p.groups.remove(0);
                            assert_eq!(group.count, ids.len() as u64);
                            (group.items, group.next_cursor)
                        }
                    };
                    assert!(!items.is_empty(), "cursor must not repeat or stall");
                    all.extend(items);
                    assert!(all.len() <= ids.len());
                    let Some(cursor) = cursor else { break };
                    let payload: Value =
                        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(cursor.as_str()).unwrap())
                            .unwrap();
                    assert!(payload["v"][0].is_string() || payload["v"][0].is_null());
                    body["cursor"] = json!(cursor.as_str());
                    if grouped {
                        body["group_by"]["group_key"] = json!("todo");
                    }
                }
                assert_eq!(all, expected, "{dir}, page size {size}, grouped {grouped}");
            }
        }
    }
}

#[tokio::test]
async fn decimal_forged_cursor_is_invalid_query_before_sql_execution() {
    let db = QueryDb::new().await;
    db.bulk_widgets(&[
        Seed::new("first").note("0.1"),
        Seed::new("second").note("0.2"),
    ])
    .await;
    let body = json!({"sort": [{"field": "price"}], "limit": 1});
    let first = page(&db, &body).await;
    let cursor = first.next_cursor.unwrap();
    let payload: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(cursor.as_str()).unwrap()).unwrap();
    assert_eq!(payload["v"][0], json!("0.1"));
    for bad in [json!("1e3"), json!("NaN"), json!("1; select 1"), json!(0.1)] {
        let mut payload = payload.clone();
        payload["v"][0] = bad;
        let mut body = body.clone();
        body["cursor"] = json!(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap()));
        let error = run(&db, &registry(), &body, user(1), RunOptions::default())
            .await
            .unwrap_err();
        assert_eq!(error.problem().code, ErrorCode::InvalidQuery);
    }
}

#[tokio::test]
async fn canonical_f64_text_samples_bind_to_postgres_numeric_without_error() {
    let db = QueryDb::new().await;
    let mut samples = vec![
        f64::MAX,
        f64::MIN,
        f64::MIN_POSITIVE,
        1e-7,
        -0.0,
        0.0,
        0.1 + 0.2,
        f64::from_bits(1),
    ];
    let mut rng = Rng::new(20_261_024);
    while samples.len() < 512 {
        let value = f64::from_bits(rng.next());
        if value.is_finite() {
            samples.push(value);
        }
    }
    let r = registry();
    let mut tx = db.widgets_tx(user(1)).await;
    for value in samples {
        let number = serde_json::Number::from_f64(value).unwrap();
        let body = json!({"filter": {"field": "price", "op": "eq", "value": number}});
        let request = serde_json::from_value(body).unwrap();
        let q = r.validate(&request, user(1)).unwrap();
        let Some(wrapt_http::query::ValidFilter::Condition(c)) = q.filter else {
            panic!("condition")
        };
        let wrapt_http::query::Operand::One(wrapt_http::query::Typed::Decimal(text)) = c.operand
        else {
            panic!("decimal")
        };
        assert_eq!(text.parse::<f64>().unwrap().to_bits(), value.to_bits());
        let canonical: String = sqlx::query_scalar("SELECT ($1::numeric)::text")
            .bind(text)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert!(
            wrapt_http::query::cursor::KeyValue::from_json(FieldType::Decimal, &json!(canonical))
                .is_some()
        );
    }
    tx.rollback().await.unwrap();
}
