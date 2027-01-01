//! `DirectoryReader` (plan DR3 task 9): batch equals a loop of singles, lineage, readiness.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use serde_json::json;
use support::Fx;
use uuid::Uuid;
use wrapt_directory_api::{
    AssertionMethod, DirectoryReads, DirectoryWrites, EntityKind, IdentifierKind, MergeMirror,
    RetractIdentifier,
};

#[tokio::test]
async fn batch_equals_loop_of_singles() {
    let fx = Fx::new().await;
    let w = Fx::crm();
    let people = [fx.person(1, "Ada"), fx.person(2, "Bea"), fx.person(3, "Cy")];
    let orgs = [fx.organization(1, "Alpha"), fx.organization(2, "Beta")];
    let mut tx = fx.begin().await;
    for p in &people {
        w.upsert_person(&mut tx, p).await.unwrap();
    }
    for o in &orgs {
        w.upsert_organization(&mut tx, o).await.unwrap();
    }
    tx.commit().await.unwrap();
    let r = fx.reader();
    let missing = Uuid::now_v7();
    let ids = [people[2].id, missing, people[0].id, people[1].id];
    let batch = r.people(&fx.cx, &ids).await.unwrap();
    let mut looped = vec![];
    for id in ids {
        looped.extend(r.person(&fx.cx, id).await.unwrap());
    }
    assert_eq!(batch, looped);
    assert_eq!(batch.len(), 3);
    assert_eq!(batch[0].row, people[2]);
    assert_eq!(batch[0].sources, ["crm"]);
    let ids = [orgs[1].id, missing, orgs[0].id];
    let batch = r.organizations(&fx.cx, &ids).await.unwrap();
    let mut looped = vec![];
    for id in ids {
        looped.extend(r.organization(&fx.cx, id).await.unwrap());
    }
    assert_eq!(batch, looped);
    assert_eq!(batch.len(), 2);
    assert!(r.people(&fx.cx, &[]).await.unwrap().is_empty());
    assert!(r.person(&fx.cx, missing).await.unwrap().is_none());
}

#[tokio::test]
async fn lineage_lists_every_assertion_with_its_source() {
    let fx = Fx::new().await;
    let (p1, p2, o) = (
        fx.person(1, "Ada"),
        fx.person(2, "Bea"),
        fx.organization(1, "Alpha"),
    );
    let (crm, other) = (Fx::crm(), Fx::other());
    let (e1, e2) = ("ada@alpha.example", "ada@home.example");
    let mut tx = fx.begin().await;
    crm.upsert_person(&mut tx, &p1).await.unwrap();
    crm.upsert_person(&mut tx, &p2).await.unwrap();
    crm.upsert_organization(&mut tx, &o).await.unwrap();
    crm.assert_identifier(&mut tx, &fx.email(p1.id, e1, AssertionMethod::Manual))
        .await
        .unwrap();
    crm.retract_identifier(
        &mut tx,
        &RetractIdentifier {
            project_id: fx.project,
            kind: IdentifierKind::Email,
            value: e1.to_owned(),
        },
    )
    .await
    .unwrap();
    crm.assert_identifier(&mut tx, &fx.email(p1.id, e2, AssertionMethod::Manual))
        .await
        .unwrap();
    other
        .assert_identifier(&mut tx, &fx.email(p1.id, e2, AssertionMethod::DomainExact))
        .await
        .unwrap();
    // A conflicting claim from the other plugin leaves a decision.
    other
        .assert_identifier(&mut tx, &fx.email(p2.id, e2, AssertionMethod::Manual))
        .await
        .unwrap();
    crm.assert_relation(&mut tx, &fx.works_at(p1.id, o.id))
        .await
        .unwrap();
    crm.mirror_merge(
        &mut tx,
        &MergeMirror {
            id: Uuid::now_v7(),
            project_id: fx.project,
            entity: EntityKind::Person,
            from_id: p2.id,
            from_ref: None,
            into_id: p1.id,
            into_ref: None,
            snapshot: json!({}),
            moved: json!({}),
            choices: json!({}),
            actor: fx.user,
            at: "2026-10-20T13:06:11Z".parse().unwrap(),
            undo_until: None,
            undone_at: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let l = fx.reader().lineage(&fx.cx, p1.id).await.unwrap();
    assert_eq!(l.entity_id, p1.id);
    assert_eq!(l.identifiers.len(), 2);
    let mut asserted: Vec<(String, bool)> = l
        .identifier_assertions
        .iter()
        .map(|a| (a.source_plugin.clone(), a.valid_to.is_some()))
        .collect();
    asserted.sort();
    assert_eq!(
        asserted,
        [
            ("crm".into(), false),
            ("crm".into(), true),
            ("fxdep".into(), false)
        ]
    );
    assert_eq!(l.relations.len(), 1);
    assert_eq!(l.relation_assertions.len(), 1);
    assert_eq!(l.relation_assertions[0].source_plugin, "crm");
    assert_eq!(l.decisions.len(), 1);
    assert_eq!(l.decisions[0].caller, "fxdep");
    assert_eq!(l.merges.len(), 1);
    assert_eq!(l.merges[0].merge.into_id, p1.id);
}

#[tokio::test]
async fn find_by_identifier_returns_current_owner() {
    let fx = Fx::new().await;
    let (p1, p2) = (fx.person(1, "Ada"), fx.person(2, "Bea"));
    let value = "ada@alpha.example";
    let w = Fx::crm();
    let mut tx = fx.begin().await;
    w.upsert_person(&mut tx, &p1).await.unwrap();
    w.upsert_person(&mut tx, &p2).await.unwrap();
    w.assert_identifier(&mut tx, &fx.email(p1.id, value, AssertionMethod::Manual))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let r = fx.reader();
    let found = r
        .find_by_identifier(&fx.cx, fx.project, IdentifierKind::Email, value)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((found.entity_id, found.valid_to), (p1.id, None));
    let retraction = RetractIdentifier {
        project_id: fx.project,
        kind: IdentifierKind::Email,
        value: value.to_owned(),
    };
    let mut tx = fx.begin().await;
    w.retract_identifier(&mut tx, &retraction).await.unwrap();
    tx.commit().await.unwrap();
    assert!(
        r.find_by_identifier(&fx.cx, fx.project, IdentifierKind::Email, value)
            .await
            .unwrap()
            .is_none()
    );
    let mut tx = fx.begin().await;
    w.assert_identifier(&mut tx, &fx.email(p2.id, value, AssertionMethod::Manual))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let found = r
        .find_by_identifier(&fx.cx, fx.project, IdentifierKind::Email, value)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.entity_id, p2.id);
}

#[tokio::test]
async fn readiness_reflects_sync_state() {
    let fx = Fx::new().await;
    let r = fx.reader();
    assert!(!r.readiness(&fx.cx).await.unwrap().ready);
    let mut tx = fx.begin().await;
    Fx::crm().mark_backfill_complete(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let s = r.readiness(&fx.cx).await.unwrap();
    assert!(s.backfill_completed_at.is_some());
    assert!(!s.ready, "no clean full drift check yet");
    let set = |count: i64| {
        let fx = &fx;
        async move {
            sqlx::query(
                "UPDATE directory.sync_state SET last_drift_full_at = now(), last_drift_count = $1",
            )
            .bind(count)
            .execute(fx.test.admin())
            .await
            .unwrap();
        }
    };
    set(2).await;
    let s = r.readiness(&fx.cx).await.unwrap();
    assert!(!s.ready);
    assert_eq!(s.last_drift_count, Some(2));
    set(0).await;
    // DR4: the CRM's rules are part of the copy.
    assert!(
        !r.readiness(&fx.cx).await.unwrap().ready,
        "rules not copied"
    );
    let mut tx = fx.begin().await;
    Fx::crm()
        .copy_rules(&mut tx, &wrapt_directory_api::RuleSet::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(r.readiness(&fx.cx).await.unwrap().ready);
}
