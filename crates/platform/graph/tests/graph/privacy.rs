//! The graph privacy functions (SV7 G4): title redaction and alias deletion; mentions and links
//! are counted and kept. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_core::privacy::DoneKind;
use wrapt_graph::privacy;
use wrapt_testkit::{TestDb, manual_clock, system_ctx};

const EMAIL: &str = "rowan.vale@wrapt.example";
const SYSTEM: &str = "00000000-0000-7000-8000-000000000001";

fn redact(s: &str) -> Option<String> {
    s.contains(EMAIL).then(|| s.replace(EMAIL, "[erased]"))
}

async fn entity(test: &TestDb, key: &str, title: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility)
         VALUES ($1, $2, 'fx', 'thing', $3, 'org')",
    )
    .bind(id)
    .bind(key)
    .bind(title)
    .execute(test.admin())
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn titles_are_redacted_aliases_deleted_and_mentions_kept() {
    let test = TestDb::new().await.unwrap();
    let cx = system_ctx(manual_clock());
    let hit = entity(&test, "fx:1", &format!("Call {EMAIL}")).await;
    let miss = entity(&test, "fx:2", "Plain title").await;
    for alias in [format!("page-{EMAIL}"), "keep-me".to_owned()] {
        sqlx::query("INSERT INTO graph.alias (alias, entity_id, reason) VALUES ($1, $2, 'slug')")
            .bind(alias)
            .bind(miss)
            .execute(test.admin())
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO graph.user_mention (entity_id, user_id, field) VALUES ($1, $2, 'title')",
    )
    .bind(hit)
    .bind(SYSTEM.parse::<Uuid>().unwrap())
    .execute(test.admin())
    .await
    .unwrap();
    let patterns = vec![format!("%{EMAIL}%")];
    let user = [SYSTEM.parse::<Uuid>().unwrap()];

    let found = privacy::find(test.db(), &cx, &patterns, &user)
        .await
        .unwrap();
    let get = |store: &str, rel: &str| {
        found
            .iter()
            .find(|f| f.store == store && f.relation == rel)
            .map(|f| f.count)
    };
    assert_eq!(get("graph.entity", "text"), Some(1));
    assert_eq!(get("graph.alias", "text"), Some(1));
    assert_eq!(get("graph.user_mention", "mentioned"), Some(1));

    let done = privacy::erase(test.db(), &cx, &patterns, &redact)
        .await
        .unwrap();
    let n = |store: &str, kind| {
        done.iter()
            .filter(|d| d.store == store && d.kind == kind)
            .map(|d| d.count)
            .sum::<u64>()
    };
    assert_eq!(n("graph.entity", DoneKind::Redacted), 1);
    assert_eq!(n("graph.alias", DoneKind::Deleted), 1);

    let titles: Vec<String> =
        sqlx::query_scalar("SELECT title FROM graph.entity ORDER BY external_key")
            .fetch_all(test.admin())
            .await
            .unwrap();
    assert_eq!(titles, ["Call [erased]", "Plain title"]);
    let aliases: Vec<String> = sqlx::query_scalar("SELECT alias FROM graph.alias")
        .fetch_all(test.admin())
        .await
        .unwrap();
    assert_eq!(aliases, ["keep-me"]);
    let mentions: i64 = sqlx::query_scalar("SELECT count(*) FROM graph.user_mention")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(mentions, 1);
    let again = privacy::erase(test.db(), &cx, &patterns, &redact)
        .await
        .unwrap();
    assert_eq!(again.iter().map(|d| d.count).sum::<u64>(), 0);
}
