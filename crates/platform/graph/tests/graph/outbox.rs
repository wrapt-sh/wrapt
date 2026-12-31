//! `OutboxSink` and the graph events (plan T14). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use serde_json::{Value, json};
use sqlx::Row;
use support::write::{
    gadget, gadget_with, new_gadget, new_widget, restricted, widget, widget_with,
};
use support::{GraphDb, outbox_db, user_id, widgets_tx};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_events::Events;
use wrapt_graph::{Access, Acl, EntityMetaPatch, LinkKey, LinkSource, NewLink, Visibility};
use wrapt_testkit::assert_emitted;
use wrapt_testkit::events::drain;

const fn p(n: u128) -> Uuid {
    Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0001_0000 + n)
}

#[derive(Debug)]
struct Out {
    event_type: String,
    subject_ref: String,
    subject_id: Uuid,
    subject_version: Option<i64>,
    module: String,
    payload: Value,
    acl: Value,
}

async fn outbox(g: &GraphDb) -> Vec<Out> {
    sqlx::query(
        "SELECT type, subject_ref, subject_id, subject_version, module, payload, acl \
         FROM events.outbox ORDER BY id",
    )
    .fetch_all(g.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| Out {
        event_type: r.get("type"),
        subject_ref: r.get("subject_ref"),
        subject_id: r.get("subject_id"),
        subject_version: r.get("subject_version"),
        module: r.get("module"),
        payload: r.get("payload"),
        acl: r.get("acl"),
    })
    .collect()
}

fn blocks(from: Uuid, to: Uuid) -> NewLink {
    NewLink {
        from,
        to,
        kind: "fx_blocks".into(),
        source: LinkSource::User,
        anchor: None,
    }
}

async fn link_committed(g: &GraphDb, l: NewLink) {
    let mut tx = widgets_tx(g, "alice").await;
    assert!(g.graph.link(&mut tx, Access::System, l).await.unwrap());
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn registration_emits_nothing() {
    let (g, _events) = outbox_db().await;
    widget(&g, "One").await;
    gadget(&g, "One").await;
    assert!(outbox(&g).await.is_empty());
}

#[tokio::test]
async fn link_emits_created_with_both_ends_and_the_conjunction_acl() {
    let (g, _events) = outbox_db().await;
    let (wg1, _) = widget(&g, "One").await;
    let (gd1, _) = gadget(&g, "One").await;

    let mut tx = widgets_tx(&g, "alice").await;
    assert!(
        g.graph
            .link(&mut tx, Access::System, blocks(wg1, gd1))
            .await
            .unwrap()
    );
    assert_emitted!(tx, "graph.link.created", subject = "WG-1");
    tx.commit().await.unwrap();

    let rows = outbox(&g).await;
    assert_eq!(rows.len(), 1);
    let e = &rows[0];
    assert_eq!(e.event_type, "graph.link.created");
    assert_eq!((e.subject_ref.as_str(), e.subject_id), ("WG-1", wg1));
    assert_eq!(e.subject_version, None);
    assert_eq!(e.module, "graph");
    let link_id: Uuid = sqlx::query_scalar("SELECT id FROM graph.link")
        .fetch_one(g.test.admin())
        .await
        .unwrap();
    assert_eq!(
        e.payload,
        json!({
            "link_id": link_id,
            "from": {"id": wg1, "ref": "WG-1"},
            "to": {"id": gd1, "ref": "GD-1"},
            "kind": "fx_blocks",
            "source": "user",
        })
    );
    assert_eq!(
        e.acl,
        json!({"visibility": "org", "principals": [], "data_class": null})
    );
}

#[tokio::test]
async fn link_acl_is_the_conjunction_and_does_not_admit_a_guest_listed_on_one_end() {
    let (g, _events) = outbox_db().await;
    let (both, only_gadget) = (p(1), p(2));
    // WG-1 is org-wide and lists `both` and a member group; GD-1 is restricted to `both` and
    // `only_gadget` (a guest).
    let (wg1, _) = widget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: Acl {
                visibility: Visibility::Org,
                principals: vec![both, p(3)],
                data_class: None,
            },
            ..new_widget("One")
        },
    )
    .await;
    let (gd1, _) = gadget_with(
        &g,
        wrapt_graph::NewEntity {
            acl: restricted(&[both, only_gadget], Some(DataClass::Revenue)),
            ..new_gadget("One")
        },
    )
    .await;
    link_committed(&g, blocks(wg1, gd1)).await;

    let rows = outbox(&g).await;
    assert_eq!(
        rows[0].acl,
        json!({"visibility": "restricted", "principals": [both], "data_class": DataClass::Revenue.as_str()})
    );
    let principals = rows[0].acl["principals"].as_array().unwrap();
    assert!(!principals.contains(&json!(only_gadget)));
}

#[tokio::test]
async fn unlink_emits_deleted() {
    let (g, _events) = outbox_db().await;
    let (wg1, _) = widget(&g, "One").await;
    let (gd1, _) = gadget(&g, "One").await;
    link_committed(&g, blocks(wg1, gd1)).await;

    let mut tx = widgets_tx(&g, "alice").await;
    let key = LinkKey {
        from: wg1,
        to: gd1,
        kind: "fx_blocks".into(),
        source: LinkSource::User,
        anchor: None,
    };
    assert!(g.graph.unlink(&mut tx, Access::System, key).await.unwrap());
    assert_emitted!(tx, "graph.link.deleted", subject = "WG-1");
    tx.commit().await.unwrap();

    let rows = outbox(&g).await;
    let types: Vec<_> = rows.iter().map(|r| r.event_type.as_str()).collect();
    assert_eq!(types, ["graph.link.created", "graph.link.deleted"]);
    assert_eq!(rows[1].payload["from"]["ref"], "WG-1");
    assert_eq!(rows[1].payload["to"]["id"], json!(gd1));
    assert_eq!(rows[1].payload["link_id"], rows[0].payload["link_id"]);
}

#[tokio::test]
async fn an_acl_change_emits_acl_changed_with_the_new_acl() {
    let (g, _events) = outbox_db().await;
    let (wg1, _) = widget(&g, "One").await;
    let who = p(7);

    let mut tx = widgets_tx(&g, "alice").await;
    // a title change alone is not an ACL change
    g.graph
        .update_entity(
            &mut tx,
            wg1,
            EntityMetaPatch {
                title: Some("Renamed".into()),
                ..EntityMetaPatch::default()
            },
        )
        .await
        .unwrap();
    g.graph
        .update_entity(
            &mut tx,
            wg1,
            EntityMetaPatch {
                acl: Some(restricted(&[who], Some(DataClass::CrmPii))),
                ..EntityMetaPatch::default()
            },
        )
        .await
        .unwrap();
    assert_emitted!(tx, "graph.entity.acl_changed", subject = "WG-1");
    tx.commit().await.unwrap();

    let rows = outbox(&g).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].event_type, "graph.entity.acl_changed");
    assert_eq!(rows[0].payload, json!({}));
    assert_eq!(
        rows[0].acl,
        json!({"visibility": "restricted", "principals": [who], "data_class": DataClass::CrmPii.as_str()})
    );
}

#[tokio::test]
async fn merge_emits_merged_for_the_loser_and_deleted_for_each_dropped_link() {
    let (g, _events) = outbox_db().await;
    let (winner, _) = widget(&g, "Winner").await;
    let (loser, _) = widget(&g, "Loser").await;
    let (gd1, _) = gadget(&g, "Shared").await;
    // both link to GD-1: the loser's link becomes a duplicate and is dropped
    link_committed(&g, blocks(winner, gd1)).await;
    link_committed(&g, blocks(loser, gd1)).await;
    let before = outbox(&g).await.len();

    let mut tx = widgets_tx(&g, "alice").await;
    let outcome = g.graph.merge(&mut tx, loser, winner).await.unwrap();
    assert_eq!(outcome.dropped, 1);
    assert_emitted!(tx, "graph.entity.merged", subject = "WG-2");
    tx.commit().await.unwrap();

    let rows = outbox(&g).await;
    let new: Vec<_> = rows[before..].iter().collect();
    let types: Vec<_> = new.iter().map(|r| r.event_type.as_str()).collect();
    assert_eq!(types, ["graph.link.deleted", "graph.entity.merged"]);
    assert_eq!(new[0].subject_ref, "WG-2");
    assert_eq!(new[0].payload["to"]["ref"], "GD-1");
    let merged = new[1];
    assert_eq!(merged.subject_ref, "WG-2");
    assert_eq!(merged.subject_id, loser);
    assert_eq!(
        merged.payload,
        json!({
            "loser": {"id": loser, "ref": "WG-2"},
            "winner": {"id": winner, "ref": "WG-1"},
        })
    );
    assert_eq!(
        merged.acl,
        json!({"visibility": "org", "principals": [], "data_class": null})
    );
}

#[tokio::test]
async fn user_mentions_emit_only_for_new_pairs() {
    let (g, _events) = outbox_db().await;
    let (wg1, _) = widget(&g, "Doc").await;
    let (alice, bob) = (user_id("alice"), user_id("bob"));
    let sync = |users: Vec<wrapt_core::id::UserId>| {
        let g = &g;
        async move {
            let mut tx = widgets_tx(g, "alice").await;
            g.graph
                .sync_user_mentions(&mut tx, wg1, "body", &users)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
    };
    sync(vec![alice]).await;
    sync(vec![alice]).await;
    sync(vec![alice, bob]).await;

    let rows = outbox(&g).await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.event_type == "graph.user.mentioned"));
    assert!(rows.iter().all(|r| r.subject_ref == "WG-1"));
    assert_eq!(
        rows[0].payload,
        json!({"user_id": alice.as_uuid(), "field": "body"})
    );
    assert_eq!(
        rows[1].payload,
        json!({"user_id": bob.as_uuid(), "field": "body"})
    );
    assert_eq!(
        rows[0].acl,
        json!({"visibility": "org", "principals": [], "data_class": null})
    );
}

#[tokio::test]
async fn a_rolled_back_graph_write_leaves_no_outbox_row() {
    let (g, _events) = outbox_db().await;
    let (wg1, _) = widget(&g, "One").await;
    let (gd1, _) = gadget(&g, "One").await;

    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .link(&mut tx, Access::System, blocks(wg1, gd1))
        .await
        .unwrap();
    assert_emitted!(tx, "graph.link.created");
    tx.rollback().await.unwrap();

    assert!(outbox(&g).await.is_empty());
}

#[tokio::test]
async fn drain_writes_activity_and_audit_but_none_for_mention_links() {
    let (g, events) = outbox_db().await;
    let (wg1, _) = widget(&g, "One").await;
    let (gd1, _) = gadget(&g, "One").await;
    link_committed(&g, blocks(wg1, gd1)).await;
    {
        // a `mention:` link: no activity entry
        let mut tx = widgets_tx(&g, "alice").await;
        let diff = g
            .graph
            .sync_mentions_in_markdown(&mut tx, Access::System, wg1, "body", "See [[GD-1]].")
            .await
            .unwrap();
        assert_eq!(diff.added, 1);
        tx.commit().await.unwrap();
    }
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .sync_user_mentions(&mut tx, wg1, "body", &[user_id("bob")])
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let report = drain(&events, g.test.db()).await.unwrap();
    assert_eq!(report.published, 3);
    assert!(report.blocked.is_empty());
    assert_eq!(report.parked.values().sum::<u32>(), 0);

    let entries = sqlx::query(
        "SELECT subject_ref, kind, related_ids, summary, data FROM events.activity ORDER BY occurred_at, id",
    )
    .fetch_all(g.test.admin())
    .await
    .unwrap();
    assert_eq!(entries.len(), 1, "one `linked` entry, none for the mention");
    let e = &entries[0];
    assert_eq!(e.get::<String, _>("subject_ref"), "WG-1");
    assert_eq!(e.get::<String, _>("kind"), "linked");
    assert_eq!(e.get::<Vec<Uuid>, _>("related_ids"), vec![gd1]);
    assert_eq!(
        e.get::<String, _>("summary"),
        "Linked [[WG-1]] and [[GD-1]] (fx_blocks)"
    );
    let data: Value = e.get("data");
    assert_eq!(data["other"], json!({"id": gd1, "ref": "GD-1"}));

    let audited: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT event_id) FROM audit.entry WHERE category = 'domain_write'",
    )
    .fetch_one(g.test.admin())
    .await
    .unwrap();
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.entry")
        .fetch_one(g.test.admin())
        .await
        .unwrap();
    assert_eq!((audited, total), (3, 3), "one domain_write row per event");
}

#[tokio::test]
async fn merge_activity_lands_on_the_loser_and_the_winner() {
    let (g, events) = outbox_db().await;
    let (winner, _) = widget(&g, "Winner").await;
    let (loser, _) = widget(&g, "Loser").await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph.merge(&mut tx, loser, winner).await.unwrap();
    tx.commit().await.unwrap();
    drain(&events, g.test.db()).await.unwrap();
    let rows = sqlx::query("SELECT subject_ref, kind, related_ids FROM events.activity")
        .fetch_all(g.test.admin())
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<String, _>("kind"), "merged");
    assert_eq!(rows[0].get::<String, _>("subject_ref"), "WG-2");
    assert_eq!(rows[0].get::<Vec<Uuid>, _>("related_ids"), vec![winner]);
}

/// F4-2: ADR-0006 "Activity": entries are deleted when their entity is hard-deleted.
#[tokio::test]
async fn purging_an_entity_deletes_its_activity_entries() {
    let (g, events) = outbox_db().await;
    let (wg1, _) = widget(&g, "One").await;
    let (wg2, _) = widget(&g, "Two").await;
    let (gd1, _) = gadget(&g, "One").await;
    link_committed(&g, blocks(wg1, gd1)).await;
    link_committed(&g, blocks(wg2, gd1)).await;
    drain(&events, g.test.db()).await.unwrap();
    let entries = |id: Uuid| {
        let pool = g.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM events.activity WHERE subject_id = $1 OR $1 = ANY(related_ids)",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(entries(wg1).await, 1);
    for step in 0..2 {
        let mut tx = widgets_tx(&g, "alice").await;
        if step == 0 {
            g.graph.delete(&mut tx, wg1).await.unwrap();
        } else {
            g.graph.purge(&mut tx, wg1).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    drain(&events, g.test.db()).await.unwrap();
    assert_eq!(entries(wg1).await, 0);
    // The other widget's entries stay.
    assert_eq!(entries(wg2).await, 1);
}

/// F4-2 (review): a parked event replayed after the purge must not write the entries again.
#[tokio::test]
async fn a_replayed_event_does_not_bring_purged_activity_back() {
    let (g, events) = outbox_db().await;
    let (wg1, _) = widget(&g, "One").await;
    let (gd1, _) = gadget(&g, "One").await;
    link_committed(&g, blocks(wg1, gd1)).await;
    for step in 0..2 {
        let mut tx = widgets_tx(&g, "alice").await;
        if step == 0 {
            g.graph.delete(&mut tx, wg1).await.unwrap();
        } else {
            g.graph.purge(&mut tx, wg1).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    drain(&events, g.test.db()).await.unwrap();
    // Replay: the purge is seen first, the earlier events after it.
    for sql in [
        "UPDATE events.outbox SET feed_seq = feed_seq + 1000 WHERE type <> 'graph.entity.purged'",
        "DELETE FROM events.processed_event WHERE consumer = 'activity'",
        "UPDATE events.consumer SET last_feed_seq = 0 WHERE name = 'activity'",
    ] {
        sqlx::query(sql).execute(g.test.admin()).await.unwrap();
    }
    drain(&events, g.test.db()).await.unwrap();
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.activity WHERE subject_id = $1 OR $1 = ANY(related_ids)",
    )
    .bind(wg1)
    .fetch_one(g.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 0);
}

fn property_names(events: &Events, event_type: &str) -> BTreeSet<String> {
    let info = events
        .catalog()
        .into_iter()
        .find(|i| i.event_type == event_type)
        .unwrap();
    let schema = &info.versions.last().unwrap().schema;
    schema
        .as_value()
        .get("properties")
        .and_then(Value::as_object)
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn payload_keys_are_exactly_the_registered_schema_properties() {
    let (g, events) = outbox_db().await;
    let (wg1, _) = widget(&g, "One").await;
    let (wg2, _) = widget(&g, "Two").await;
    let (gd1, _) = gadget(&g, "One").await;
    link_committed(&g, blocks(wg1, gd1)).await;
    let mut tx = widgets_tx(&g, "alice").await;
    g.graph
        .unlink(
            &mut tx,
            Access::System,
            LinkKey {
                from: wg1,
                to: gd1,
                kind: "fx_blocks".into(),
                source: LinkSource::User,
                anchor: None,
            },
        )
        .await
        .unwrap();
    g.graph
        .update_entity(
            &mut tx,
            wg1,
            EntityMetaPatch {
                acl: Some(restricted(&[p(1)], None)),
                ..EntityMetaPatch::default()
            },
        )
        .await
        .unwrap();
    g.graph
        .sync_user_mentions(&mut tx, wg1, "body", &[user_id("carol")])
        .await
        .unwrap();
    g.graph.merge(&mut tx, wg2, wg1).await.unwrap();
    tx.commit().await.unwrap();

    let rows = outbox(&g).await;
    let seen: BTreeSet<_> = rows.iter().map(|r| r.event_type.clone()).collect();
    assert_eq!(
        seen.len(),
        5,
        "every graph event type was emitted: {seen:?}"
    );
    for r in &rows {
        let keys: BTreeSet<String> = r.payload.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            property_names(&events, &r.event_type),
            "{}",
            r.event_type
        );
    }
}

/// The database writes the events of the graph, so it derives who may see them from the records.
/// That has to be what `AclSnapshot` says, for every shape of a record and for every pair.
#[tokio::test]
async fn the_database_derives_the_same_access_as_the_server() {
    let (g, _events) = outbox_db().await;
    let mut ids = Vec::new();
    let nobody: &[Uuid] = &[];
    // the projects need not be there
    let mut admin = g.test.admin().acquire().await.unwrap();
    sqlx::query("SET session_replication_role = replica")
        .execute(&mut *admin)
        .await
        .unwrap();
    let two = [p(2), p(1)];
    for (visibility, principals) in [
        ("org", nobody),
        ("restricted", nobody),
        ("restricted", &two),
    ] {
        for (class, classes) in [
            (None, &[][..]),
            (Some("crm.pii"), &["crm.pii"][..]),
            (Some("revenue"), &["revenue", "secrets"][..]),
            // written by a build that knew only the main class
            (Some("secrets"), &["crm.pii"][..]),
        ] {
            for (project, shared) in [
                (None, &[][..]),
                (Some(p(11)), &[][..]),
                (Some(p(12)), &[p(13), p(12), p(11)][..]),
            ] {
                for openers in [
                    None,
                    Some(&[][..]),
                    Some(&["crm/crm/crm.pii", "b/tasks/"][..]),
                ] {
                    let (id, _) = widget(&g, "Shape").await;
                    sqlx::query(
                        "UPDATE graph.entity SET visibility = $2, acl_principals = $3, \
                         data_class = $4, data_classes = $5, project_id = $6, \
                         shared_project_ids = $7, openers = $8 WHERE id = $1",
                    )
                    .bind(id)
                    .bind(visibility)
                    .bind(principals)
                    .bind(class)
                    .bind(classes)
                    .bind(project)
                    .bind(shared)
                    .bind(openers)
                    .execute(&mut *admin)
                    .await
                    .unwrap();
                    ids.push(id);
                }
            }
        }
    }
    drop(admin);
    assert_eq!(ids.len(), 108);
    let mut tx = widgets_tx(&g, "alice").await;
    let known = g.graph.entity_acl_any(&mut tx, &ids).await.unwrap();
    tx.rollback().await.unwrap();
    let one: Vec<(Uuid, Value)> =
        sqlx::query_as("SELECT i, (wrapt_foundation_v1._about(i)).acl FROM unnest($1::uuid[]) i")
            .bind(&ids)
            .fetch_all(g.test.admin())
            .await
            .unwrap();
    assert_eq!(one.len(), ids.len());
    for (id, acl) in &one {
        let expected = serde_json::to_value(known[id].snapshot()).unwrap();
        assert_eq!(acl, &expected, "{:?}", known[id]);
    }
    let both: Vec<(Uuid, Uuid, Value)> = sqlx::query_as(
        "SELECT a, b, wrapt_foundation_v1._acl_both( \
             (wrapt_foundation_v1._about(a)).acl, (wrapt_foundation_v1._about(b)).acl) \
         FROM unnest($1::uuid[]) a, unnest($1::uuid[]) b",
    )
    .bind(&ids)
    .fetch_all(g.test.admin())
    .await
    .unwrap();
    assert_eq!(both.len(), ids.len() * ids.len());
    for (a, b, acl) in &both {
        let expected =
            wrapt_events::AclSnapshot::conjunction(&known[a].snapshot(), &known[b].snapshot());
        assert_eq!(
            acl,
            &serde_json::to_value(expected).unwrap(),
            "{:?} and {:?}",
            known[a],
            known[b]
        );
    }
    g.test.close().await.unwrap();
}
