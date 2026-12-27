//! Lateral group sources: memberships, ordering, viewer scope and per-group keysets.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;

use jiff::tz::TimeZone;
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
use wrapt_core::{id::UserId, page::GroupedPage, query::SortDir};
use wrapt_http::query::{Field, FieldRegistry, FieldType, Lifecycle, QueryResult, RunOptions};

const LABELS: &str = "(SELECT l AS v, l AS o FROM unnest(w.labels) AS l)";

fn registry(source: &'static str, key: FieldType, ordered: bool) -> FieldRegistry {
    FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .lifecycle(Lifecycle {
            archived_at: Some("w.archived_at"),
            deleted_at: Some("w.deleted_at"),
        })
        .field(
            Field::new("labels", FieldType::TextArray, "w.labels")
                .group_lateral(source, key, ordered),
        )
        .field(Field::new("priority", FieldType::Number, "w.priority").nullable())
        .field(Field::new("title", FieldType::Text, "w.title").sortable())
        .default_sort("title", SortDir::Asc)
        .build()
        .unwrap()
}

async fn groups(
    db: &QueryDb,
    registry: &FieldRegistry,
    body: &Value,
    who: UserId,
    options: RunOptions<'_>,
) -> GroupedPage<Uuid> {
    let QueryResult::Grouped(page) = run(db, registry, body, who, options).await.unwrap() else {
        panic!("groups")
    };
    page
}

#[tokio::test]
async fn label_source_repeats_memberships_counts_nulls_and_pages_each_group_once() {
    let db = QueryDb::new().await;
    let seeds = [
        Seed::new("0").labels(&["a", "b"]),
        Seed::new("1").labels(&["a"]),
        Seed::new("2").labels(&["b"]),
        Seed::new("3").labels(&["a", "b"]),
        Seed::new("4"),
        Seed::new("5"),
        Seed::new("6"),
        Seed::new("archived")
            .labels(&["a"])
            .archived("2026-10-01T00:00:00Z"),
        Seed::new("trashed")
            .labels(&["b"])
            .deleted("2026-10-01T00:00:00Z"),
    ];
    let ids = db.bulk_widgets(&seeds).await;
    db.widget(
        Seed::new("hidden")
            .labels(&["a"])
            .restricted_to(&[user(2).as_uuid()]),
    )
    .await;
    let r = registry(LABELS, FieldType::Text, true);
    let expected = [
        (json!("a"), vec![ids[0], ids[1], ids[3]]),
        (json!("b"), vec![ids[0], ids[2], ids[3]]),
        (Value::Null, vec![ids[4], ids[5], ids[6]]),
    ];
    for size in [1, 2] {
        let board = json!({"group_by": {"field": "labels", "per_group_limit": size}});
        let page = groups(&db, &r, &board, user(1), RunOptions::default()).await;
        assert_eq!(
            page.groups
                .iter()
                .map(|g| g.key.clone())
                .collect::<Vec<_>>(),
            [json!("a"), json!("b"), Value::Null]
        );
        for (group, (key, expected)) in page.groups.iter().zip(&expected) {
            assert_eq!(group.count, expected.len() as u64);
            let mut all = group.items.clone();
            let mut cursor = group.next_cursor.clone();
            let mut pages = 0;
            while let Some(next) = cursor {
                pages += 1;
                assert!(pages <= expected.len(), "cursor must progress");
                let more = json!({"group_by": {"field": "labels", "per_group_limit": size, "group_key": key}, "cursor": next.as_str()});
                let page = groups(&db, &r, &more, user(1), RunOptions::default()).await;
                assert_eq!(page.groups.len(), 1);
                let group = &page.groups[0];
                assert_eq!(&group.key, key);
                assert_eq!(group.count, expected.len() as u64);
                all.extend_from_slice(&group.items);
                cursor = group.next_cursor.clone();
            }
            assert_eq!(&all, expected);
        }
    }
}

#[tokio::test]
async fn bucket_source_date_placeholders_follow_run_options_zone() {
    let db = QueryDb::new().await;
    let ids = db
        .bulk_widgets(&[
            Seed::new("23").due("2026-10-23"),
            Seed::new("24").due("2026-10-24"),
            Seed::new("25").due("2026-10-25"),
            Seed::new("none"),
        ])
        .await;
    let r = registry(
        "(SELECT CASE WHEN w.due_on < {date:today} THEN 'past' WHEN w.due_on = {date:today} THEN 'today' WHEN w.due_on <= {date:end_of_week} THEN 'week' ELSE 'later' END AS v WHERE w.due_on IS NOT NULL)",
        FieldType::Enum(&["past", "today", "week", "later"]),
        false,
    );
    for (name, expected) in [
        (
            "Pacific/Kiritimati",
            vec![
                (json!("past"), vec![ids[0], ids[1]]),
                (json!("today"), vec![ids[2]]),
                (Value::Null, vec![ids[3]]),
            ],
        ),
        (
            "Pacific/Pago_Pago",
            vec![
                (json!("today"), vec![ids[0]]),
                (json!("week"), vec![ids[1], ids[2]]),
                (Value::Null, vec![ids[3]]),
            ],
        ),
    ] {
        let zone = TimeZone::get(name).unwrap();
        let page = groups(
            &db,
            &r,
            &json!({"group_by": {"field": "labels"}}),
            user(1),
            RunOptions {
                zone: Some(&zone),
                ..RunOptions::default()
            },
        )
        .await;
        assert_eq!(
            page.groups
                .iter()
                .map(|g| (g.key.clone(), g.items.clone()))
                .collect::<Vec<_>>(),
            expected,
            "{name}"
        );
    }
}

#[tokio::test]
async fn viewer_scoped_ref_source_hides_joined_rows_outside_acl_and_binds_me() {
    let db = QueryDb::new().await;
    let (parent, _) = db
        .widget(
            Seed::new("restricted parent")
                .status("doing")
                .restricted_to(&[user(2).as_uuid()]),
        )
        .await;
    let (child, _) = db
        .widget(Seed::new("child").labels(&["restricted parent"]))
        .await;
    let r = FieldRegistry::builder("widgets", "fx_widgets.widget", "w").id_column("w.id")
        .field(Field::new("parent", FieldType::Ref { prefixes: &["WG"] }, "w.gadget_id")
            .group_lateral("(SELECT x.title AS v, x.priority AS o FROM fx_widgets.widget x WHERE x.title = ANY(w.labels) AND {visible:x} AND {me} IS NOT NULL)", FieldType::Text, true))
        .field(Field::new("title", FieldType::Text, "w.title"))
        .build().unwrap();
    for (who, key) in [
        (user(1), Value::Null),
        (user(2), json!("restricted parent")),
    ] {
        let page = groups(&db, &r, &json!({"filter": {"field": "title", "op": "eq", "value": "child"}, "group_by": {"field": "parent"}}), who, RunOptions::default()).await;
        assert_eq!(page.groups.len(), 1);
        assert_eq!(page.groups[0].key, key);
        assert_eq!(page.groups[0].items, [child]);
        assert_ne!(child, parent);
        // A source can yield zero rows even when the filter field itself is non-nullable.
        let selected = groups(&db, &r, &json!({"filter": {"field": "title", "op": "eq", "value": "child"}, "group_by": {"field": "parent", "group_key": key}}), who, RunOptions::default()).await;
        assert_eq!(selected.groups[0].items, [child]);
    }
}

#[tokio::test]
async fn group_order_uses_enum_then_source_order_then_value_with_contiguous_ties() {
    let db = QueryDb::new().await;
    db.bulk_widgets(&[
        Seed::new("0").labels(&["b", "a"]),
        Seed::new("1").labels(&["b", "a"]),
        Seed::new("2"),
    ])
    .await;
    for (source, key, ordered, expected) in [
        (
            LABELS,
            FieldType::Enum(&["b", "a"]),
            true,
            vec![json!("b"), json!("a"), Value::Null],
        ),
        (
            "(SELECT l AS v, CASE l WHEN 'b' THEN 0 ELSE 1 END AS o FROM unnest(w.labels) AS l)",
            FieldType::Text,
            true,
            vec![json!("b"), json!("a"), Value::Null],
        ),
        (
            "(SELECT l AS v, 0 AS o FROM unnest(w.labels) AS l)",
            FieldType::Text,
            true,
            vec![json!("a"), json!("b"), Value::Null],
        ),
        (
            LABELS,
            FieldType::Text,
            false,
            vec![json!("a"), json!("b"), Value::Null],
        ),
    ] {
        let r = registry(source, key, ordered);
        let page = groups(
            &db,
            &r,
            &json!({"group_by": {"field": "labels"}}),
            user(1),
            RunOptions::default(),
        )
        .await;
        assert_eq!(
            page.groups
                .iter()
                .map(|g| g.key.clone())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            page.groups.iter().map(|g| g.count).collect::<Vec<_>>(),
            [2, 2, 1]
        );
        assert_eq!(
            page.groups[0].items.len(),
            2,
            "equal order values must not interleave groups"
        );
    }
}

#[test]
fn label_group_union_multiplicity_and_counts_match_seeded_oracle_64_cases() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let db = rt.block_on(QueryDb::new());
    let r = registry(LABELS, FieldType::Text, true);
    let mut runner = TestRunner::new(Config {
        cases: 64,
        rng_seed: RngSeed::Fixed(20_261_024),
        failure_persistence: None,
        ..Config::default()
    });
    let case = std::cell::Cell::new(0);
    runner
        .run(&(any::<u64>(), 0i64..4), |(seed, threshold)| {
            case.set(case.get() + 1);
            let prefix = format!("case {} /", case.get());
            let mut rng = Rng::new(seed);
            let seeds: Vec<_> = (0..30)
                .map(|i| {
                    let labels: Vec<_> = ["a", "b", "c", "d"]
                        .into_iter()
                        .filter(|_| rng.below(3) == 0)
                        .collect();
                    Seed::new(&format!("{prefix}{i:02}"))
                        .labels(&labels)
                        .priority(i64::try_from(rng.below(4)).unwrap())
                })
                .collect();
            let ids = rt.block_on(db.bulk_widgets(&seeds));
            let mut expected: BTreeMap<Option<String>, Vec<Uuid>> = BTreeMap::new();
            let mut multiplicity: BTreeMap<Uuid, usize> = BTreeMap::new();
            for (id, row) in ids
                .iter()
                .zip(&seeds)
                .filter(|(_, row)| row.priority.unwrap() >= threshold)
            {
                let keys = if row.labels.is_empty() {
                    vec![None]
                } else {
                    row.labels.iter().cloned().map(Some).collect()
                };
                multiplicity.insert(*id, keys.len());
                for key in keys {
                    expected.entry(key).or_default().push(*id);
                }
            }
            let body = json!({"filter": {"and": [
            {"field": "title", "op": "starts_with", "value": prefix},
            {"field": "priority", "op": "gte", "value": threshold}
        ]}, "group_by": {"field": "labels", "per_group_limit": 200}});
            let page = rt.block_on(groups(&db, &r, &body, user(1), RunOptions::default()));
            prop_assert_eq!(page.groups.len(), expected.len());
            let mut actual = BTreeMap::<Uuid, usize>::new();
            for group in page.groups {
                let key = group.key.as_str().map(str::to_owned);
                prop_assert_eq!(&group.items, expected.get(&key).unwrap());
                prop_assert_eq!(group.count, group.items.len() as u64);
                prop_assert!(group.next_cursor.is_none());
                for id in group.items {
                    *actual.entry(id).or_default() += 1;
                }
            }
            prop_assert_eq!(actual, multiplicity);
            Ok(())
        })
        .unwrap();
}
