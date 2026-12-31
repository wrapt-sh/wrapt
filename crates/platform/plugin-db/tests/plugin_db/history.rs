//! The history lines a plugin writes for its own events, and people mentioned in its records.

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::support::*;

/// An event as its owner published it, `minutes` ago.
async fn event(w: &World, event_type: &str, subject: Uuid, minutes: i32, acl: Value) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO events.outbox (id, type, schema_version, occurred_at, actor, subject_ref, \
         subject_id, payload, acl, correlation_id, module, feed_seq, published_at) \
         VALUES (gen_random_uuid(), $1, 1, now() - $3 * interval '1 minute', \
         jsonb_build_object('type', 'user', 'user_id', $4::uuid), 'T-1', $2, '{}', $5, \
         gen_random_uuid(), split_part($1, '.', 1), \
         (SELECT COALESCE(max(feed_seq), 0) + 1 FROM events.outbox), now()) RETURNING id",
    )
    .bind(event_type)
    .bind(subject)
    .bind(minutes)
    .bind(ALICE)
    .bind(acl)
    .fetch_one(w.db.admin())
    .await
    .unwrap()
}

fn org() -> Value {
    json!({"visibility": "org", "principals": [], "data_class": null})
}

async fn add(
    pool: &PgPool,
    event: Uuid,
    lines: Value,
) -> Result<Vec<(i32, Uuid, bool)>, sqlx::Error> {
    sqlx::query_as("SELECT line, id, created FROM wrapt_api_v1.activity_add($1, $2)")
        .bind(event)
        .bind(lines)
        .fetch_all(pool)
        .await
}

async fn last(pool: &PgPool, event: Uuid, key: &str) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM wrapt_api_v1.activity_last($1, $2)")
        .bind(event)
        .bind(key)
        .fetch_optional(pool)
        .await
}

fn renamed(summary: &str) -> Value {
    json!({"kind": "field_changed", "summary": summary, "data": {"field": "title"},
        "coalesce_key": "title"})
}

#[tokio::test]
async fn a_plugin_writes_the_lines_of_its_own_events_once() {
    let w = world().await;
    let task = record(&w.tasks, "T", "Plan the launch").await;
    let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
    let acl = json!({"visibility": "restricted", "principals": [ALICE], "data_class": "crm.pii",
        "data_classes": ["crm.pii", "revenue"], "project_id": b, "also_projects": [a]});
    let e = event(&w, "tasks.task.updated", task, 0, acl).await;
    let lines = json!([renamed("renamed"), {"kind": "linked", "summary": "linked", "data": {},
        "related_ids": [a], "notable": true}]);
    let written = add(&w.tasks, e, lines.clone()).await.unwrap();
    assert_eq!(
        written.iter().map(|r| (r.0, r.2)).collect::<Vec<_>>(),
        [(0, true), (1, true)]
    );
    // Told again: nothing happens.
    assert_eq!(add(&w.tasks, e, lines).await.unwrap(), []);
    // Who did it, when, and who may read it are those of the event.
    let rows: Vec<(String, Uuid, String, Vec<Uuid>, Option<String>, Vec<String>)> = sqlx::query_as(
        "SELECT kind, actor_user_id, visibility, acl_principals, data_class, data_classes \
         FROM events.activity a WHERE event_id = $1 \
           AND occurred_at = (SELECT occurred_at FROM events.outbox WHERE id = $1) \
           AND subject_id = $2 AND subject_ref = 'T-1' ORDER BY id",
    )
    .bind(e)
    .bind(task)
    .fetch_all(w.db.admin())
    .await
    .unwrap();
    let expected = |kind: &str| {
        (
            kind.to_owned(),
            ALICE,
            "restricted".to_owned(),
            vec![ALICE],
            Some("crm.pii".to_owned()),
            vec!["revenue".to_owned(), "crm.pii".to_owned()],
        )
    };
    assert_eq!(rows, [expected("field_changed"), expected("linked")]);
    let projects: Vec<(Uuid, Vec<Uuid>)> =
        sqlx::query_as("SELECT project_id, acl_projects FROM events.activity")
            .fetch_all(w.db.admin())
            .await
            .unwrap();
    assert_eq!(projects, [(b, vec![a, b]), (b, vec![a, b])]);
    let mine: i64 = sqlx::query_scalar("SELECT count(*) FROM wrapt_api_v1.my_activity")
        .fetch_one(&w.tasks)
        .await
        .unwrap();
    assert_eq!(mine, 2);
}

#[tokio::test]
async fn a_line_can_be_merged_into_the_last_one_with_its_key() {
    let w = world().await;
    let task = record(&w.tasks, "T", "Plan the launch").await;
    let first = event(&w, "tasks.task.updated", task, 9, org()).await;
    let second = event(&w, "tasks.task.updated", task, 3, org()).await;
    let third = event(&w, "tasks.task.updated", task, 1, org()).await;
    add(&w.tasks, first, json!([renamed("one")])).await.unwrap();
    assert_eq!(
        last(&w.tasks, second, "title").await.unwrap(),
        None,
        "too old"
    );
    let line = add(&w.tasks, second, json!([renamed("two")]))
        .await
        .unwrap()[0]
        .1;
    assert_eq!(last(&w.tasks, third, "status").await.unwrap(), None);
    assert_eq!(last(&w.tasks, third, "title").await.unwrap(), Some(line));
    let mut merged = renamed("two and three");
    merged["into"] = json!(line);
    assert_eq!(
        add(&w.tasks, third, json!([merged])).await.unwrap(),
        [(0, line, false)]
    );
    let lines: Vec<(String, Uuid)> =
        sqlx::query_as("SELECT summary, event_id FROM events.activity ORDER BY occurred_at")
            .fetch_all(w.db.admin())
            .await
            .unwrap();
    assert_eq!(
        lines,
        [
            ("one".to_owned(), first),
            ("two and three".to_owned(), third)
        ]
    );

    // Never into the line of another reader or of the server.
    let restricted = json!({"visibility": "restricted", "principals": [BOB], "data_class": null});
    let fourth = event(&w, "tasks.task.updated", task, 0, restricted).await;
    assert_eq!(last(&w.tasks, fourth, "title").await.unwrap(), None);
    let link = event(&w, "graph.link.created", task, 0, org()).await;
    let by_core = add(w.db.admin(), link, json!([renamed("linked")]))
        .await
        .unwrap()[0]
        .1;
    let fifth = event(&w, "tasks.task.updated", task, 0, org()).await;
    assert_eq!(last(&w.tasks, fifth, "title").await.unwrap(), None);
    let mut steal = renamed("not linked");
    steal["into"] = json!(by_core);
    assert_eq!(
        code(add(&w.tasks, fifth, json!([steal])).await),
        REFUSED,
        "a line of the server"
    );
}

#[tokio::test]
async fn a_plugin_describes_no_event_of_others() {
    let w = world().await;
    let task = record(&w.tasks, "T", "Plan the launch").await;
    let note = record(&w.notes, "N", "Secret").await;
    let line = json!([{"kind": "x", "summary": "x", "data": {}}]);
    for (what, e) in [
        (
            "another plugin's",
            event(&w, "notes.note.updated", note, 0, org()).await,
        ),
        (
            "the server's, about an own record",
            event(&w, "graph.link.created", task, 0, org()).await,
        ),
        (
            "a mention in another plugin's record",
            event(&w, "graph.user.mentioned", note, 0, org()).await,
        ),
        ("none", Uuid::now_v7()),
    ] {
        assert_eq!(
            code(add(&w.tasks, e, line.clone()).await),
            REFUSED,
            "{what}"
        );
        assert_eq!(code(last(&w.tasks, e, "x").await), REFUSED, "{what}");
    }
    let mine = event(&w, "graph.user.mentioned", task, 0, org()).await;
    assert_eq!(add(&w.tasks, mine, line).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_record_that_is_gone_for_good_gets_no_line() {
    let w = world().await;
    let (task, other) = (
        record(&w.tasks, "T", "Plan the launch").await,
        Uuid::now_v7(),
    );
    let e = event(&w, "tasks.task.updated", task, 0, org()).await;
    sqlx::query("INSERT INTO events.activity_purged (entity_id) VALUES ($1)")
        .bind(other)
        .execute(w.db.admin())
        .await
        .unwrap();
    let mut names_it = renamed("linked");
    names_it["related_ids"] = json!([other]);
    let written = add(&w.tasks, e, json!([names_it, renamed("renamed")]))
        .await
        .unwrap();
    assert_eq!(
        written.iter().map(|r| (r.0, r.2)).collect::<Vec<_>>(),
        [(1, true)]
    );
}
