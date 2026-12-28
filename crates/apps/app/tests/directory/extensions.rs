//! What plugins add to people and organizations (ADR-0126 section 7) through a merge and its undo:
//! the fields and identifiers move with the record, come back with it, and what a plugin changed
//! after the merge stays as it is. Needs `WRAPT_TEST_DATABASE_URL`.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_db::{Delegation, Schema, Tx};
use wrapt_directory::DirectoryWriter;
use wrapt_directory_api::{AssertionMethod, DirectoryWrites, PlaceIdentifier, UnmergeDone};
use wrapt_plugin_sdk::directory::ProvidesDirectory;

use crate::merge::{W, world};

const USER: &str = "revenue.user";

fn schema() -> Schema {
    Schema::parse("revenue").unwrap()
}

/// A plugin that adds two fields and an identifier to people.
fn plugin() -> DirectoryWriter {
    let provides: ProvidesDirectory = serde_json::from_value(json!({
        "identifier_kinds": [{"kind": USER, "entity": "person", "label": "User",
                              "format": "<space>:<user>"}],
        "attributes": [
            {"key": "revenue.score", "entity": "person", "label": "Score", "type": "number"},
            {"key": "revenue.stage", "entity": "person", "label": "Stage", "type": "text"},
        ],
    }))
    .unwrap();
    DirectoryWriter::new(Delegation::issue(
        "revenue",
        [schema()],
        wrapt_directory::SCHEMA,
    ))
    .with_declared(provides)
}

async fn set(w: &W, entity: Uuid, values: Value) {
    let values: BTreeMap<String, Value> = serde_json::from_value(values).unwrap();
    let mut tx = Tx::begin(w.t.test.db(), schema(), &w.cx).await.unwrap();
    plugin()
        .write_attributes(&mut tx, entity, &values)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn put(w: &W, value: &str, from: Option<Uuid>, to: Option<Uuid>) {
    let mut tx = Tx::begin(w.t.test.db(), schema(), &w.cx).await.unwrap();
    plugin()
        .place_identifiers(
            &mut tx,
            &[PlaceIdentifier {
                kind: USER.to_owned(),
                value: value.to_owned(),
                from,
                to,
                method: AssertionMethod::EmailExact,
                confidence: None,
            }],
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// The current fields of `entity`, `key=value` in key order.
async fn fields(w: &W, entity: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT key || '=' || value::text FROM directory.attribute \
         WHERE entity_id = $1 AND valid_to IS NULL ORDER BY key",
    )
    .bind(entity)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

/// The current values of the added identifier on `entity`.
async fn held(w: &W, entity: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT value_norm FROM directory.identifier \
         WHERE entity_id = $1 AND kind = $2 AND valid_to IS NULL ORDER BY 1",
    )
    .bind(entity)
    .bind(USER)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

async fn sources(w: &W, id: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT unnest(sources) FROM directory.person WHERE id = $1 ORDER BY 1")
        .bind(id)
        .fetch_all(w.t.test.admin())
        .await
        .unwrap()
}

async fn merge(w: &W, loser: Uuid, survivor: Uuid) -> Uuid {
    w.merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap()
        .merge_record
}

async fn undo(w: &W, record: Uuid) -> UnmergeDone {
    w.merges().unmerge(&w.admin, record).await.unwrap()
}

#[tokio::test]
async fn a_merge_moves_what_a_plugin_added_and_an_undo_brings_it_back() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@added.example").await;
    let (_, loser) = w.person("Lou Loser", "lou@added.example").await;
    set(&w, survivor, json!({"revenue.score": 1})).await;
    set(
        &w,
        loser,
        json!({"revenue.score": 2, "revenue.stage": "won"}),
    )
    .await;
    put(&w, "eu:secret-lou", None, Some(loser)).await;

    let record = merge(&w, loser, survivor).await;
    assert_eq!(
        fields(&w, survivor).await,
        ["revenue.score=1", "revenue.stage=\"won\""],
        "the survivor's own value stays"
    );
    assert_eq!(fields(&w, loser).await, [""; 0]);
    assert_eq!(held(&w, survivor).await, ["eu:secret-lou"]);
    let kept: Value = sqlx::query_scalar(
        "SELECT jsonb_build_array(snapshot, moved) FROM directory.merge_record WHERE id = $1",
    )
    .bind(record)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    let kept = kept.to_string();
    assert!(
        !kept.contains("secret-lou") && !kept.contains("won"),
        "the merge record holds no value a plugin added: {kept}"
    );

    let done = undo(&w, record).await;
    assert!(done.kept.is_empty(), "{:?}", done.kept);
    assert_eq!(done.restored.attributes, 2);
    assert_eq!(fields(&w, survivor).await, ["revenue.score=1"]);
    assert_eq!(
        fields(&w, loser).await,
        ["revenue.score=2", "revenue.stage=\"won\""]
    );
    assert_eq!(held(&w, survivor).await, [""; 0]);
    assert_eq!(held(&w, loser).await, ["eu:secret-lou"]);
    for id in [survivor, loser] {
        assert_eq!(sources(&w, id).await, ["crm", "revenue"]);
    }
}

#[tokio::test]
async fn an_undo_keeps_what_the_plugin_changed_after_the_merge() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@later.example").await;
    let (_, loser) = w.person("Lou Loser", "lou@later.example").await;
    let (_, other) = w.person("Olga Other", "olga@later.example").await;
    set(
        &w,
        loser,
        json!({"revenue.score": 2, "revenue.stage": "won"}),
    )
    .await;
    put(&w, "eu:lou", None, Some(loser)).await;

    let record = merge(&w, loser, survivor).await;
    // The plugin names the merged record, which stands for its survivor now.
    set(
        &w,
        loser,
        json!({"revenue.score": 3, "revenue.stage": null}),
    )
    .await;
    put(&w, "eu:lou", Some(loser), Some(other)).await;

    let done = undo(&w, record).await;
    let mut kept: Vec<(String, Option<String>, String)> = done
        .kept
        .iter()
        .map(|k| (k.table.clone(), k.field.clone(), k.reason.clone()))
        .collect();
    kept.sort();
    assert_eq!(
        kept,
        [
            (
                "attribute".to_owned(),
                Some("revenue.score".to_owned()),
                "changed_after_merge".to_owned()
            ),
            (
                "attribute".to_owned(),
                Some("revenue.stage".to_owned()),
                "deleted_after_merge".to_owned()
            ),
            (
                "identifier".to_owned(),
                None,
                "deleted_after_merge".to_owned()
            ),
        ],
        "an identifier that moved on is no conflict: only its plugin writes it"
    );
    assert_eq!(done.restored.attributes, 0);
    assert_eq!(fields(&w, survivor).await, ["revenue.score=3"]);
    assert_eq!(fields(&w, loser).await, [""; 0]);
    assert_eq!(held(&w, other).await, ["eu:lou"]);
    assert_eq!(
        sources(&w, survivor).await,
        ["crm", "revenue"],
        "the plugin still holds a field of the survivor"
    );
    assert_eq!(
        sources(&w, loser).await,
        ["crm"],
        "nothing of the plugin came back"
    );
}
