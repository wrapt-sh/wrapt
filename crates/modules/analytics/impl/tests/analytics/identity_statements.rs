//! The identity job's chunk writes (persons, links, merges, hand-off records, account lookup) cost
//! the same statements for 5 and for 200 records, and keep the sequential write semantics.
//!
//! Out of scope here, per record by design (each reads rows written earlier in the chunk):
//! `apply_trait` (SELECT and UPDATE), `apply_group` and `account_facts`. The assertion filters the
//! statement log to the targeted statements. Postgres only (no ClickHouse): the chunk's write
//! functions run through `write_graph_for_test`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_analytics::{Change, GraphWriteForTest, LinkSource, write_graph_for_test};
use wrapt_core::Ctx;
use wrapt_testkit::{TestDb, manual_clock, statements};

const NS: &str = "toucan";

fn person(n: usize) -> Uuid {
    Uuid::from_u128(0x7000_0000 + n as u128)
}

fn input(users: usize, tag: &str) -> GraphWriteForTest {
    let mut input = GraphWriteForTest::default();
    for n in 0..users {
        let user = format!("{tag}-u{n}");
        input.changes.push(Change::Person {
            namespace: NS.into(),
            user_id: user.clone(),
            person_id: Uuid::new_v4(),
            at_ms: 1_000 + n as i64,
        });
        input.changes.push(Change::Link {
            namespace: NS.into(),
            anonymous_id: format!("{tag}-a{n}"),
            person_id: Uuid::new_v4(),
            source: LinkSource::Identify,
            at_ms: 2_000 + n as i64,
        });
        input.identifications.push((
            Uuid::new_v4(),
            NS.into(),
            Uuid::new_v4(),
            "form",
            3_000,
            4_000,
        ));
    }
    input
}

/// The statements the task targets: inserts into person, identity_link, person_merge and
/// identification, the person merge update, and the account_member lookup.
fn targeted(log: Vec<String>) -> Vec<String> {
    log.into_iter()
        .filter(|s| {
            s.contains("INSERT INTO analytics.person")
                || s.contains("INSERT INTO analytics.identity_link")
                || s.contains("INSERT INTO analytics.person_merge")
                || s.contains("INSERT INTO analytics.identification")
                || s.contains("UPDATE analytics.person")
                || s.contains("analytics.account_member")
        })
        .collect()
}

async fn run(db: &TestDb, input: &GraphWriteForTest) -> (u64, Vec<String>) {
    let cx = Ctx::system("identity.test", manual_clock());
    let capture = statements::capture();
    let (new, _) = write_graph_for_test(db.db(), &cx, input).await.unwrap();
    (new, targeted(capture.finish()))
}

#[tokio::test]
async fn chunk_writes_cost_the_same_statements_for_five_and_two_hundred_records() {
    let db = TestDb::new().await.unwrap();
    let mut few = input(5, "few");
    let mut many = input(200, "many");
    // Merges and the domain lookup: persons exist after the first phase of the same chunk.
    for (input, count) in [(&mut few, 5), (&mut many, 200)] {
        for n in 0..count {
            let (from, to) = match &input.changes[n * 2] {
                Change::Person { person_id, .. } => (*person_id, Uuid::new_v4()),
                _ => unreachable!(),
            };
            input.changes.push(Change::Merge {
                namespace: NS.into(),
                from_person: from,
                to_person: to,
                at_ms: 5_000,
            });
            input.domain_persons.push(from);
        }
    }
    run(&db, &input(1, "warm")).await;
    let (few_new, few_log) = run(&db, &few).await;
    let (many_new, many_log) = run(&db, &many).await;
    assert_eq!((few_new, many_new), (5, 200));
    assert_eq!(few_log.len(), many_log.len(), "{many_log:#?}");
    // persons, links, merge update, merge insert, identifications, account lookup.
    assert_eq!(many_log.len(), 6, "{many_log:#?}");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM analytics.person_merge")
        .fetch_one(db.admin())
        .await
        .unwrap();
    assert_eq!(rows, 205);
}

#[tokio::test]
async fn a_link_then_an_alias_in_one_chunk_keeps_the_first_time_and_the_last_target() {
    let db = TestDb::new().await.unwrap();
    let (email_person, real_person) = (person(1), person(2));
    let input = GraphWriteForTest {
        changes: vec![
            Change::Link {
                namespace: NS.into(),
                anonymous_id: "anon-1".into(),
                person_id: email_person,
                source: LinkSource::Identify,
                at_ms: 1_000,
            },
            Change::Link {
                namespace: NS.into(),
                anonymous_id: "anon-1".into(),
                person_id: real_person,
                source: LinkSource::Alias,
                at_ms: 9_000,
            },
        ],
        ..GraphWriteForTest::default()
    };
    let (_, log) = run(&db, &input).await;
    assert_eq!(log.len(), 1);
    let row: (Uuid, String, i64) = sqlx::query_as(
        "SELECT person_id, source, (extract(epoch FROM first_seen) * 1000)::int8
           FROM analytics.identity_link WHERE namespace = $1 AND anonymous_id = 'anon-1'",
    )
    .bind(NS)
    .fetch_one(db.admin())
    .await
    .unwrap();
    assert_eq!(row, (real_person, "alias".to_owned(), 1_000));
}

#[tokio::test]
async fn a_repeated_merge_source_keeps_the_last_target_and_one_history_row() {
    let db = TestDb::new().await.unwrap();
    let (from, first, last) = (person(1), person(2), person(3));
    let seed = GraphWriteForTest {
        changes: vec![Change::Person {
            namespace: NS.into(),
            user_id: "u1".into(),
            person_id: from,
            at_ms: 1_000,
        }],
        ..GraphWriteForTest::default()
    };
    run(&db, &seed).await;
    let merge = |to| Change::Merge {
        namespace: NS.into(),
        from_person: from,
        to_person: to,
        at_ms: 2_000,
    };
    let input = GraphWriteForTest {
        changes: vec![merge(first), merge(last)],
        ..GraphWriteForTest::default()
    };
    run(&db, &input).await;
    // A replay moves nothing and writes no history.
    run(&db, &input).await;
    let into: Option<Uuid> =
        sqlx::query_scalar("SELECT merged_into FROM analytics.person WHERE person_id = $1")
            .bind(from)
            .fetch_one(db.admin())
            .await
            .unwrap();
    assert_eq!(into, Some(last));
    let history: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT from_person, to_person FROM analytics.person_merge")
            .fetch_all(db.admin())
            .await
            .unwrap();
    assert_eq!(history, vec![(from, last)]);
}
